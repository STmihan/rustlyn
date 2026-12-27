//! Files kept between runs: written whole or not at all, and read back only
//! as they were written.

use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::fingerprint::hash;

/// How much is summed at once.
const BLOCK: usize = 1 << 20;

/// Of the checksum at the end.
const SUM: usize = 8;

/// Makes a folder of ours and keeps git out of it, whatever the repository
/// ignores. Asked each time something is written: the folder may be deleted
/// at any moment, by whoever runs out of space or trusts it no more.
pub(crate) fn make_folder(folder: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(folder)?;
    let ignored = folder.join(".gitignore");
    if !ignored.is_file() {
        std::fs::write(ignored, "*\n")?;
    }
    Ok(())
}

/// Writes `file` with `write`, beside its place and renamed into it: a
/// process that dies halfway leaves the old file, and not half a new one.
pub(crate) fn write(
    file: &Path,
    write: impl FnOnce(&mut std::fs::File) -> std::io::Result<()>,
) -> std::io::Result<()> {
    // Two sessions of one process may write the same file at once.
    static WRITTEN: AtomicU64 = AtomicU64::new(0);
    if let Some(parent) = file.parent() {
        make_folder(parent)?;
    }
    remove_abandoned(file);
    let partial = file.with_extension(format!(
        "{}-{}.partial",
        std::process::id(),
        WRITTEN.fetch_add(1, Ordering::Relaxed)
    ));
    let written = std::fs::File::create(&partial)
        .and_then(|mut out| write(&mut out))
        .and_then(|()| std::fs::rename(&partial, file));
    if written.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    written
}

/// Removes what processes that ended while they wrote `file` left beside it:
/// partial copies nothing has been written to for longer than the pauses of
/// a process still writing one.
fn remove_abandoned(file: &Path) {
    const ABANDONED: Duration = Duration::from_secs(60);
    let (Some(folder), Some(stem)) = (file.parent(), file.file_stem()) else {
        return;
    };
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let path = entry.path();
        let is_partial = path.extension().is_some_and(|end| end == "partial")
            && path
                .file_stem()
                .is_some_and(|name| Path::new(name).file_stem() == Some(stem));
        let is_old = || {
            let modified = entry.metadata().and_then(|metadata| metadata.modified());
            modified.is_ok_and(|time| time.elapsed().is_ok_and(|age| age > ABANDONED))
        };
        if is_partial && is_old() {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Writes to `out` what is to be read back with [`whole`], a checksum after
/// it. What a disk, a cable or a program that synchronises folders makes of
/// a file otherwise reads as well as the file did, and answers wrongly.
#[derive(Debug)]
pub(crate) struct Summed<W: Write> {
    out: W,
    block: Vec<u8>,
    sum: u64,
}

impl<W: Write> Summed<W> {
    pub(crate) fn new(out: W) -> Self {
        Self {
            out,
            block: Vec::new(),
            sum: 0,
        }
    }

    /// Writes the checksum. Without it nothing written is read.
    pub(crate) fn finish(mut self) -> std::io::Result<()> {
        self.write_block()?;
        self.out.write_all(&self.sum.to_le_bytes())?;
        self.out.flush()
    }

    fn write_block(&mut self) -> std::io::Result<()> {
        self.sum = add(self.sum, &self.block);
        self.out.write_all(&self.block)?;
        self.block.clear();
        Ok(())
    }
}

impl<W: Write> Write for Summed<W> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let taken = bytes.len().min(BLOCK - self.block.len());
        self.block.extend_from_slice(&bytes[..taken]);
        if self.block.len() == BLOCK {
            self.write_block()?;
        }
        Ok(taken)
    }

    /// Whole blocks only are handed on: the rest is at [`Self::finish`].
    fn flush(&mut self) -> std::io::Result<()> {
        self.out.flush()
    }
}

/// What [`Summed`] was given, or `None` where the bytes are not what it
/// wrote.
pub(crate) fn whole(bytes: &[u8]) -> Option<&[u8]> {
    let (body, sum) = bytes.split_at_checked(bytes.len().checked_sub(SUM)?)?;
    let mut blocks = body.chunks_exact(BLOCK);
    let found = blocks.by_ref().fold(0, add);
    let found = add(found, blocks.remainder());
    (found.to_le_bytes() == *sum).then_some(body)
}

fn add(sum: u64, block: &[u8]) -> u64 {
    let mut both = [0u8; 16];
    both[..8].copy_from_slice(&sum.to_le_bytes());
    both[8..].copy_from_slice(&hash(block).to_le_bytes());
    hash(&both)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summed(bytes: &[u8], step: usize) -> Vec<u8> {
        let mut out = Vec::new();
        let mut summed = Summed::new(&mut out);
        for part in bytes.chunks(step) {
            summed.write_all(part).expect("written");
        }
        summed.finish().expect("written");
        out
    }

    #[test]
    fn what_was_written_is_read_and_nothing_else() {
        for length in [0, 1, 9, BLOCK - 1, BLOCK, BLOCK + 1, 2 * BLOCK] {
            let bytes: Vec<u8> = (0..length).map(|at| (at * 7) as u8).collect();
            let written = summed(&bytes, 1000);
            assert_eq!(whole(&written), Some(&bytes[..]), "{length}");
            assert_eq!(written, summed(&bytes, BLOCK * 3), "{length}");
            for at in [0, length / 2, length, written.len() - 1] {
                let mut damaged = written.clone();
                damaged[at] ^= 1;
                assert_eq!(whole(&damaged), None, "{length}: byte {at}");
            }
            assert_eq!(whole(&written[..written.len() - 1]), None);
        }
        assert_eq!(whole(b"short"), None);
    }

    #[test]
    fn a_file_is_written_whole_and_what_was_abandoned_goes() {
        let folder = std::env::temp_dir().join(format!("rustlyn-kept-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let file = folder.join("outlines.bin");
        write(&file, |out| out.write_all(b"one")).expect("written");
        assert_eq!(std::fs::read(&file).expect("there"), b"one");
        assert_eq!(
            std::fs::read(folder.join(".gitignore")).expect("there"),
            b"*\n"
        );

        // One that a process left an hour ago, and one being written now.
        let old = folder.join("outlines.12-0.partial");
        let hour = std::time::SystemTime::now() - Duration::from_secs(3600);
        let left = std::fs::File::create(&old).expect("created");
        left.set_modified(hour).expect("an older time");
        drop(left);
        let new = folder.join("outlines.13-0.partial");
        std::fs::write(&new, "").expect("written");
        let other = folder.join("compilation.12-0.partial");
        let left = std::fs::File::create(&other).expect("created");
        left.set_modified(hour).expect("an older time");
        drop(left);
        let failed = write(&file, |out| {
            out.write_all(b"half")?;
            Err(std::io::Error::other("no space"))
        });
        assert!(failed.is_err());
        assert_eq!(std::fs::read(&file).expect("there"), b"one");
        assert!(!old.exists() && new.exists() && other.exists());
        assert_eq!(std::fs::read_dir(&folder).expect("there").count(), 4);

        // The folder deleted meanwhile.
        std::fs::remove_dir_all(&folder).expect("removed");
        write(&file, |out| out.write_all(b"two")).expect("written");
        assert!(folder.join(".gitignore").is_file());
        let _ = std::fs::remove_dir_all(&folder);
    }
}
