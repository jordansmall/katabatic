//! What the History resource reads of an ended Child, and the filter its query narrows it by.

use katabatic::child::Outcome;
use katabatic::events::{Open, parse_rfc3339};
use katabatic::read_model::HistoryFilter;

use crate::events;
use crate::query::Query;

fn is_complete(child: &events::Child) -> bool {
    child.outcome == Some(Open::Known(Outcome::Complete))
}

/// The word a research Child gave as its verdict: a completed Child settled on `verdict`, whose
/// `why` reads `verdict <word>`.
pub(crate) fn verdict(child: &events::Child) -> Option<&str> {
    if !is_complete(child) || child.settle_reason.as_deref() != Some("verdict") {
        return None;
    }
    let word = child.why.as_deref()?.strip_prefix("verdict ")?.trim();
    (!word.is_empty()).then_some(word)
}

/// Seconds from start to end; none when either is missing or the end is before the start.
pub(crate) fn duration(child: &events::Child) -> Option<u64> {
    let started = parse_rfc3339(child.started.as_deref()?)?;
    let ended = parse_rfc3339(child.ended_at.as_deref()?)?;
    ended.duration_since(started).ok().map(|run| run.as_secs())
}

/// What the query narrows History to: one Project, failures only, or both. Values are compared
/// as received, so a name that needs percent-encoding never matches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Filter<'a> {
    pub project: Option<&'a str>,
    pub failed: bool,
}

impl<'a> Filter<'a> {
    /// An empty `project` is absent, and `failed` is on only for exactly `1`.
    pub fn from_query(query: &Query<'a>) -> Self {
        Filter {
            project: query.get("project").filter(|project| !project.is_empty()),
            failed: query.get("failed") == Some("1"),
        }
    }

    pub fn history_filter(&self) -> HistoryFilter<'a> {
        HistoryFilter {
            project: self.project,
            failures_only: self.failed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ended(at: &str) -> events::Child {
        events::Child {
            project: "alpha".into(),
            number: 1,
            ended: true,
            ended_at: Some(at.into()),
            ..events::Child::default()
        }
    }

    fn verdict_child(why: Option<&str>) -> events::Child {
        events::Child {
            outcome: Some(
                serde_json::from_value(serde_json::Value::String("complete".into())).unwrap(),
            ),
            settle_reason: Some("verdict".into()),
            why: why.map(Into::into),
            ..ended("2026-01-02T03:04:05Z")
        }
    }

    #[test]
    fn a_verdict_needs_a_word_after_the_verdict_prefix() {
        for why in [None, Some("verdict"), Some("verdict   "), Some("recommend")] {
            assert_eq!(verdict(&verdict_child(why)), None, "why {why:?}");
        }
        assert_eq!(
            verdict(&verdict_child(Some("verdict  recommend "))),
            Some("recommend")
        );
    }

    #[test]
    fn a_duration_runs_from_start_to_end_and_is_none_when_either_is_missing_or_reversed() {
        let run = |started: Option<&str>, ended_at: &str| events::Child {
            started: started.map(Into::into),
            ..ended(ended_at)
        };
        let end = "2026-12-23T10:10:00Z";
        assert_eq!(duration(&run(Some("2026-12-23T10:00:00Z"), end)), Some(600));
        assert_eq!(duration(&run(Some(end), end)), Some(0));
        assert_eq!(duration(&run(None, end)), None);
        assert_eq!(duration(&run(Some("2026-12-23T10:20:00Z"), end)), None);
        assert_eq!(duration(&run(Some("not a time"), end)), None);
    }

    #[test]
    fn an_empty_project_in_the_query_filters_nothing() {
        assert_eq!(
            Filter::from_query(&Query::parse("project=&failed=1")),
            Filter {
                project: None,
                failed: true
            }
        );
    }
}
