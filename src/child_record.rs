//! Katabatic's own record of each running Child, kept under the State root. Not a Published
//! surface: a later Katabatic reads these to find the Children an earlier one left running.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Beside `projects/`, `events/`, `status.json`, `katabatic.lock` and `applied`, none of which it
/// may collide with.
pub const DIR: &str = "children";

/// What tells a process apart from a later one with the same id: its start time as the operating
/// system reports it. Only compared for equality; the unit differs by platform.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Token(pub u64);

/// New fields get `#[serde(default)]` so a record written by an earlier Katabatic still reads.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub id: u64,
    pub project: String,
    /// `recover`, `research` or `work`.
    pub kind: String,
    pub slot: u32,
    /// The Applied build the Child's Katabatic ran from.
    pub build: PathBuf,
    pub launcher_pid: u32,
    pub launcher_token: Token,
    /// Seconds since the Unix epoch.
    pub started_at: u64,
    #[serde(default)]
    pub claimed: bool,
    #[serde(default)]
    pub issue: Option<String>,
    pub log: PathBuf,
    pub pin: String,
    /// The spindrift version that built the Child's harness.
    pub spindrift_version: String,
    /// Absent when the Configuration was built from a dirty tree.
    #[serde(default)]
    pub configuration_revision: Option<String>,
}

pub fn directory(state_root: &Path) -> PathBuf {
    state_root.join(DIR)
}

/// The file a Child's record lives in; the Child id is unique for the life of a Katabatic.
pub fn path(state_root: &Path, record: &Record) -> PathBuf {
    directory(state_root).join(format!("{}.json", record.id))
}

/// Replace the Child's record. It is written beside the target and renamed into place, so a
/// reader sees the old record or the new one, never a part.
pub fn write(state_root: &Path, record: &Record) -> io::Result<()> {
    let mut text = serde_json::to_string_pretty(record).map_err(io::Error::other)?;
    text.push('\n');
    fs::create_dir_all(directory(state_root))?;
    let target = path(state_root, record);
    let temporary = target.with_extension("json.tmp");
    fs::write(&temporary, text)
        .and_then(|()| fs::rename(&temporary, &target))
        .inspect_err(|_| {
            let _ = fs::remove_file(&temporary);
        })
}

/// The start time the operating system reports for `pid`, or `None` when no such process exists
/// or it is a zombie. A zombie reads as gone: an orphan nobody reaps stays one for good.
#[cfg(target_os = "linux")]
pub fn start_token(pid: u32) -> Option<Token> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    parse_stat(&stat)
}

/// The command name is in parentheses and may itself hold spaces and parentheses, so the fields
/// are counted from the last `)`.
#[cfg(target_os = "linux")]
fn parse_stat(stat: &str) -> Option<Token> {
    let rest = &stat[stat.rfind(')')? + 1..];
    let mut fields = rest.split_whitespace();
    // `rest` starts at field 3, the state; the start time is field 22, in clock ticks since boot.
    if matches!(fields.next()?, "Z" | "X") {
        return None;
    }
    fields.nth(18)?.parse().ok().map(Token)
}

#[cfg(target_os = "macos")]
pub fn start_token(pid: u32) -> Option<Token> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    let got = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size,
        )
    };
    if got != size || info.pbi_status == libc::SZOMB {
        return None;
    }
    Some(Token(
        info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec,
    ))
}

/// Whether the live process `pid` is the one that had `token`, not a later one with the same id.
pub fn alive_as(pid: u32, token: Token) -> bool {
    start_token(pid) == Some(token)
}

/// Send `signal` to the record's launcher, only if it is still the process the record names; the
/// identity is checked immediately before `kill`, never earlier. Returns whether it was sent.
///
/// The check and the signal are not atomic, so a recycled pid in between is still possible but
/// needs a process to exit and the id to be reissued within microseconds.
pub fn signal_if_alive(record: &Record, signal: libc::c_int) -> bool {
    if !record.is_alive() {
        return false;
    }
    let Ok(pid) = libc::pid_t::try_from(record.launcher_pid) else {
        return false;
    };
    unsafe { libc::kill(pid, signal) == 0 }
}

impl Record {
    /// Whether the launcher this record names is still running.
    pub fn is_alive(&self) -> bool {
        alive_as(self.launcher_pid, self.launcher_token)
    }
}

