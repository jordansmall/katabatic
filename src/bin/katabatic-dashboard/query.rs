//! The query string of a request target, as received: never percent-decoded (see `logs`).

/// The `&`-separated segments of a raw query, in order.
pub struct Query<'a> {
    segments: Vec<&'a str>,
    /// The look a page has when the query names none; it is not part of the query's text.
    default_look: Look,
}

impl<'a> Query<'a> {
    /// `raw` is the text after the first `?` and before any `#`.
    pub fn parse(raw: &'a str) -> Self {
        Query {
            segments: raw.split('&').filter(|s| !s.is_empty()).collect(),
            default_look: Look::Ledger,
        }
    }

    /// This query, its pages taking `default` when its `look` parameter names no known look.
    pub fn with_default_look(self, default: Look) -> Self {
        Query {
            default_look: default,
            ..self
        }
    }

    /// The look a page has when the query names none.
    pub fn default_look(&self) -> Look {
        self.default_look
    }

    /// The raw values of `name`, in order; segments without `=` or with an empty name never match.
    pub fn values<'s>(&'s self, name: &'s str) -> impl Iterator<Item = &'a str> + 's {
        self.segments.iter().filter_map(move |segment| {
            let (key, value) = segment.split_once('=')?;
            (!key.is_empty() && key == name).then_some(value)
        })
    }

    /// The first value of `name`.
    pub fn get(&self, name: &str) -> Option<&'a str> {
        self.values(name).next()
    }

    /// How many rows a list page shows: the `size` asked, held to `MAX_PAGE_SIZE`; a malformed,
    /// zero or absent one is `PAGE_SIZE`.
    pub fn page_size(&self) -> usize {
        match self.get("size") {
            Some(size) if !size.is_empty() && size.bytes().all(|b| b.is_ascii_digit()) => {
                // Digits that overflow are still a number above the cap.
                match size.parse::<usize>().unwrap_or(usize::MAX) {
                    0 => PAGE_SIZE,
                    asked => asked.min(MAX_PAGE_SIZE),
                }
            }
            _ => PAGE_SIZE,
        }
    }

    /// The `before` cursor if it has the shape of an identity, an event's or a Child's (a canonical
    /// lower-case UUIDv7). That a row of that name exists is for the read model to say.
    pub fn before(&self) -> Option<&'a str> {
        self.get("before").filter(|id| is_identity(id))
    }

    /// The `through` Child, the oldest one History is loaded through, if it has the shape of an
    /// identity. That a Child of that name exists is for the read model to say.
    pub fn through(&self) -> Option<&'a str> {
        self.get("through").filter(|id| is_identity(id))
    }
}

/// How many rows a list page shows when the query does not say.
pub const PAGE_SIZE: usize = 100;
/// The most rows a list page shows, whatever the query asks.
pub const MAX_PAGE_SIZE: usize = 1000;
pub use katabatic::read_model::{MAX_FEED_DEPTH, MAX_HISTORY_DEPTH};

fn is_identity(id: &str) -> bool {
    let shape = b"hhhhhhhh-hhhh-7hhh-Hhhh-hhhhhhhhhhhh";
    id.len() == shape.len()
        && id.bytes().zip(shape).all(|(byte, want)| match want {
            b'h' => matches!(byte, b'0'..=b'9' | b'a'..=b'f'),
            b'H' => matches!(byte, b'8' | b'9' | b'a' | b'b'),
            _ => byte == *want,
        })
}

/// The one side of the theme a look is drawn in, when it has no other.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Light,
    Dark,
}

/// A palette named in the query; anything but a known `look` value is as if absent, which is the
/// query's default look (the Ledger's own neutral one unless the description names another).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    Ledger,
    Solarized,
    CatppuccinFrappe,
    CatppuccinMacchiato,
    CatppuccinMocha,
    Gruvbox,
    TokyoNight,
    TokyoNightStorm,
    TokyoNightMoon,
    Dracula,
    Nord,
    NordSnowStorm,
}

