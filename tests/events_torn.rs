//! A write the file system cuts short must not leave half a line for the next event to join.
//! One test only: the file size limit and the SIGXFSZ disposition belong to the whole process.

use std::fs;
use std::time::{Duration, UNIX_EPOCH};

use katabatic::events::{Event, Writer};

fn set_soft_file_size_limit(soft: libc::rlim_t) -> libc::rlimit {
    let mut old = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `old` and `new` are valid rlimit values for the calls that read and write them.
    unsafe {
        assert_eq!(libc::getrlimit(libc::RLIMIT_FSIZE, &mut old), 0);
        let new = libc::rlimit {
            rlim_cur: soft,
            rlim_max: old.rlim_max,
        };
        assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &new), 0);
    }
    old
}

#[test]
fn a_line_cut_short_by_the_file_system_leaves_no_fragment_in_the_file() {
    let root = std::env::temp_dir().join(format!("katabatic-events-torn-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    // 2026-01-02T03:04:05Z
    let at = UNIX_EPOCH + Duration::from_secs(1_767_323_045);
    let file = root.join("events").join("2026-01-02.jsonl");
    let mut writer = Writer::new(&root, Vec::new()).unwrap();
    writer.write(at, &Event::Stopping).unwrap();
    let whole = fs::metadata(&file).unwrap().len();

    // The next write is let through for a few bytes, then refused: a short write, then EFBIG.
    // SAFETY: ignoring a signal is always sound; the default would end the process.
    unsafe { libc::signal(libc::SIGXFSZ, libc::SIG_IGN) };
    let old = set_soft_file_size_limit(whole + 10);
    let torn = writer.write(at, &Event::Stopping);
    set_soft_file_size_limit(old.rlim_cur);
    assert!(torn.is_err());

    writer.write(at, &Event::Stopping).unwrap();
    drop(writer);
    let text = fs::read_to_string(&file).unwrap();
    for line in text.lines() {
        serde_json::from_str::<serde_json::Value>(line)
            .unwrap_or_else(|e| panic!("{line:?} is not a whole event: {e}"));
    }
    assert_eq!(text.lines().count(), 2, "{text:?}");
    let _ = fs::remove_dir_all(&root);
}
