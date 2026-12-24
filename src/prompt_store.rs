//! Sent prompts on disk, one private file per launch directory, so Up and
//! Ctrl-R reach earlier sessions (ADR 0024).
use crate::{managed, prompt_history::Prompt};
use rustix::fs::{FlockOperation, flock};
use std::{
    fs::{self, File, OpenOptions, Permissions},
    io::{self, Read, Seek, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

/// Lines kept when a file is trimmed, and the size that triggers it. Nothing
/// past that size is read back either.
const KEPT: usize = 100;
const FILE_BYTES: u64 = 4 * 1024 * 1024;
/// The longest line, as written: escapes can make it six times its prompt.
const LINE_BYTES: usize = 1024 * 1024;

pub struct PromptStore {
    path: PathBuf,
    cwd: String,
}

impl PromptStore {
    pub fn open(cwd: &str) -> io::Result<Self> {
        Ok(Self::at(&managed::state_dir()?.join("prompts"), cwd))
    }

    fn at(dir: &Path, cwd: &str) -> Self {
        // FNV-1a: a stable, short file name. Each line names its directory
        // too, so two that share a name still never mix.
        let name = cwd.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        });
        Self {
            path: dir.join(format!("{name:016x}.jsonl")),
            cwd: cwd.to_owned(),
        }
    }

    /// The directory's latest prompts, oldest first. Unreadable lines are
    /// skipped.
    pub fn load(&self) -> io::Result<Vec<Prompt>> {
        let mut file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&self.path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let bytes = tail(&mut file)?;
        let mut prompts: Vec<_> = newest_lines(&bytes)
            .filter_map(|line| Prompt::from_json(line, &self.cwd))
            .take(KEPT)
            .collect();
        prompts.reverse();
        Ok(prompts)
    }

    /// Adds prompts at the end; other windows may be adding theirs.
    pub fn append(&self, prompts: &[Prompt]) -> io::Result<()> {
        let mut lines = String::new();
        for prompt in prompts {
            let line = prompt.to_json(&self.cwd);
            if line.len() < LINE_BYTES {
                lines.push_str(&line);
                lines.push('\n');
            }
        }
        if lines.is_empty() {
            return Ok(());
        }
        if let Some(dir) = self.path.parent() {
            managed::private_dir(dir)?;
        }
        // Trimming replaces the prompt file, so the lock is on one that stays.
        let lock = private(
            OpenOptions::new().append(true),
            &self.path.with_extension("lock"),
        )?;
        flock(&lock, FlockOperation::LockExclusive)?;
        let mut file = private(OpenOptions::new().read(true).append(true), &self.path)?;
        // A crash can leave half a line; the next one must not join it.
        let len = file.metadata()?.len();
        if len > 0 {
            file.seek(io::SeekFrom::End(-1))?;
            let mut last = [0];
            file.read_exact(&mut last)?;
            if last != *b"\n" {
                lines.insert(0, '\n');
            }
        }
        file.write_all(lines.as_bytes())?;
        if file.metadata()?.len() > FILE_BYTES {
            self.trim(&mut file)?;
        }
        Ok(())
    }

    /// Replaces the file with its newest lines. A crash leaves the old one.
    fn trim(&self, file: &mut File) -> io::Result<()> {
        let bytes = tail(file)?;
        let mut size = 0;
        let mut kept: Vec<_> = newest_lines(&bytes)
            .take(KEPT)
            .take_while(|line| {
                size += line.len() as u64 + 1;
                size <= FILE_BYTES / 2
            })
            .collect();
        kept.reverse();
        let mut trimmed = kept.join(&b'\n');
        trimmed.push(b'\n');
        let temp = self.path.with_extension("tmp");
        let mut file = private(OpenOptions::new().write(true).truncate(true), &temp)?;
        file.write_all(&trimmed)?;
        file.sync_all()?;
        fs::rename(temp, &self.path)
    }
}

/// Opens a file only its owner can read, creating it if needed.
fn private(options: &mut OpenOptions, path: &Path) -> io::Result<File> {
    let file = options
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    file.set_permissions(Permissions::from_mode(0o600))?;
    Ok(file)
}

