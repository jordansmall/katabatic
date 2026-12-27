//! Whole-file replacement: `replace` swaps a file's contents so a reader sees the old contents or
//! the new, never part of either. The contents are written to a temporary file beside the target
//! and renamed over it. Directories are not created, and nothing is synced to disk.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

static TEMPORARY: AtomicU64 = AtomicU64::new(0);

/// Replaces `target` whole, so a reader sees the old contents or the new. The parent directory
/// must exist (none is created), and nothing is synced to disk.
pub fn replace(target: &Path, contents: &[u8]) -> io::Result<()> {
    let name = target
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "target has no file name"))?;
    // Unique per writer, so two writers of one file (a command and the Dashboard) never share a
    // temporary. The leading dot and `.tmp` keep it out of any `.json` listing.
    let mut temporary = OsString::from(".");
    temporary.push(name);
    temporary.push(format!(
        ".{}.{}.tmp",
        std::process::id(),
        TEMPORARY.fetch_add(1, Ordering::Relaxed)
    ));
    let temporary = target.with_file_name(temporary);
    fs::write(&temporary, contents)
        .and_then(|()| fs::rename(&temporary, target))
        .inspect_err(|_| {
            let _ = fs::remove_file(&temporary);
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "katabatic-whole-file-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_reader_sees_the_old_contents_or_the_new_never_part_of_either() {
        let dir = scratch("reader");
        let target = dir.join("record.json");
        let a = vec![b'a'; 1 << 20];
        let b = vec![b'b'; 1 << 20];
        replace(&target, &a).unwrap();

        let done = Arc::new(AtomicBool::new(false));
        let writer = {
            let (target, a, b, done) = (target.clone(), a.clone(), b.clone(), done.clone());
            std::thread::spawn(move || {
                for i in 0..200 {
                    replace(&target, if i % 2 == 0 { &b } else { &a }).unwrap();
                }
                done.store(true, Ordering::Release);
            })
        };
        loop {
            // Sampled before the read, so a read happens even if the writer finishes first.
            let finished = done.load(Ordering::Acquire);
            let seen = fs::read(&target).unwrap();
            assert!(
                seen == a || seen == b,
                "a reader saw {} bytes of neither",
                seen.len()
            );
            if finished {
                break;
            }
        }
        writer.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn writers_replacing_one_file_together_leave_one_whole_file_and_no_temporary() {
        let dir = scratch("writers");
        let target = dir.join("record.json");
        let writers = 4;
        let barrier = Arc::new(std::sync::Barrier::new(writers));
        let contents: Vec<Vec<u8>> = (0..writers)
            .map(|i| vec![b'a' + i as u8; 100_000 + i])
            .collect();
        let handles: Vec<_> = contents
            .iter()
            .cloned()
            .map(|mine| {
                let (target, barrier) = (target.clone(), barrier.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    for _ in 0..200 {
                        replace(&target, &mine).unwrap();
                    }
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
        let seen = fs::read(&target).unwrap();
        assert!(
            contents.contains(&seen),
            "the file is none of the writers' contents"
        );
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_replace_returns_the_error_and_leaves_nothing() {
        let dir = scratch("failed");
        let target = dir.join("missing").join("record.json");
        assert!(replace(&target, b"x").is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_rename_returns_the_error_and_removes_the_temporary() {
        let dir = scratch("rename");
        let target = dir.join("record.json");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("inside"), b"x").unwrap();
        assert!(replace(&target, b"x").is_err());
        let left: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(left, vec![OsString::from("record.json")]);
        let _ = fs::remove_dir_all(&dir);
    }
}
