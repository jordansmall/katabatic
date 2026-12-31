//! The Dashboard's view of the library's read model: the Dashboard's wording for why there is
//! none.

pub(crate) use katabatic::read_model::{
    FeedEntry, FeedFilter, Holder, Outcome, ReadModel, Reading, Reason, RequestAnswer, Unavailable,
    open, unix_seconds,
};

use crate::markup::escape;

/// The page body that says why there is no read model, in place of what it would have shown.
pub(crate) trait Explanation {
    fn explanation(&self) -> String;

    /// The same words as plain text, for an answer that is not a page.
    fn plain(&self) -> String;
}

impl Explanation for Unavailable {
    fn plain(&self) -> String {
        match self {
            Self::Missing => "No Events database in this State root; Katabatic may not have run yet.".into(),
            Self::Unopenable(why) => format!("The Events database cannot be opened: {why}"),
            Self::Unreadable(why) => format!("The Events database cannot be read: {why}"),
            Self::NoViews => "The Events database lacks the events_v1 and children_v1 views this Dashboard reads.".into(),
        }
    }

    fn explanation(&self) -> String {
        match self {
            Self::Missing => {
                "<p>No Events database in this State root; Katabatic may not have run yet.</p>"
                    .into()
            }
            Self::Unopenable(why) => format!(
                "<p>The Events database cannot be opened: {}</p>",
                escape(why)
            ),
            Self::Unreadable(why) => format!(
                "<p>The Events database cannot be read: {}</p>",
                escape(why)
            ),
            Self::NoViews => {
                "<p>The Events database lacks the <code>events_v1</code> and <code>children_v1</code> views this Dashboard reads.</p>"
                    .into()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Explanation, Unavailable};

    #[test]
    fn each_unavailable_condition_is_explained_in_its_established_words() {
        let hostile = || "<b>bad</b>".to_string();
        let cases = [
            (
                Unavailable::Missing,
                "<p>No Events database in this State root; Katabatic may not have run yet.</p>",
            ),
            (
                Unavailable::Unopenable(hostile()),
                "<p>The Events database cannot be opened: &lt;b&gt;bad&lt;/b&gt;</p>",
            ),
            (
                Unavailable::Unreadable(hostile()),
                "<p>The Events database cannot be read: &lt;b&gt;bad&lt;/b&gt;</p>",
            ),
            (
                Unavailable::NoViews,
                "<p>The Events database lacks the <code>events_v1</code> and <code>children_v1</code> views this Dashboard reads.</p>",
            ),
        ];

        for (reason, words) in cases {
            assert_eq!(reason.explanation(), words, "{reason:?}");
        }
    }

    #[test]
    fn the_plain_explanation_has_the_words_without_markup() {
        let cases = [
            (
                Unavailable::Missing,
                "No Events database in this State root; Katabatic may not have run yet.",
            ),
            (
                Unavailable::Unopenable("<b>bad</b>".into()),
                "The Events database cannot be opened: <b>bad</b>",
            ),
            (
                Unavailable::Unreadable("<i>disk</i>".into()),
                "The Events database cannot be read: <i>disk</i>",
            ),
            (
                Unavailable::NoViews,
                "The Events database lacks the events_v1 and children_v1 views this Dashboard reads.",
            ),
        ];

        for (reason, words) in cases {
            assert_eq!(reason.plain(), words, "{reason:?}");
        }
    }
}