impl Look {
    /// Every look, in the order a menu lists them.
    pub const ALL: [Look; 12] = [
        Look::Ledger,
        Look::Solarized,
        Look::CatppuccinFrappe,
        Look::CatppuccinMacchiato,
        Look::CatppuccinMocha,
        Look::Gruvbox,
        Look::TokyoNight,
        Look::TokyoNightStorm,
        Look::TokyoNightMoon,
        Look::Dracula,
        Look::Nord,
        Look::NordSnowStorm,
    ];

    /// The look a `look` value selects, in the query or in the description.
    pub fn from_value(value: &str) -> Option<Self> {
        Look::ALL
            .into_iter()
            .find(|look| look.query_value() == value)
    }

    pub fn from_query(query: &Query) -> Self {
        query
            .get("look")
            .and_then(Look::from_value)
            .unwrap_or(query.default_look)
    }

    /// The `data-look` value this look is written as; the Ledger's own is the absence of one.
    pub fn value(self) -> Option<&'static str> {
        match self {
            Look::Ledger => None,
            Look::Solarized => Some("solarized"),
            Look::CatppuccinFrappe => Some("catppuccin-frappe"),
            Look::CatppuccinMacchiato => Some("catppuccin-macchiato"),
            Look::CatppuccinMocha => Some("catppuccin-mocha"),
            Look::Gruvbox => Some("gruvbox"),
            Look::TokyoNight => Some("tokyo-night"),
            Look::TokyoNightStorm => Some("tokyo-night-storm"),
            Look::TokyoNightMoon => Some("tokyo-night-moon"),
            Look::Dracula => Some("dracula"),
            Look::Nord => Some("nord"),
            Look::NordSnowStorm => Some("nord-snow-storm"),
        }
    }

    /// The `look` query value that selects this look. Unlike `value`, the Ledger has one, for
    /// choosing it when another look is the default.
    pub fn query_value(self) -> &'static str {
        self.value().unwrap_or("ledger")
    }

    /// The side a look with only one is drawn in whatever the theme says; `None` for a look with both.
    pub fn one_side(self) -> Option<Side> {
        match self {
            Look::Nord => Some(Side::Dark),
            Look::NordSnowStorm => Some(Side::Light),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_configurations_look_option_accepts_exactly_the_looks_the_dashboard_knows() {
        let listed: Vec<String> =
            serde_json::from_str(include_str!("../../../nix/configuration/looks.json"))
                .expect("looks.json is a JSON array of strings");
        let known: Vec<&str> = Look::ALL.map(Look::query_value).to_vec();
        assert_eq!(listed, known);
    }

    #[test]
    fn a_look_the_query_does_not_know_is_the_default_and_ledger_is_chosen_by_name() {
        let look = |raw: &str| Look::from_query(&Query::parse(raw).with_default_look(Look::Nord));
        assert_eq!(look(""), Look::Nord);
        assert_eq!(look("look=sepia"), Look::Nord);
        assert_eq!(look("look=ledger"), Look::Ledger);
        assert_eq!(look("look=dracula&look=ledger"), Look::Dracula);
        assert_eq!(Look::from_query(&Query::parse("look=sepia")), Look::Ledger);
    }

    #[test]
    fn malformed_segments_are_ignored_and_values_stay_raw() {
        let query = Query::parse("x=1&&=x&theme&%zz&theme=dark&a=b=c&n=%41");
        assert_eq!(query.get("theme"), Some("dark"));
        assert_eq!(query.get("a"), Some("b=c"));
        assert_eq!(query.get("n"), Some("%41"));
        assert_eq!(query.get(""), None);
    }

    #[test]
    fn the_first_usable_occurrence_is_the_first_with_a_value() {
        assert_eq!(Query::parse("a&a=x&a=y").get("a"), Some("x"));
        assert_eq!(Query::parse("a=&a=y").get("a"), Some(""));
    }
}
