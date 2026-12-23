//! Owned SDK output and its allocation charge. Serialization is writer-only.

use crate::attachments::{Image, MAX_BYTES, MAX_IMAGES, MAX_MESSAGE_BYTES};
use serde_json::{Value, json, value::RawValue};
use std::{
    io::{self, Write},
    mem::size_of,
};

const MAX_FRAME_METADATA: usize = 4 * 1024 * 1024;
/// Retained bytes one prompt may use for its text, image metadata and durable
/// file references. The app's composer caps the text well below this; the
/// headroom covers inline images and JSON bookkeeping. Tests use a small bound
/// so they can cross it without allocating hundreds of megabytes.
#[cfg(not(test))]
const MAX_PROMPT_RETAINED: usize = 512 * 1024 * 1024;
#[cfg(test)]
const MAX_PROMPT_RETAINED: usize = 8 * 1024 * 1024;
// Includes the Frame and its queue entry, the shared first-send state, and
// allocation headers for the envelope itself.
const FRAME_OVERHEAD: usize = 256;
// Charge a full BTreeMap node per entry (even if it shares a node): there
// are at most 11 (String, Value) slots and 12 child pointers in a node.
const MAP_ENTRY: usize = 1024;
const IMAGE_CHUNK: usize = 64 * 1024;

pub(crate) struct Frame {
    payload: Payload,
    retained_bytes: usize,
}

enum Payload {
    Json(Value),
    Query {
        id: u64,
        session: String,
        text: String,
        images: Vec<Image>,
    },
}

impl Frame {
    pub(crate) fn request(id: u64, method: &'static str, params: Value) -> io::Result<Self> {
        let mut frame = json!({"jsonrpc": "2.0", "id": id, "method": method});
        frame["params"] = params;
        Self::json(frame)
    }

    pub(crate) fn response(id: Value, result: Value) -> io::Result<Self> {
        Self::reply(id, "result", result)
    }

    pub(crate) fn error(id: Value, error: Value) -> io::Result<Self> {
        Self::reply(id, "error", error)
    }

    fn reply(id: Value, key: &'static str, result: Value) -> io::Result<Self> {
        let mut frame = json!({"jsonrpc": "2.0"});
        frame["id"] = id;
        frame[key] = result;
        Self::json(frame)
    }

    fn json(value: Value) -> io::Result<Self> {
        let mut charge = Charge::new(MAX_FRAME_METADATA);
        charge.value(&value, 0)?;
        Ok(Self {
            payload: Payload::Json(value),
            retained_bytes: charge.used(),
        })
    }

