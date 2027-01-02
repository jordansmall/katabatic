//! The Dashboard's own reading of Events, from the database's `events_v1` and `children_v2`
//! views. It names only the fields it shows and ignores the rest, so a writer that adds a field
//! or an event kind does not break it.

use katabatic::read_model::FeedFilter;
use serde_json::Value;

use crate::query::Query;
pub(crate) use katabatic::read_model::{Child, Reading};

/// Reads the feed's filter from the query.
pub(crate) trait FromQuery<'a> {
    /// An empty `project` or `kind` is absent, and `routine` is on only for exactly `1`.
    fn from_query(query: &Query<'a>) -> Self;
}

impl<'a> FromQuery<'a> for FeedFilter<'a> {
    fn from_query(query: &Query<'a>) -> Self {
        let named = |name| query.get(name).filter(|value| !value.is_empty());
        FeedFilter {
            project: named("project"),
            kind: named("kind"),
            routine: query.get("routine") == Some("1"),
        }
    }
}

/// One interpreted event: an object that carries the marker this Dashboard was built for.
pub type Fields = serde_json::Map<String, Value>;

/// The fields of a line this Dashboard shows as an event, `None` for one it does not interpret.
pub(crate) fn shown_fields(reading: &Reading) -> Option<&Fields> {
    match reading {
        Reading::Known { fields, .. } | Reading::Unknown { fields, .. } => Some(fields),
        Reading::NotBuiltFor { .. } | Reading::NotJson { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_that_is_not_understood_is_ignored() {
        for query in [
            "routine=yes",
            "routine=",
            "project=",
            "kind=",
            "routine=0&project=&kind=",
            "project=&kind=&routine=yes",
        ] {
            assert_eq!(
                FeedFilter::from_query(&Query::parse(query)),
                FeedFilter::default(),
                "{query}"
            );
        }
        let asked = FeedFilter::from_query(&Query::parse("project=a&kind=k&routine=1"));
        assert_eq!(
            (asked.project, asked.kind, asked.routine),
            (Some("a"), Some("k"), true)
        );
    }
}
