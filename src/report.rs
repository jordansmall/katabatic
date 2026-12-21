//! Reading the lines a launcher writes on its report pipe.
//!
//! spindrift's record names stay in this file; the rest of Katabatic sees `Record`.

use serde::Deserialize;

/// The report format version this reader understands.
const VERSION: u64 = 1;

#[derive(Debug, Clone, PartialEq)]
pub enum Record {
    /// A Box began on an issue (the first one is the claim).
    BoxStarted {
        issue: String,
        phase: String,
        pass_log: String,
        record_id: Option<String>,
    },
    /// The launcher's verdict on an issue. `outcome` is `None` for a state this reader does not know.
    Settled {
        issue: String,
        outcome: Option<Outcome>,
        pr_url: Option<String>,
        record_id: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Complete,
    Failed,
    Ambiguous,
    Recoverable,
}

#[derive(Deserialize)]
struct Line {
    v: u64,
    event: String,
    issue: Option<String>,
    phase: Option<String>,
    pass_log: Option<String>,
    state: Option<String>,
    pr_url: Option<String>,
    record_id: Option<String>,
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
            pass_log: line.pass_log?,
            record_id: line.record_id,
        }),
        "settled" => Some(Record::Settled {
            issue: line.issue?,
            outcome: line.state.as_deref().and_then(outcome),
            pr_url: line.pr_url,
            record_id: line.record_id,
        }),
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