/// Delete the Child's record; one already gone is not an error.
pub fn remove(state_root: &Path, record: &Record) -> io::Result<()> {
    match fs::remove_file(path(state_root, record)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Every readable record with the file it came from. A record that cannot be read or parsed is
/// reported and skipped, so one bad file does not hide the rest.
pub fn read_all(state_root: &Path) -> Vec<(PathBuf, Record)> {
    let Ok(entries) = fs::read_dir(directory(state_root)) else {
        return Vec::new();
    };
    let mut records = Vec::new();
    for entry in entries.flatten() {
        let file = entry.path();
        if file.extension().is_none_or(|e| e != "json") {
            continue;
        }
        match fs::read_to_string(&file)
            .map_err(|e| e.to_string())
            .and_then(|text| serde_json::from_str::<Record>(&text).map_err(|e| e.to_string()))
        {
            Ok(record) => records.push((file, record)),
            Err(error) => eprintln!("child record {}: {error}", file.display()),
        }
    }
    records
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;

    fn record(id: u64) -> Record {
        Record {
            id,
            project: "alpha".into(),
            kind: "work".into(),
            slot: 2,
            build: "/builds/one".into(),
            launcher_pid: 4242,
            launcher_token: Token(99),
            started_at: 1_700_000_000,
            claimed: false,
            issue: None,
            log: "/logs/child.log".into(),
            pin: "abc123".into(),
            spindrift_version: "1.2.3".into(),
            configuration_revision: Some("rev".into()),
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "katabatic-child-record-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn written_records_read_back() {
        let root = scratch("roundtrip");
        let (a, mut b) = (record(1), record(2));
        b.claimed = true;
        b.issue = Some("183".into());
        write(&root, &a).unwrap();
        write(&root, &b).unwrap();
        let mut all: Vec<Record> = read_all(&root).into_iter().map(|(_, r)| r).collect();
        all.sort_by_key(|r| r.id);
        assert_eq!(all, vec![a, b]);
    }

    #[test]
    fn writing_leaves_no_temporary_file() {
        let root = scratch("atomic");
        write(&root, &record(1)).unwrap();
        write(&root, &record(1)).unwrap();
        let names: Vec<_> = fs::read_dir(directory(&root))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("1.json")]);
    }

    #[test]
    fn reading_without_a_directory_finds_nothing() {
        assert!(read_all(&scratch("missing")).is_empty());
    }

    #[test]
    fn an_unreadable_record_does_not_hide_the_others() {
        let root = scratch("corrupt");
        write(&root, &record(1)).unwrap();
        fs::write(directory(&root).join("2.json"), "{not json").unwrap();
        assert_eq!(read_all(&root).len(), 1);
    }

    #[test]
    fn a_record_without_the_optional_fields_still_reads() {
        let root = scratch("older");
        let mut value = serde_json::to_value(record(1)).unwrap();
        for key in ["claimed", "issue", "configuration_revision"] {
            value.as_object_mut().unwrap().remove(key);
        }
        fs::create_dir_all(directory(&root)).unwrap();
        fs::write(directory(&root).join("1.json"), value.to_string()).unwrap();
        let all = read_all(&root);
        assert_eq!(all.len(), 1);
        assert!(!all[0].1.claimed && all[0].1.issue.is_none());
    }

    #[test]
    fn removing_a_record_removes_its_file() {
        let root = scratch("remove");
        write(&root, &record(1)).unwrap();
        write(&root, &record(2)).unwrap();
        remove(&root, &record(1)).unwrap();
        remove(&root, &record(1)).unwrap();
        let ids: Vec<u64> = read_all(&root).into_iter().map(|(_, r)| r.id).collect();
        assert_eq!(ids, vec![2]);
    }

    fn wait_until_exited_unreaped(child: &std::process::Child) {
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let status = unsafe {
            libc::waitid(
                libc::P_PID,
                child.id() as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOWAIT,
            )
        };
        assert_eq!(status, 0);
    }

    #[test]
    fn our_own_start_token_is_present_and_stable() {
        let first = start_token(std::process::id()).unwrap();
        assert_eq!(start_token(std::process::id()), Some(first));
    }

    #[test]
    fn a_reaped_process_has_no_token() {
        let mut child = std::process::Command::new("true").spawn().unwrap();
        child.wait().unwrap();
        assert_eq!(start_token(child.id()), None);
    }

    #[test]
    fn a_zombie_has_no_token() {
        let mut child = std::process::Command::new("true").spawn().unwrap();
        wait_until_exited_unreaped(&child);
        assert_eq!(start_token(child.id()), None);
        child.wait().unwrap();
    }

    #[test]
    fn alive_as_needs_the_recorded_token() {
        let pid = std::process::id();
        let token = start_token(pid).unwrap();
        assert!(alive_as(pid, token));
        assert!(!alive_as(pid, Token(token.0 + 1)));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_command_name_with_parentheses_and_spaces_does_not_shift_the_fields() {
        let stat = "12 (a) b (c) S 1 12 12 0 -1 4194304 1 0 0 0 0 0 0 0 20 0 1 0 777 1 2 3";
        assert_eq!(parse_stat(stat), Some(Token(777)));
        assert_eq!(parse_stat(&stat.replace(") S ", ") Z ")), None);
    }

    fn sleeper() -> std::process::Child {
        std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap()
    }

    #[test]
    fn a_signal_reaches_the_recorded_process() {
        let mut child = sleeper();
        let mut r = record(1);
        r.launcher_pid = child.id();
        r.launcher_token = start_token(child.id()).unwrap();
        assert!(signal_if_alive(&r, libc::SIGTERM));
        let status = child.wait().unwrap();
        assert_eq!(status.signal(), Some(libc::SIGTERM));
    }

    #[test]
    fn a_signal_is_not_sent_to_a_process_that_is_not_the_recorded_one() {
        let mut child = sleeper();
        let mut r = record(1);
        r.launcher_pid = child.id();
        r.launcher_token = Token(start_token(child.id()).unwrap().0 + 1);
        assert!(!signal_if_alive(&r, libc::SIGTERM));
        assert!(child.try_wait().unwrap().is_none());
        child.kill().unwrap();
        child.wait().unwrap();
    }
}
