//! Supervising one Child: a launcher run for a single issue of a Project.

use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::launch::{self, Host, Project, Report, Run};
use crate::report::{self, Record};
pub use crate::report::{Event, NoteClass, Outcome, RecoverOutcome};
use crate::secrets::FileProblem;

/// Keeps names unique when the wall clock repeats a stamp (it can step back).
static SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// How long Katabatic waits for a Child it asked to abort, unless the `Child` says otherwise.
pub const ABORT_WAIT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Research,
    Work,
    Recover,
}

impl Kind {
    /// The launcher subcommand for the kind: spindrift's verb for work is
    /// `dispatch`, not the kind's name.
    fn argument(self) -> &'static str {
        match self {
            Kind::Research => "research",
            Kind::Work => "dispatch",
            Kind::Recover => "recover",
        }
    }

    /// Arguments after the shared one-issue flags.
    fn extra_arguments(self) -> &'static [&'static str] {
        match self {
            Kind::Research | Kind::Work => &[],
            // The Demand probe counts Stranded claims, so the Child must adopt them too.
            Kind::Recover => &["--include-stranded"],
        }
    }
}

pub struct Child {
    pub slot: u32,
    pub kind: Kind,
    pub time_limit: Duration,
    /// How long to wait, after asking the Child to abort, before reporting that it did not stop.
    /// [`ABORT_WAIT`] is the default.
    pub abort_wait: Duration,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    Started {
        project: String,
        slot: u32,
        kind: Kind,
        start: SystemTime,
        /// Absolute path of the file that receives the Child's stdout and stderr.
        child_log: PathBuf,
    },
    Ended(End),
    /// The Child was asked to abort and was still running when `abort_wait` passed. Katabatic
    /// stops waiting but does not kill it: `Ended` follows when it ends, by exiting or by the
    /// time limit.
    DidNotStop {
        project: String,
        slot: u32,
        abort_wait: Duration,
    },
    /// Nothing was started: credentials the Project needs are not usable.
    /// Names and paths only, never a value.
    Held {
        project: String,
        slot: u32,
        missing: Vec<Vec<String>>,
        files: Vec<(PathBuf, FileProblem)>,
    },
    /// The Child's first Box record: it has taken an issue.
    Claimed {
        project: String,
        slot: u32,
        kind: Kind,
        issue: String,
        phase: String,
        at: SystemTime,
        record_id: Option<String>,
        /// Absolute; `None` for a Box that has no pass log.
        pass_log: Option<PathBuf>,
    },
    /// Something the Child reported that changes neither its claim nor its outcome.
    Event {
        project: String,
        slot: u32,
        event: Event,
    },
}

/// Asks a started Child to stop. Inert when nothing was started.
#[derive(Debug, Clone, Default)]
pub struct Stop {
    /// Requests made so far: the launcher counts the signals it gets, so the
    /// kind sent depends on how many came before. Says nothing of what was delivered.
    requests: Arc<AtomicU32>,
    /// Set when the abort signal reached a live launcher; see `Signaller::signal_then`.
    aborted: Arc<AtomicBool>,
    launcher: launch::Signaller,
    /// `None` for a Stop that holds no launcher: there is nothing to give up on.
    give_up: Option<GiveUp>,
    /// `None` for a Stop that holds no launcher.
    launched: Option<Launched>,
}

/// What the edge needs of a started Child before its `Started` message is heard. It repeats
/// what `Started` carries because the core's `ChildStarted` record is printed first.
#[derive(Debug, Clone)]
struct Launched {
    child_log: PathBuf,
    start: SystemTime,
}

/// What the bound's timer needs to report that an aborting Child did not stop.
#[derive(Debug, Clone)]
struct GiveUp {
    messages: Sender<Message>,
    project: String,
    slot: u32,
    abort_wait: Duration,
}

impl Stop {
    /// The Child's log. It exists once `start` has returned: the launcher's output file is
    /// created before the launcher is spawned.
    pub fn child_log(&self) -> Option<&Path> {
        self.launched.as_ref().map(|l| l.child_log.as_path())
    }