    pub(crate) fn query(
        id: u64,
        session: String,
        text: String,
        images: &[Image],
    ) -> io::Result<Self> {
        let mut charge = Charge::new(MAX_PROMPT_RETAINED);
        charge.add(session.capacity())?;
        charge.add(text.capacity())?;
        charge.add(images.len().saturating_mul(size_of::<Image>()))?;
        let mut image_bytes = 0u64;
        let mut image_count = 0;
        let mut image_capacity = 0usize;
        for image in images {
            charge.add(image.name.capacity())?;
            if let Some(reference) = &image.file {
                charge.add(reference.capacity())?;
            } else {
                image_count += 1;
                image_bytes = image_bytes.saturating_add(image.bytes);
                if image_count > MAX_IMAGES
                    || image.bytes > MAX_BYTES
                    || image_bytes > MAX_MESSAGE_BYTES
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "Inline images are limited to 50 MiB each, 20 images and 200 MiB per message",
                    ));
                }
                // The App's budget already pays for this backing; include it
                // here to classify the frame and limit the ordinary lane.
                image_capacity = image_capacity.saturating_add(image.data.capacity());
            }
        }
        // Preflight before copying names and references. Encoded image data
        // is only an Arc clone. Vec<Image> uses the exact input length.
        let images = images.to_vec();
        Ok(Self {
            payload: Payload::Query {
                id,
                session,
                text,
                images,
            },
            retained_bytes: charge.used().saturating_add(image_capacity),
        })
    }

    pub(crate) fn retained_bytes(&self) -> usize {
        self.retained_bytes
    }

    pub(crate) fn is_query(&self) -> bool {
        matches!(self.payload, Payload::Query { .. })
    }

    pub(crate) fn write(&self, mut out: impl Write) -> io::Result<()> {
        match &self.payload {
            Payload::Json(value) => serde_json::to_writer(&mut out, value)?,
            Payload::Query {
                id,
                session,
                text,
                images,
            } => {
                out.write_all(br#"{"jsonrpc":"2.0","id":"#)?;
                serde_json::to_writer(&mut out, id)?;
                out.write_all(br#", "method":"session/query","params":{"sessionId":"#)?;
                serde_json::to_writer(&mut out, session)?;
                out.write_all(br#", "contentBlocks":["#)?;

                if !text.is_empty() {
                    out.write_all(br#"{"type":"text","text":"#)?;
                    serde_json::to_writer(&mut out, text)?;
                    out.write_all(b"}")?;
                }
                for (index, image) in images.iter().enumerate() {
                    if index != 0 || !text.is_empty() {
                        out.write_all(b",")?;
                    }
                    if let Some(reference) = &image.file {
                        out.write_all(br#"{"type":"file","attachment":"#)?;
                        // Production references originate from Value::to_string.
                        // Never let an invalid or multiline reference corrupt NDJSON.
                        let raw = (!reference.contains(['\n', '\r']))
                            .then(|| serde_json::from_str::<&RawValue>(reference).ok())
                            .flatten();
                        serde_json::to_writer(&mut out, &raw)?;
                        out.write_all(b"}")?;
                    } else {
                        out.write_all(br#"{"type":"image","mimeType":"#)?;
                        serde_json::to_writer(&mut out, image.mime)?;
                        out.write_all(br#", "name":"#)?;
                        serde_json::to_writer(&mut out, &image.name)?;
                        out.write_all(br#", "data":""#)?;
                        // Loading guarantees ASCII base64. Avoid serde's
                        // full string scan and give the pipe sink a chance
                        // to notice cancellation/forced stop each chunk.
                        for chunk in image.data.as_bytes().chunks(IMAGE_CHUNK) {
                            out.write_all(chunk)?;
                        }
                        out.write_all(br#""}"#)?;
                    }
                }
                out.write_all(b"]}}")?;
            }
        }
        out.write_all(b"\n")
    }
}

struct Charge {
    remaining: usize,
    budget: usize,
}

impl Charge {
    fn new(budget: usize) -> Self {
        Self {
            remaining: budget.saturating_sub(FRAME_OVERHEAD),
            budget,
        }
    }

    fn used(&self) -> usize {
        self.budget - self.remaining
    }

    fn add(&mut self, bytes: usize) -> io::Result<()> {
        self.remaining = self.remaining.checked_sub(bytes).ok_or_else(too_large)?;
        Ok(())
    }

    fn value(&mut self, value: &Value, depth: usize) -> io::Result<()> {
        if depth >= 128 {
            return Err(too_large());
        }
        match value {
            Value::String(text) => self.add(text.capacity())?,
            Value::Array(values) => {
                self.add(values.capacity().saturating_mul(size_of::<Value>()))?;
                for value in values {
                    self.value(value, depth + 1)?;
                }
            }
            Value::Object(entries) => {
                self.add(entries.len().saturating_mul(MAP_ENTRY))?;
                for (key, value) in entries {
                    self.add(key.capacity())?;
                    self.value(value, depth + 1)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

fn too_large() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "SDK frame exceeds its non-image memory budget or nesting limit",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(data: String) -> Image {
        Image {
            name: "shot\".png".into(),
            mime: "image/png",
            bytes: 10,
            data: data.into(),
            file: None,
        }
    }

    #[test]
    fn query_round_trips_ordered_blocks_and_escaped_metadata() {
        let image = image("YWJj".into());
        let mut file = image.clone();
        file.file = Some(r#"{"id":"stored"}"#.into());
        file.bytes = u64::MAX;
        let mut bad = file.clone();
        bad.file = Some("oops".into());
        let frame = Frame::query(4, "s\\1".into(), "a\nb".into(), &[image, file, bad]).unwrap();
        let mut bytes = Vec::new();
        frame.write(&mut bytes).unwrap();
        assert_eq!(bytes.iter().filter(|&&b| b == b'\n').count(), 1);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({
                "jsonrpc":"2.0", "id":4, "method":"session/query", "params":{
                    "sessionId":"s\\1", "contentBlocks":[
                        {"type":"text", "text":"a\nb"},
                        {"type":"image", "data":"YWJj", "mimeType":"image/png", "name":"shot\".png"},
                        {"type":"file", "attachment":{"id":"stored"}},
                        {"type":"file", "attachment":null}
                    ]
                }
            })
        );
    }

    #[test]
    fn charges_retained_capacity_and_refuses_excess_metadata_before_cloning() {
        let text = String::with_capacity(MAX_FRAME_METADATA);
        assert!(Frame::request(1, "test", Value::String(text)).is_err());
        let mut file = image("YWJj".into());
        file.file = Some(String::with_capacity(MAX_PROMPT_RETAINED));
        assert!(Frame::query(1, "s".into(), "text".into(), &[file]).is_err());
        let image = image("A".repeat(2 * IMAGE_CHUNK));
        let frame = Frame::query(1, "s".into(), String::new(), &[image]).unwrap();
        assert!(frame.retained_bytes() >= 2 * IMAGE_CHUNK);
    }

    #[test]
    fn image_chunks_stop_at_first_sink_failure() {
        struct Sink {
            chunks: usize,
        }
        impl Write for Sink {
            fn write(&mut self, input: &[u8]) -> io::Result<usize> {
                assert!(input.len() <= IMAGE_CHUNK);
                if input.len() == IMAGE_CHUNK {
                    self.chunks += 1;
                    if self.chunks == 2 {
                        return Err(io::Error::new(io::ErrorKind::BrokenPipe, "test"));
                    }
                }
                Ok(input.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let image = image("A".repeat(3 * IMAGE_CHUNK));
        let frame = Frame::query(1, "s".into(), String::new(), &[image]).unwrap();
        let mut sink = Sink { chunks: 0 };
        assert_eq!(
            frame.write(&mut sink).unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
        assert_eq!(sink.chunks, 2);
    }
}
