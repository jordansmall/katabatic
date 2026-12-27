//! The Dashboard's view of the library's read model: the Dashboard's wording for why there is
//! none.

pub(crate) use katabatic::read_model::{ReadModel, Unavailable, open};

use crate::pages::escape;

/// The page body that says why there is no read model, in place of what it would have shown.
pub(crate) trait Explanation {
    fn explanation(&self) -> String;
}

impl Explanation for Unavailable {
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
