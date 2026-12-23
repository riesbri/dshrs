use base64::{Engine, engine::general_purpose::STANDARD};
use std::{
    fs::OpenOptions,
    io::Read,
    os::unix::fs::OpenOptionsExt,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

/// Harness's default per-image and per-message limits (dsh-attachment-local).
pub const MAX_BYTES: u64 = 50 * 1024 * 1024;
pub const MAX_IMAGES: usize = 20;
/// Original image bytes, before base64 encoding; durable file references do not count.
pub const MAX_MESSAGE_BYTES: u64 = 200 * 1024 * 1024;
// Base64 pads each image independently: up to two extra input bytes per image.
const MAX_ENCODED_BYTES: usize = (MAX_MESSAGE_BYTES as usize + 2 * MAX_IMAGES) / 3 * 4;

/// Shared by the App and its staged image allocations, not reset on detach.
#[derive(Default)]
pub struct ImageBudget(Arc<AtomicUsize>);

impl ImageBudget {
    fn reserve(&self, bytes: usize) -> Option<Charge> {
        let mut used = self.0.load(Ordering::Acquire);
        loop {
            let total = used
                .checked_add(bytes)
                .filter(|total| *total <= MAX_ENCODED_BYTES)?;
            match self
                .0
                .compare_exchange_weak(used, total, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => break,
                Err(actual) => used = actual,
            }
        }
        Some(Charge {
            used: Arc::clone(&self.0),
            bytes,
        })
    }
}

struct Charge {
    used: Arc<AtomicUsize>,
    bytes: usize,
}

impl Drop for Charge {
    fn drop(&mut self) {
        self.used.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

#[derive(Clone, Default)]
pub struct ImageData(Arc<Backing>);

#[derive(Default)]
pub(crate) struct Backing {
    // Field order frees the allocation before making its capacity available.
    encoded: String,
    _charge: Option<Charge>,
}

impl ImageData {
    pub fn as_bytes(&self) -> &[u8] {
        self.0.encoded.as_bytes()
    }

    pub fn capacity(&self) -> usize {
        self.0.encoded.capacity()
    }

    #[cfg(test)]
    pub fn downgrade(&self) -> std::sync::Weak<Backing> {
        Arc::downgrade(&self.0)
    }
}

impl std::fmt::Debug for ImageData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImageData")
            .field("bytes", &self.as_bytes().len())
            .finish()
    }
}

impl PartialEq for ImageData {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0) || self.0.encoded == other.0.encoded
    }
}

#[cfg(test)]
impl From<String> for ImageData {
    fn from(encoded: String) -> Self {
        Self(Arc::new(Backing {
            encoded,
            _charge: None,
        }))
    }
}

/// An attachment staged for the next prompt: an image encoded for the SDK,
/// or a verbatim file Harness has already stored (`file` holds its reference).
#[derive(Clone, Debug, PartialEq)]
pub struct Image {
    pub name: String,
    pub mime: &'static str,
    pub bytes: u64,
    /// Share the encoded allocation without copying it when a snapshot is cloned.
    pub data: ImageData,
    /// Harness's durable file reference as JSON, for `/attach`ed files.
    pub file: Option<String>,
}

impl Image {
    pub fn is_file(&self) -> bool {
        self.file.is_some()
    }
}

pub fn inline_image_bytes(images: &[Image]) -> u64 {
    images
        .iter()
        .filter(|image| !image.is_file())
        .fold(0, |total, image| total.saturating_add(image.bytes))
}

/// Reads an image the user explicitly named within both inline-image limits.
pub fn load(path: &Path, remaining: u64, budget: &ImageBudget) -> Result<Image, String> {
    let shown = path.display();
    let io_error = |error| format!("{shown}: {error}");
    // Check the opened file, not its path. O_NONBLOCK prevents a FIFO (including
    // one substituted at the path) from hanging the UI before that check.
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .map_err(io_error)?;
    let metadata = file.metadata().map_err(io_error)?;
    if !metadata.is_file() {
        return Err(format!("{shown} is not a regular file"));
    }
    let limit_error = |bytes| {
        if bytes > MAX_BYTES {
            Some(format!(
                "{shown}: Harness accepts images up to {} each",
                size(MAX_BYTES)
            ))
        } else if bytes > remaining {
            Some(format!(
                "{shown}: inline images are limited to {} per message ({} remaining)",
                size(MAX_MESSAGE_BYTES),
                size(remaining)
            ))
        } else {
            None
        }
    };
    if let Some(error) = limit_error(metadata.len()) {
        return Err(error);
    }
    // Metadata can go stale after opening. Read at most one byte over the
    // applicable limit so growth cannot turn this into an unbounded allocation.
    let limit = MAX_BYTES.min(remaining);
    let bytes = read_bounded(file, metadata.len(), limit).map_err(io_error)?;
    if let Some(error) = limit_error(bytes.len() as u64) {
        return Err(error);
    }
    let mime =
        sniff(&bytes).ok_or_else(|| format!("{shown} is not a PNG, JPEG, WebP or GIF image"))?;
    let encoded_len = base64::encoded_len(bytes.len(), true).expect("bounded image size");
    let charge = budget.reserve(encoded_len).ok_or_else(|| {
        format!("{shown}: previous image data is still retained (possibly saved in another session); send or remove it there, then try again")
    })?;
    // Vec::with_capacity requests exactly this allocation size. Moving the
    // empty Vec into a String preserves its capacity for the base64 encoder.
    let mut encoded = String::from_utf8(Vec::with_capacity(encoded_len)).expect("empty UTF-8");
    STANDARD.encode_string(&bytes, &mut encoded);
    debug_assert_eq!(encoded.capacity(), encoded_len);
    Ok(Image {
        name: path.file_name().map_or_else(
            || shown.to_string(),
            |name| name.to_string_lossy().into_owned(),
        ),
        mime,
        bytes: bytes.len() as u64,
        data: ImageData(Arc::new(Backing {
            encoded,
            _charge: Some(charge),
        })),
        file: None,
    })
}

