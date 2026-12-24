//! Sent prompts on disk, one private file per launch directory, so Up and
//! Ctrl-R reach earlier sessions (ADR 0024).
use crate::{managed, prompt_history::Prompt};
use rustix::fs::{FlockOperation, flock};
use std::{
    fs::{File, OpenOptions, Permissions},
    io::{self, Read, Seek, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

/// Prompts kept when a file is trimmed, and the size that triggers it.
const KEPT: usize = 100;
const FILE_BYTES: u64 = 4 * 1024 * 1024;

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
        flock(&file, FlockOperation::LockShared)?;
        self.read(&mut file)
    }

    fn read(&self, file: &mut File) -> io::Result<Vec<Prompt>> {
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let mut prompts: Vec<_> = bytes
            .rsplit(|&byte| byte == b'\n')
            .filter_map(|line| Prompt::from_json(line, &self.cwd))
            .take(KEPT)
            .collect();
        prompts.reverse();
        Ok(prompts)
    }

    /// Adds prompts at the end; other windows may be adding theirs.
    pub fn append(&self, prompts: &[Prompt]) -> io::Result<()> {
        if let Some(dir) = self.path.parent() {
            managed::private_dir(dir)?;
        }
        let mut file = OpenOptions::new()
            .read(true)
            .append(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&self.path)?;
        file.set_permissions(Permissions::from_mode(0o600))?;
        flock(&file, FlockOperation::LockExclusive)?;
        self.write(&mut file, prompts)?;
        if file.metadata()?.len() > FILE_BYTES {
            file.rewind()?;
            let mut kept = self.read(&mut file)?;
            let mut bytes: u64 = kept.iter().map(|prompt| prompt.text().len() as u64).sum();
            while bytes > FILE_BYTES / 2 && kept.len() > 1 {
                bytes -= kept.remove(0).text().len() as u64;
            }
            file.set_len(0)?;
            self.write(&mut file, &kept)?;
        }
        Ok(())
    }

    fn write(&self, file: &mut File, prompts: &[Prompt]) -> io::Result<()> {
        let lines: String = prompts
            .iter()
            .map(|prompt| prompt.to_json(&self.cwd) + "\n")
            .collect();
        file.write_all(lines.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::composer::Composer;

    #[test]
    fn prompts_come_back_as_they_looked_for_their_directory_only() {
        let dir = std::env::temp_dir().join(format!("dshrs-prompts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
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
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&dir), mode(&here.path)), (0o700, 0o600));

        // Trimming keeps the newest.
        let big = "x".repeat(900 * 1024);
        for index in 0..6 {
            here.append(&[format!("{index}{big}").as_str().into()])
                .unwrap();
        }
        assert!(std::fs::metadata(&here.path).unwrap().len() <= FILE_BYTES);
        assert!(here.load().unwrap().last().unwrap().text().starts_with('5'));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
