//! Reading the lines a launcher writes on its report pipe.
//!
//! spindrift's record names stay in this file; the rest of Katabatic sees `Record`.

use std::path::PathBuf;

use serde::Deserialize;

/// The report format version this reader understands.
const VERSION: u64 = 1;

/// The most a report line may hold, newline included: spindrift's `report.MaxLine`.
pub const MAX_LINE: usize = 4096;

#[derive(Debug, Clone, PartialEq)]
pub enum Record {
    /// A Box began on an issue (the first one is the claim).
    BoxStarted {
        issue: String,
        phase: String,
        /// Absent for a recovery Box, which has no pass of its own.
        pass_log: Option<String>,
        record_id: Option<String>,
    },
    /// The launcher's verdict on an issue. `outcome` is `None` for a state this reader does not know.
    Settled {
        issue: String,
        outcome: Option<Outcome>,
        note: Option<NoteClass>,
        pr_url: Option<String>,
        record_id: Option<String>,
    },
    /// A record that decides nothing, reported as it is read.
    Event(Event),
}

/// What a Child reports along the way that decides neither its claim nor its outcome.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// A further Box of the claimed issue: a fix pass, a conflict resolution, a retry.
    Box {
        phase: String,
        /// Absolute.
        pass_log: Option<PathBuf>,
    },
    Model {
        model: String,
        role: String,
    },
    CiWait {
        pr_url: String,
        run_url: Option<String>,
    },
    ImageBuildStarted,
    ImageBuildFinished,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Complete,
    Failed,
    Ambiguous,
    Recoverable,
}

/// What a settled record's note says about why the issue was given up on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoteClass {
    BudgetExhausted,
    LimitGiveUp,
}

#[derive(Deserialize)]
struct Line {
    v: u64,
    event: String,
    issue: Option<String>,
    phase: Option<String>,
    pass_log: Option<String>,
    state: Option<String>,
    note: Option<String>,
    pr_url: Option<String>,
    run_url: Option<String>,
    record_id: Option<String>,
    model: Option<String>,
    model_role: Option<String>,
}

/// `None` for a line this reader does not act on: another version, another
/// record type, or text that is not a record.
pub fn decode(line: &str) -> Option<Record> {
    let line: Line = serde_json::from_str(line).ok()?;
    if line.v != VERSION {
        return None;
    }
    match line.event.as_str() {
        "box" => Some(Record::BoxStarted {
            issue: line.issue?,
            phase: line.phase?,
            pass_log: line.pass_log,
            record_id: line.record_id,
        }),
        "settled" => Some(Record::Settled {
            issue: line.issue?,
            outcome: line.state.as_deref().and_then(outcome),
            note: line.note.as_deref().and_then(note_class),
            pr_url: line.pr_url,
            record_id: line.record_id,
        }),
        "model" => Some(Record::Event(Event::Model {
            model: line.model?,
            role: line.model_role?,
        })),
        "ci_wait" => Some(Record::Event(Event::CiWait {
            pr_url: line.pr_url?,
            run_url: line.run_url,
        })),
        "image_build" => match line.state.as_deref()? {
            "started" => Some(Record::Event(Event::ImageBuildStarted)),
            "finished" => Some(Record::Event(Event::ImageBuildFinished)),
            _ => None,
        },
        _ => None,
    }
}

fn outcome(state: &str) -> Option<Outcome> {
    match state {
        "complete" => Some(Outcome::Complete),
        "failed" => Some(Outcome::Failed),
        "ambiguous" => Some(Outcome::Ambiguous),
        "recoverable" => Some(Outcome::Recoverable),
        _ => None,
    }
}

/// By prefix, since the text after it is free-form. Both prefixes are
/// spindrift's: `budget-exhausted:` from settle/pr_lander.go, and
/// `limit-exhausted:` from `ErrLimitExhausted` wrapped with `%w: ` in
/// dispatch/retry.go and carried to the note by `FailureNote`
/// (dispatch/result.go). A clipped note keeps its start, so the prefix survives.
fn note_class(note: &str) -> Option<NoteClass> {
    if note.starts_with("budget-exhausted:") {
        Some(NoteClass::BudgetExhausted)
    } else if note.starts_with("limit-exhausted:") {
        Some(NoteClass::LimitGiveUp)
    } else {
        None
    }
}