fn read_bounded(reader: impl Read, expected: u64, limit: u64) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(expected as usize);
    reader.take(limit + 1).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Detects the image type from magic bytes, never from the file name.
fn sniff(bytes: &[u8]) -> Option<&'static str> {
    match bytes {
        [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, ..] => Some("image/png"),
        [0xff, 0xd8, 0xff, ..] => Some("image/jpeg"),
        [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', ..] => Some("image/gif"),
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => Some("image/webp"),
        _ => None,
    }
}

/// 1536 → "1.5 KB".
pub fn size(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{:.1} KB", bytes as f64 / 1024.0),
        _ => format!("{:.1} MB", bytes as f64 / 1_048_576.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reader_larger_than_its_metadata_stops_at_the_overflow_byte() {
        let mut reader = std::io::Cursor::new([0; 20]);
        let bytes = read_bounded(&mut reader, 2, 8).unwrap();
        assert_eq!(bytes.len(), 9);
        assert_eq!(reader.position(), 9);
    }

    const PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0x0d, b'I', b'H', b'D', b'R',
    ];

    #[test]
    fn loads_by_content_and_rejects_everything_else() {
        let dir = std::env::temp_dir().join(format!("dshrs-attach-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("shot.txt");
        std::fs::write(&png, PNG).unwrap();
        let budget = ImageBudget::default();
        let load = |path: &Path, remaining| super::load(path, remaining, &budget);
        let encoded_len = base64::encoded_len(PNG.len(), true).unwrap();
        // Simulate other backing allocations without allocating a maximum batch.
        let _other = budget.reserve(MAX_ENCODED_BYTES - encoded_len).unwrap();
        let image = load(&png, PNG.len() as u64).unwrap();
        let copy = image.clone();
        assert!(Arc::ptr_eq(&image.data.0, &copy.data.0));
        let backing = image.data.downgrade();
        assert_eq!(
            (image.name.as_str(), image.mime, image.bytes),
            ("shot.txt", "image/png", 16)
        );
        assert_eq!(STANDARD.decode(image.data.as_bytes()).unwrap(), PNG);
        assert_eq!(
            inline_image_bytes(std::slice::from_ref(&copy)),
            PNG.len() as u64
        );
        let mut durable = copy.clone();
        durable.file = Some("{}".into());
        durable.bytes = u64::MAX;
        assert_eq!(inline_image_bytes(&[durable]), 0);
        drop(image);
        assert!(backing.upgrade().is_some());
        assert!(
            load(&png, PNG.len() as u64)
                .unwrap_err()
                .contains("still retained")
        );
        drop(copy);
        assert!(backing.upgrade().is_none());
        assert!(load(&png, PNG.len() as u64).is_ok());
        assert!(
            load(&png, PNG.len() as u64 - 1)
                .unwrap_err()
                .contains("per message")
        );

        let text = dir.join("notes.png");
        std::fs::write(&text, "not an image").unwrap();
        assert!(load(&text, MAX_BYTES).unwrap_err().contains("not a PNG"));
        assert!(
            load(&dir, MAX_BYTES)
                .unwrap_err()
                .contains("not a regular file")
        );
        assert!(load(&dir.join("missing.png"), MAX_BYTES).is_err());
        let too_large = dir.join("oversized.png");
        std::fs::File::create(&too_large)
            .unwrap()
            .set_len(MAX_BYTES + 1)
            .unwrap();
        assert!(
            load(&too_large, MAX_MESSAGE_BYTES)
                .unwrap_err()
                .contains("each")
        );
        std::fs::remove_dir_all(&dir).unwrap();

        assert_eq!(sniff(b"GIF89a.."), Some("image/gif"));
        assert_eq!(sniff(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(sniff(&[0xff, 0xd8, 0xff, 0xe0]), Some("image/jpeg"));
        assert_eq!(size(1536), "1.5 KB");
    }
}