    /// The `start` of the Child's `Started` message.
    pub fn start(&self) -> Option<SystemTime> {
        self.launched.as_ref().map(|l| l.start)
    }

    /// The first request lets the Child finish its issue (SIGTERM), the second asks it to abort
    /// (SIGINT); later ones send nothing, as the launcher reads no third signal.
    pub fn request(&self) {
        // A different signal each time: same-kind deliveries can coalesce into one.
        match self.requests.fetch_add(1, Ordering::SeqCst) {
            0 => {
                self.launcher.signal(libc::SIGTERM);
            }
            1 => {
                let aborted = &self.aborted;
                if self
                    .launcher
                    .signal_then(libc::SIGINT, || aborted.store(true, Ordering::SeqCst))
                    && let Some(give_up) = self.give_up.clone()
                {
                    let launcher = self.launcher.clone();
                    // A thread, not a wait here: the caller must not block for the bound.
                    thread::spawn(move || {
                        // Sent under the pid lock, which the waiter takes to clear the pid before
                        // its report: `Ended` can never come before this message. Returns early
                        // once the launcher is reaped, so this thread does not keep the channel
                        // open.
                        launcher.after_unless_reaped(give_up.abort_wait, || {
                            let _ = give_up.messages.send(Message::DidNotStop {
                                project: give_up.project,
                                slot: give_up.slot,
                                abort_wait: give_up.abort_wait,
                            });
                        });
                    });
                }
            }
            _ => {}
        }
    }
}

