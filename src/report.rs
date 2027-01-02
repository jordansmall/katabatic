//! Reading the lines a launcher writes on its report pipe.
//!
//! spindrift's record names stay in this file; the rest of Katabatic sees `Record`.

use std::ops::RangeInclusive;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::subject::Subject;

/// The version markers of the pinned spindrift's breaking series (0.39.x). A
/// marker bump is a breaking change, so a minor release before 1.0
/// (spindrift VERSIONING.md, ADR 0074 section 6): every build in the series
/// stamps markers from this range, and today that is only v=1 (report.go). A
/// marker outside it must not be interpreted (ADR 0074 section 4).
const SERIES: RangeInclusive<u64> = 1..=1;

/// The most a report line may hold, newline included: spindrift's `report.MaxLine`.
pub const MAX_LINE: usize = 4096;

/// The phase of the record that claims a recover Child's issue (spindrift's `PhaseRecover`).
pub const RECOVER_PHASE: &str = "recover";

#[derive(Debug, Clone, PartialEq)]
pub enum Record {
    /// A Box began on an issue or a Security source (the first one is the claim).
    BoxStarted {
        subject: Subject,
        phase: String,
        /// Absent for a recovery Box, which has no pass of its own.
        pass_log: Option<String>,
        record_id: Option<String>,
    },
    /// The launcher's verdict on an issue or a Security source. `outcome` is `None` for a state
    /// this reader does not know.
    Settled {
        subject: Subject,
        outcome: Option<Outcome>,
        note: Option<NoteClass>,
        /// The note's text, absent when empty.
        why: Option<String>,
        pr_url: Option<String>,
        record_id: Option<String>,
        /// Only a recover run's settled record carries one; `None` for a value this reader does not know.
        recover: Option<RecoverOutcome>,
        /// Why spindrift settled the issue, as reported; absent from a launcher that predates the field.
        reason: Option<String>,
    },
    /// The Child began waiting out a limit. Names no issue: a wait is never a claim.
    LimitWait {
        /// As reported, for display only; absent for a transient backoff.
        reset_at: Option<String>,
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
        /// What the Child's claim is checked against: a report for any other issue is dropped.
        issue: String,
        pr_url: String,
        run_url: Option<String>,
    },
    ImageBuildStarted,
    ImageBuildFinished,
    /// A line that could not be decoded; supervision goes on without it.
    Undecodable {
        /// Lossy UTF-8 with control characters escaped, without the newline, cut
        /// from at most `MAX_LINE` bytes of the original.
        line: String,
    },
}

impl Event {
    pub fn undecodable(raw: &[u8]) -> Event {
        let raw = &raw[..raw.len().min(MAX_LINE)];
        let raw = raw.strip_suffix(b"\n").unwrap_or(raw);
        let line = escape_controls(&String::from_utf8_lossy(raw), false);
        Event::Undecodable { line }
    }
}

/// Text a launcher wrote, made safe for one line of our output: cut to at most `MAX_LINE` bytes
/// on a character boundary, then escaped.
pub(crate) fn launcher_text(text: &str) -> String {
    let mut end = text.len().min(MAX_LINE);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    escape_controls(&text[..end], true)
}

/// The text is the launcher's own: escaping keeps a terminal escape sequence from surviving.
/// A backslash is escaped only where the result is printed as a quoted field, so a literal `\n`
/// stays distinguishable from an escaped newline.
fn escape_controls(text: &str, escape_backslash: bool) -> String {
    text.chars()
        .flat_map(|c| {
            if c.is_control() || is_spoofing_format(c) || (escape_backslash && c == '\\') {
                c.escape_default().collect::<Vec<_>>()
            } else {
                vec![c]
            }
        })
        .collect()
}

/// Bidi controls and line separators are not `Cc`, yet can still reorder or break a terminal line.
fn is_spoofing_format(c: char) -> bool {
    matches!(
        c,
        '\u{061c}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}'
            | '\u{2028}'
            | '\u{2029}'
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Complete,
    Failed,
    Ambiguous,
    Recoverable,
}

/// How a recover run's settled record reads: spindrift's `landed`, `released` and `parked`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoverOutcome {
    Landed,
    Released,
    Parked,
}

/// What a settled record's note says about why the issue was given up on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoteClass {
    BudgetExhausted,
    LimitGiveUp,
}

/// The fields of a record this reader acts on; any other field is ignored.
#[derive(Deserialize)]
struct Fields {
    issue: Option<String>,
    chore: Option<String>,
    key_kind: Option<String>,
    phase: Option<String>,
    pass_log: Option<String>,
    state: Option<String>,
    note: Option<String>,
    pr_url: Option<String>,
    run_url: Option<String>,
    record_id: Option<String>,
    model: Option<String>,
    model_role: Option<String>,
    outcome: Option<String>,
    reset_at: Option<String>,
    reason: Option<String>,
}

/// A line this reader cannot make sense of, as opposed to one it merely does not act on.
#[derive(Debug, PartialEq)]
pub struct Undecodable;

