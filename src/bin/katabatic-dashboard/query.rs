//! The query string of a request target, as received: never percent-decoded (see `logs`).

/// The `&`-separated segments of a raw query, kept in order so a link can rebuild it.
pub struct Query<'a> {
    segments: Vec<&'a str>,
}

impl<'a> Query<'a> {
    /// `raw` is the text after the first `?` and before any `#`.
    pub fn parse(raw: &'a str) -> Self {
        Query {
            segments: raw.split('&').filter(|s| !s.is_empty()).collect(),
        }
    }

    /// Every segment as received, in order.
    #[allow(dead_code)]
    pub fn segments(&self) -> &[&'a str] {
        &self.segments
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
}

/// A colour scheme pinned in the query; anything but exactly `light` or `dark` follows the system.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Theme {
    Auto,
    Light,
    Dark,
}

impl Theme {
    pub fn from_query(query: &Query) -> Self {
        match query.get("theme") {
            Some("light") => Theme::Light,
            Some("dark") => Theme::Dark,
            _ => Theme::Auto,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn theme(raw: &str) -> Theme {
        Theme::from_query(&Query::parse(raw))
    }

    #[test]
    fn only_exact_light_and_dark_pin() {
        assert_eq!(theme("theme=light"), Theme::Light);
        assert_eq!(theme("theme=dark"), Theme::Dark);
        for raw in [
            "",
            "theme",
            "theme=",
            "theme=Dark",
            "theme=blue",
            "Theme=dark",
        ] {
            assert_eq!(theme(raw), Theme::Auto, "{raw}");
        }
    }

    #[test]
    fn malformed_segments_are_ignored_and_values_stay_raw() {
        let query = Query::parse("x=1&&=x&theme&%zz&theme=dark&a=b=c&n=%41");
        assert_eq!(query.get("theme"), Some("dark"));
        assert_eq!(query.get("a"), Some("b=c"));
        assert_eq!(query.get("n"), Some("%41"));
        assert_eq!(query.get(""), None);
        assert_eq!(
            query.segments(),
            ["x=1", "=x", "theme", "%zz", "theme=dark", "a=b=c", "n=%41"]
        );
    }

    #[test]
    fn the_first_usable_occurrence_is_the_first_with_a_value() {
        assert_eq!(theme("theme&theme=dark"), Theme::Dark);
        assert_eq!(theme("theme=blue&theme=dark"), Theme::Auto);
    }
}