pub fn start(
    host: &Host,
    project: &Project,
    child: Child,
    messages: Sender<Message>,
) -> io::Result<Stop> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let output = format!("katabatic-child-{nanos}-{sequence}.log");
    // The launcher runs inside the state directory, so a relative path would mislead its reader.
    // Resolved before anything is sent: a failure after `Started` would leave no `Ended` to follow it.
    let state_dir = std::path::absolute(launch::state_dir(host, &project.name))?;
    let child_log = state_dir.join(&output);
    let log_path = child_log.clone();
    let (read, write) = launch::report_pipe()?;
    let (tx, rx) = mpsc::channel();
    let start = SystemTime::now();
    let launcher = launch::start(
        host,
        project,
        Run {
            args: [
                child.kind.argument(),
                "--max-jobs",
                "1",
                "--max-parallel",
                "1",
                "--continuous-dispatch=0",
                "--no-build",
            ]
            .into_iter()
            .chain(child.kind.extra_arguments().iter().copied())
            .map(String::from)
            .collect(),
            time_limit: child.time_limit,
            output: Some(output),
            env: BTreeMap::from([("SPINDRIFT_SKIP_LATE_MERGE_SWEEP".into(), "1".into())]),
            report_pipe: Some(write),
        },
        tx,
    )?;
    // Held and the state directory report are sent before launch::start returns; a very fast
    // exit may be here too, and is kept. The Child ignores the state directory report.
    let early = loop {
        match rx.try_recv() {
            Ok(Report::Held { missing, files, .. }) => {
                let _ = messages.send(Message::Held {
                    project: project.name.clone(),
                    slot: child.slot,
                    missing,
                    files,
                });
                return Ok(Stop::default());
            }
            // A start ignores it, so a directory deleted and recreated during the run keeps its
            // earlier stamp in the core; deletion during a run is not handled.
            Ok(Report::StateDirectory { .. }) => {}
            Ok(report) => break Some(report),
            Err(_) => break None,
        }
    };
    let requests = Arc::<AtomicU32>::default();
    let aborted = Arc::<AtomicBool>::default();
    let seen = Arc::clone(&aborted);
    let project = project.name.clone();
    let give_up = Some(GiveUp {
        messages: messages.clone(),
        project: project.clone(),
        slot: child.slot,
        abort_wait: child.abort_wait,
    });
    let _ = messages.send(Message::Started {
        project: project.clone(),
        slot: child.slot,
        kind: child.kind,
        start,
        child_log: child_log.clone(),
    });
    thread::spawn(move || {
        let mut pass_logs: Vec<PathBuf> = Vec::new();
        let mut claim: Option<Claim> = None;
        let mut settled: Option<Settled> = None;
        let mut reader = BufReader::new(read);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            // Bytes, not lines(): one line that is not UTF-8 must not end the reading of the pipe.
            match (&mut reader)
                .take(report::MAX_LINE as u64)
                .read_until(b'\n', &mut buf)
            {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            if buf.len() == report::MAX_LINE && buf.last() != Some(&b'\n') {
                // Too long to be a record: drop the rest of the line, as spindrift's reader does.
                note_undecodable(&messages, &project, child.slot, &buf);
                match reader.skip_until(b'\n') {
                    Ok(0) | Err(_) => break,
                    Ok(_) => continue,
                }
            }
            let decoded = std::str::from_utf8(&buf)
                .map_err(|_| report::Undecodable)
                .and_then(report::decode);
            let record = match decoded {
                Ok(record) => record,
                Err(report::Undecodable) => {
                    note_undecodable(&messages, &project, child.slot, &buf);
                    continue;
                }
            };
            match record {
                // A later Box is a retry or a fix pass of the same Dispatch, not a second claim.
                // A recover Child's claim is spindrift's "recover"-phase record (PhaseRecover),
                // which starts no Box; a Box of another phase before it is no claim.
                Some(Record::BoxStarted {
                    issue,
                    phase,
                    record_id,
                    pass_log,
                }) if claim.is_none()
                    && (child.kind != Kind::Recover || phase == report::RECOVER_PHASE) =>
                {
                    // The launcher wrote it relative to the directory it runs in.
                    let pass_log = pass_log.map(|p| state_dir.join(p));
                    pass_logs.extend(pass_log.clone());
                    let at = SystemTime::now();
                    let _ = messages.send(Message::Claimed {
                        project: project.clone(),
                        slot: child.slot,
                        kind: child.kind,
                        issue: issue.clone(),
                        phase,
                        at,
                        record_id: record_id.clone(),
                        pass_log,
                    });
                    claim = Some(Claim {
                        issue,
                        at,
                        record_id,
                    });
                }
                Some(Record::BoxStarted {
                    issue,
                    phase,
                    pass_log,
                    ..
                }) if claim.as_ref().is_some_and(|c| c.issue == issue) => {
                    let pass_log = pass_log.map(|p| state_dir.join(p));
                    pass_logs.extend(pass_log.clone());
                    let _ = messages.send(Message::Event {
                        project: project.clone(),
                        slot: child.slot,
                        event: Event::Box { phase, pass_log },
                    });
                }
                Some(Record::Event(event)) => {
                    let _ = messages.send(Message::Event {
                        project: project.clone(),
                        slot: child.slot,
                        event,
                    });
                }
                Some(Record::Settled {
                    issue,
                    outcome,
                    note,
                    why,
                    pr_url,
                    record_id,
                    recover,
                }) if claim.as_ref().is_some_and(|c| c.issue == issue) => {
                    settled = Some(Settled {
                        note,
                        why,
                        outcome,
                        pr_url,
                        record_id,
                        recover,
                    });
                }
                _ => {}
            }
        }
        let Some(report) = early.or_else(|| {
            rx.iter()
                .find(|r| !matches!(r, Report::StateDirectory { .. }))
        }) else {
            return;
        };
        let exit = match report {
            Report::Exited { code, signal, .. } => Exit::Exited { code, signal },
            Report::TimedOut { time_limit, .. } => Exit::TimedOut { time_limit },
            Report::Held { .. } => return,
            Report::StateDirectory { .. } => {
                unreachable!("state directory reports are skipped above")
            }
        };
        let reason = match (&exit, &claim) {
            (
                Exit::Exited {
                    code: Some(code), ..
                },
                None,
            ) => Some(Reason::from_code(*code)),
            _ => None,
        };
        // Set under the lock the waiter clears the pid with, so before the report this follows:
        // true only if the abort reached a launcher that was still unreaped.
        let stopped_on_request = matches!(exit, Exit::Exited { .. }) && seen.load(Ordering::SeqCst);
        let record_id = settled
            .as_ref()
            .and_then(|s| s.record_id.clone())
            .or_else(|| claim.as_ref().and_then(|c| c.record_id.clone()));
        let _ = messages.send(Message::Ended(End {
            project,
            slot: child.slot,
            kind: child.kind,
            issue: claim.as_ref().map(|c| c.issue.clone()),
            start,
            claim: claim.as_ref().map(|c| c.at),
            exit,
            reason,
            stopped_on_request,
            record_id,
            pr_url: settled.as_ref().and_then(|s| s.pr_url.clone()),
            child_log,
            pass_logs,
            settle: settled.map(|s| Settle {
                outcome: s.outcome,
                note: s.note,
                why: s.why,
                recover: s.recover,
            }),
        }));
    });
    Ok(Stop {
        requests,
        aborted,
        launcher,
        give_up,
        launched: Some(Launched {
            child_log: log_path,
            start,
        }),
    })
}