/// `Ok(None)` for a record this reader does not act on. Readers tolerate
/// additions: an unknown record type is ignored, as is an unknown field
/// (ADR 0074 section 4).
pub fn decode(line: &str) -> Result<Option<Record>, Undecodable> {
    let value: serde_json::Value = serde_json::from_str(line).map_err(|_| Undecodable)?;
    let marker = value.get("v").and_then(|v| v.as_u64());
    if !marker.is_some_and(|v| SERIES.contains(&v)) {
        return Err(Undecodable);
    }
    let Some(event) = value
        .get("event")
        .and_then(|e| e.as_str())
        .map(str::to_owned)
    else {
        return Err(Undecodable);
    };
    if !matches!(
        event.as_str(),
        "box" | "settled" | "model" | "ci_wait" | "image_build" | "limit_wait"
    ) {
        return Ok(None);
    }
    let fields: Fields = serde_json::from_value(value).map_err(|_| Undecodable)?;
    interpret(&event, fields)
}

fn interpret(event: &str, f: Fields) -> Result<Option<Record>, Undecodable> {
    // A chore's `key_kind` names its owning kind, absent for the butler Ledger: only a Security
    // source is acted on, and a same-named chore of another kind is not the same source.
    let subject = |issue: Option<String>| match (issue, f.chore.clone(), f.key_kind.as_deref()) {
        (Some(issue), ..) => Ok(Some(Subject::Issue(issue))),
        (None, Some(chore), Some("security")) => Ok(Some(Subject::Source(chore))),
        (None, Some(_), _) => Ok(None),
        (None, None, _) => Err(Undecodable),
    };
    let need = |field: Option<String>| field.ok_or(Undecodable);
    Ok(Some(match event {
        "box" => Record::BoxStarted {
            subject: match subject(f.issue)? {
                Some(subject) => subject,
                None => return Ok(None),
            },
            phase: need(f.phase)?,
            pass_log: f.pass_log,
            record_id: f.record_id,
        },
        "settled" => Record::Settled {
            subject: match subject(f.issue)? {
                Some(subject) => subject,
                None => return Ok(None),
            },
            outcome: f.state.as_deref().and_then(outcome),
            note: f.note.as_deref().and_then(note_class),
            why: f.note.filter(|n| !n.is_empty()),
            pr_url: f.pr_url,
            record_id: f.record_id,
            recover: f.outcome.as_deref().and_then(recover_outcome),
            reason: f.reason,
        },
        "model" => Record::Event(Event::Model {
            model: need(f.model)?,
            role: need(f.model_role)?,
        }),
        "ci_wait" => Record::Event(Event::CiWait {
            issue: need(f.issue)?,
            pr_url: need(f.pr_url)?,
            run_url: f.run_url,
        }),
        "limit_wait" => Record::LimitWait {
            reset_at: f.reset_at,
        },
        "image_build" => match need(f.state)?.as_str() {
            "started" => Record::Event(Event::ImageBuildStarted),
            "finished" => Record::Event(Event::ImageBuildFinished),
            _ => return Ok(None),
        },
        _ => return Ok(None),
    }))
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

fn recover_outcome(outcome: &str) -> Option<RecoverOutcome> {
    match outcome {
        "landed" => Some(RecoverOutcome::Landed),
        "released" => Some(RecoverOutcome::Released),
        "parked" => Some(RecoverOutcome::Parked),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launcher_text_escapes_a_newline_and_a_terminal_escape() {
        assert_eq!(launcher_text("a\nb\u{1b}[31m"), r"a\nb\u{1b}[31m");
    }

    #[test]
    fn launcher_text_escapes_bidi_and_line_separator_characters() {
        assert_eq!(
            launcher_text("a\u{202e}b\u{2066}c\u{200f}d\u{2028}e\u{061c}"),
            r"a\u{202e}b\u{2066}c\u{200f}d\u{2028}e\u{61c}"
        );
    }

    #[test]
    fn launcher_text_keeps_a_literal_backslash_distinct_from_an_escaped_newline() {
        assert_ne!(launcher_text("a\\nb"), launcher_text("a\nb"));
        assert_eq!(launcher_text("a\\nb"), r"a\\nb");
    }

    #[test]
    fn launcher_text_is_clipped_on_a_character_boundary() {
        let clipped = launcher_text(&"é".repeat(MAX_LINE));
        assert_eq!(clipped.len(), MAX_LINE);
        assert!(clipped.chars().all(|c| c == 'é'));
        assert_eq!(launcher_text(&"x".repeat(MAX_LINE + 1)).len(), MAX_LINE);
    }

    fn settled_reason(line: &str) -> Option<String> {
        match decode(line) {
            Ok(Some(Record::Settled { reason, .. })) => reason,
            other => panic!("expected a settled record, got {other:?}"),
        }
    }

    #[test]
    fn a_settled_record_carries_its_reason() {
        let line = r#"{"v":1,"event":"settled","issue":"7","state":"complete","reason":"merged"}"#;
        assert_eq!(settled_reason(line).as_deref(), Some("merged"));
    }

    #[test]
    fn a_settled_record_from_an_older_launcher_has_no_reason() {
        let line = r#"{"v":1,"event":"settled","issue":"7","state":"complete"}"#;
        assert_eq!(settled_reason(line), None);
    }
}
