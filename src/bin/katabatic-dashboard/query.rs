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
    pub fn segments(&self) -> &[&'a str] {
        &self.segments
    }

    /// The query for a link to this page with `name` set to `value`, or dropped for `None`:
    /// every other segment as received, in order (malformed ones too), then `name=value`.
    /// `?` leads unless nothing remains. The result is raw, not yet HTML-escaped.
    pub fn with(&self, name: &str, value: Option<&str>) -> String {
        let kept = self
            .segments()
            .iter()
            .copied()
            .filter(|segment| segment.split('=').next() != Some(name));
        let added = value.map(|value| format!("{name}={value}"));
        let joined: Vec<String> = kept.map(str::to_owned).chain(added).collect();
        if joined.is_empty() {
            String::new()
        } else {
            format!("?{}", joined.join("&"))
        }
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

    /// The step the header switch offers: Auto, Light, Dark, and round again.
    pub fn next(self) -> Self {
        match self {
            Theme::Auto => Theme::Light,
            Theme::Light => Theme::Dark,
            Theme::Dark => Theme::Auto,
        }
    }

    /// The `theme` value that selects this setting; Auto is the absence of one.
    pub fn value(self) -> Option<&'static str> {
        match self {
            Theme::Auto => None,
            Theme::Light => Some("light"),
            Theme::Dark => Some("dark"),
        }
    }

    /// The label the header switch shows for this setting.
    pub fn name(self) -> &'static str {
        match self {
            Theme::Auto => "Auto",
            Theme::Light => "Light",
            Theme::Dark => "Dark",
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

    #[test]
    fn with_keeps_the_other_segments_as_received_and_rewrites_the_named_one() {
        let query = Query::parse("a=1&theme=dark&%zz&theme&=x&b");
        assert_eq!(query.with("theme", None), "?a=1&%zz&=x&b");
        assert_eq!(
            query.with("theme", Some("light")),
            "?a=1&%zz&=x&b&theme=light"
        );
        assert_eq!(Query::parse("theme=dark").with("theme", None), "");
        assert_eq!(Query::parse("").with("theme", Some("dark")), "?theme=dark");
    }

    #[test]
    fn the_theme_steps_cycle_through_the_three_settings() {
        let steps: Vec<_> = [Theme::Auto, Theme::Light, Theme::Dark]
            .map(|theme| (theme.name(), theme.next().value()))
            .into();
        assert_eq!(
            steps,
            [
                ("Auto", Some("light")),
                ("Light", Some("dark")),
                ("Dark", None)
            ]
        );
    }
}