struct Claim {
    issue: String,
    at: SystemTime,
    record_id: Option<String>,
}

struct Settled {
    note: Option<NoteClass>,
    why: Option<String>,
    outcome: Option<Outcome>,
    pr_url: Option<String>,
    record_id: Option<String>,
    recover: Option<RecoverOutcome>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct End {
    pub project: String,
    pub slot: u32,
    pub kind: Kind,
    /// Known only when the Child claimed one.
    pub issue: Option<String>,
    pub start: SystemTime,
    pub claim: Option<SystemTime>,
    pub exit: Exit,
    /// Why a Child that exited with a code made no claim; `None` when it
    /// claimed, was killed by a signal, or timed out.
    pub reason: Option<Reason>,
    /// The launcher ended, by exit or by a signal, after the abort (the second stop request)
    /// reached it still running. False after a drain alone, when it was already gone, and for a
    /// timeout; not read from the exit code, which a drained launcher shares.
    pub stopped_on_request: bool,
    pub record_id: Option<String>,
    pub pr_url: Option<String>,
    pub child_log: PathBuf,
    /// Every Pass log the Child's Boxes announced, in order, as absolute paths.
    pub pass_logs: Vec<PathBuf>,
    /// What the Child's own settled record for the claimed issue said; never
    /// inferred from the exit. `None` when no such record arrived.
    pub settle: Option<Settle>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settle {
    /// `None` for a state this reader does not know.
    pub outcome: Option<Outcome>,
    pub note: Option<NoteClass>,
    /// The record's note text as the launcher wrote it; absent when empty.
    pub why: Option<String>,
    /// Read from the settled record's `outcome` field, which the pinned spindrift writes only for a
    /// recover settle; the Child's kind is not consulted.
    pub recover: Option<RecoverOutcome>,
}

/// Why a Child ended without a claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    NothingToDo,
    NoneDispatchable,
    BoxAbsent,
    ConfigInvalid,
    StoppedOnRequest,
    Failed,
}

impl Reason {
    /// From spindrift's exit-code table (cmd/launcher/internal/exitcode,
    /// `DispatchTable`). An unknown code reads as `Failed`, as spindrift's
    /// `LookupDispatch` does; so do 0, 4 and 5, which are read as failed too.
    fn from_code(code: i32) -> Reason {
        match code {
            2 => Reason::NothingToDo,
            3 => Reason::NoneDispatchable,
            6 => Reason::ConfigInvalid,
            7 => Reason::StoppedOnRequest,
            8 => Reason::BoxAbsent,
            _ => Reason::Failed,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Exit {
    Exited {
        code: Option<i32>,
        signal: Option<i32>,
    },
    TimedOut {
        time_limit: Duration,
    },
}

fn note_undecodable(messages: &Sender<Message>, project: &str, slot: u32, raw: &[u8]) {
    let _ = messages.send(Message::Event {
        project: project.to_string(),
        slot,
        event: Event::undecodable(raw),
    });
}