/// The end of the file, as much as is ever used. The first line can be cut.
fn tail(file: &mut File) -> io::Result<Vec<u8>> {
    let start = file.metadata()?.len().saturating_sub(FILE_BYTES);
    file.seek(io::SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.take(FILE_BYTES).read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn newest_lines(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes
        .rsplit(|&byte| byte == b'\n')
        .filter(|line| !line.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::composer::Composer;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dshrs-prompts-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn prompts_come_back_as_they_looked_for_their_directory_only() {
        let dir = scratch("look");
        let (here, there) = (PromptStore::at(&dir, "/a"), PromptStore::at(&dir, "/b"));
        assert!(here.load().unwrap().is_empty());
        let mut draft = Composer::default();
        draft.paste_exact("see é ");
        draft.paste_collapsed("1\r\n\t2\n3\n4\u{1b}");
        let prompt = Prompt::of(&draft);
        here.append(std::slice::from_ref(&prompt)).unwrap();
        there.append(&["other".into()]).unwrap();
        // A line cut short by a crash, or damaged ranges, never stop the rest.
        let mut file = OpenOptions::new().append(true).open(&here.path).unwrap();
        file.write_all(b"{\"cwd\":\"/a\",\"te\n{\"cwd\":\"/a\",\"text\":\"\xc3\xa9\",\"blocks\":[[1,9]]}\n{\"cwd\":\"/b\",\"text\":\"x\"}\n")
            .unwrap();
        let loaded = here.load().unwrap();
        assert_eq!(loaded[0], prompt);
        assert_eq!(loaded[1], Prompt::unknown("é".into()));
        assert_eq!(loaded.len(), 2);
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&dir), mode(&here.path)), (0o700, 0o600));

        // Trimming keeps the newest.
        let big = "x".repeat(900 * 1024);
        for index in 0..6 {
            here.append(&[format!("{index}{big}").as_str().into()])
                .unwrap();
        }
        assert!(fs::metadata(&here.path).unwrap().len() <= FILE_BYTES);
        assert!(here.load().unwrap().last().unwrap().text().starts_with('5'));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn escapes_count_towards_the_limits() {
        let dir = scratch("escapes");
        let store = PromptStore::at(&dir, "/a");
        store
            .append(&["\u{1}".repeat(LINE_BYTES / 2).as_str().into()])
            .unwrap();
        assert!(
            !store.path.exists(),
            "its line would be three times as long"
        );
        let size = || fs::metadata(&store.path).unwrap().len();
        let controls = "\u{1}".repeat(LINE_BYTES / 8);
        let mut trims = 0;
        for index in 0..12 {
            let before = if index == 0 { 0 } else { size() };
            store
                .append(&[format!("{index}{controls}").as_str().into()])
                .unwrap();
            if size() < before {
                trims += 1;
                assert!(size() <= FILE_BYTES / 2);
            }
        }
        assert_eq!(trims, 2, "not on every append");
        let mode = fs::metadata(&store.path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert!(!store.path.with_extension("tmp").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_crash_or_an_oversized_file_costs_no_later_prompt() {
        let dir = scratch("crash");
        let store = PromptStore::at(&dir, "/a");
        store.append(&["first".into()]).unwrap();
        let mut file = OpenOptions::new().append(true).open(&store.path).unwrap();
        file.write_all(b"{\"cwd\":\"/a\",\"te").unwrap();
        store.append(&["second".into()]).unwrap();
        assert_eq!(store.load().unwrap(), ["first", "second"]);
        // Only the end of a file this large is read.
        file.set_len(FILE_BYTES * 1024).unwrap();
        store.append(&["third".into()]).unwrap();
        assert_eq!(store.load().unwrap(), ["third"]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn windows_that_write_at_once_lose_nothing_new() {
        let dir = scratch("windows");
        let store = PromptStore::at(&dir, "/a");
        let big = "x".repeat(LINE_BYTES - 64);
        for _ in 0..4 {
            store.append(&[big.as_str().into()]).unwrap();
        }
        // One of these trims the file while the others wait to write.
        let size = fs::metadata(&store.path).unwrap().len();
        std::thread::scope(|scope| {
            for window in 0..4 {
                let store = &store;
                scope.spawn(move || {
                    for index in 0..10 {
                        let prompt = format!("{window} {index}");
                        store.append(&[prompt.as_str().into()]).unwrap();
                    }
                });
            }
        });
        assert!(fs::metadata(&store.path).unwrap().len() < size);
        let loaded = store.load().unwrap();
        let small = loaded.iter().filter(|prompt| prompt.text().len() < 9);
        assert_eq!(small.count(), 40);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn trimming_keeps_a_directory_that_shares_the_file_name() {
        let dir = scratch("collision");
        let here = PromptStore::at(&dir, "/a");
        let there = PromptStore {
            path: here.path.clone(),
            cwd: "/b".into(),
        };
        let big = "x".repeat(LINE_BYTES * 3 / 4);
        for _ in 0..5 {
            here.append(&[big.as_str().into()]).unwrap();
        }
        there.append(&["theirs".into()]).unwrap();
        here.append(&[big.as_str().into()]).unwrap();
        assert!(fs::metadata(&here.path).unwrap().len() < FILE_BYTES);
        assert_eq!(there.load().unwrap(), ["theirs"]);
        fs::remove_dir_all(dir).unwrap();
    }
}
