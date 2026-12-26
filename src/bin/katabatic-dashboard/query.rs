//! The query string of a request target, as received: never percent-decoded (see `logs`).

use std::time::Duration;

use katabatic::events::{parse_rfc3339, rfc3339};

/// The `&`-separated segments of a raw query, kept in order so a link can rebuild it.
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

    /// Every segment as received, in order.
    pub fn segments(&self) -> &[&'a str] {
        &self.segments
    }

    /// This query minus every segment named `name`.
    pub fn without(&self, name: &str) -> Query<'a> {
        Query {
            segments: self
                .segments
                .iter()
                .copied()
                .filter(|segment| segment.split('=').next() != Some(name))
                .collect(),
            default_look: self.default_look,
        }
    }

    /// The query for a link to this page with `name` set to `value`, or dropped for `None`:
    /// every other segment as received, in order (malformed ones too), then `name=value`.
    /// `?` leads unless nothing remains. The result is raw, not yet HTML-escaped.
    pub fn with(&self, name: &str, value: Option<&str>) -> String {
        let kept = self.without(name);
        let added = value.map(|value| format!("{name}={value}"));
        let joined: Vec<String> = kept
            .segments()
            .iter()
            .copied()
            .map(str::to_owned)
            .chain(added)
            .collect();
        if joined.is_empty() {
            String::new()
        } else {
            format!("?{}", joined.join("&"))
        }
    }

    /// The query keeping only the `look`, `theme`, `tz` and `live` settings; raw, not yet HTML-escaped.
    pub fn settings(&self) -> String {
        self.only(&["look", "theme", "tz", "live"])
    }

    /// The query for a link that carries only the segments named in `names`, as received and in
    /// order; `?` leads unless nothing remains. The result is raw, not yet HTML-escaped.
    pub fn only(&self, names: &[&str]) -> String {
        let kept: Vec<&str> = self
            .segments
            .iter()
            .copied()
            .filter(|segment| {
                segment
                    .split_once('=')
                    .is_some_and(|(key, _)| names.contains(&key))
            })
            .collect();
        if kept.is_empty() {
            String::new()
        } else {
            format!("?{}", kept.join("&"))
        }
    }

    /// The query for a link that keeps only the settings (see `settings`), then
    /// `name=value`. Raw, not yet HTML-escaped; `value` must need no encoding.
    pub fn settings_with(&self, name: &str, value: &str) -> String {
        debug_assert!(
            crate::events::is_plain(value),
            "settings_with value needs encoding: {value:?}"
        );
        let settings = self.settings();
        let joiner = if settings.is_empty() { '?' } else { '&' };
        format!("{settings}{joiner}{name}={value}")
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

    /// The Request and the Child it asked to abort, as the Dashboard's redirect after an abort
    /// names them; none unless both have the shape of an identity.
    pub fn asked_abort(&self) -> Option<(&'a str, &'a str)> {
        let request = self.get("request").filter(|id| is_identity(id))?;
        let child = self.get("abort").filter(|id| is_identity(id))?;
        Some((request, child))
    }

    /// The Request and the Project it asked about, as the Dashboard's redirect after a check or a
    /// try again names them: the action's name, `check-now` or `try-again`, and the Project. The
    /// Events page's `project=` key filters a list, so this has keys of its own.
    pub fn asked_project(&self) -> Option<(&'a str, &'static str, &'a str)> {
        let request = self.get("request").filter(|id| is_identity(id))?;
        ["check-now", "try-again"].into_iter().find_map(|action| {
            let project = self.get(action).filter(|project| !project.is_empty())?;
            Some((request, action, project))
        })
    }
}

/// How many rows a list page shows when the query does not say.
pub const PAGE_SIZE: usize = 100;
/// The most rows a list page shows, whatever the query asks.
pub const MAX_PAGE_SIZE: usize = 1000;
/// The most Children History reads in one render, whatever `through` names: `size` caps a page,
/// not the depth a reader has scrolled to.
pub const MAX_HISTORY_DEPTH: usize = 1000;

fn is_identity(id: &str) -> bool {
    let shape = b"hhhhhhhh-hhhh-7hhh-Hhhh-hhhhhhhhhhhh";
    id.len() == shape.len()
        && id.bytes().zip(shape).all(|(byte, want)| match want {
            b'h' => matches!(byte, b'0'..=b'9' | b'a'..=b'f'),
            b'H' => matches!(byte, b'8' | b'9' | b'a' | b'b'),
            _ => byte == *want,
        })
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

    /// The setting's word in the header switch's accessible name and tooltip.
    pub fn name(self) -> &'static str {
        match self {
            Theme::Auto => "Auto",
            Theme::Light => "Light",
            Theme::Dark => "Dark",
        }
    }
}

/// The one side of the theme a look is drawn in, when it has no other.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Light,
    Dark,
}

impl Side {
    /// The fixed pill's accessible name and tooltip, in place of the Theme switch.
    pub fn note(self) -> &'static str {
        match self {
            Side::Light => "Light only",
            Side::Dark => "Dark only",
        }
    }

    /// The theme setting whose icon the fixed pill shows.
    pub fn theme(self) -> Theme {
        match self {
            Side::Light => Theme::Light,
            Side::Dark => Theme::Dark,
        }
    }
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

    /// The label a menu shows for this look.
    pub fn name(self) -> &'static str {
        match self {
            Look::Ledger => "Ledger",
            Look::Solarized => "Solarized",
            Look::CatppuccinFrappe => "Catppuccin Frappé",
            Look::CatppuccinMacchiato => "Catppuccin Macchiato",
            Look::CatppuccinMocha => "Catppuccin Mocha",
            Look::Gruvbox => "Gruvbox",
            Look::TokyoNight => "Tokyo Night",
            Look::TokyoNightStorm => "Tokyo Night Storm",
            Look::TokyoNightMoon => "Tokyo Night Moon",
            Look::Dracula => "Dracula",
            Look::Nord => "Nord",
            Look::NordSnowStorm => "Nord Snow Storm",
        }
    }
}

/// A fixed offset from UTC given by `tz=<minutes east of UTC>`; no `tz` means UTC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Offset {
    seconds: i64,
}

impl Offset {
    /// `None` (UTC) unless the first `tz` is `-?[0-9]+` within UTC-12 to UTC+14.
    pub fn from_query(query: &Query) -> Option<Self> {
        let raw = query.get("tz")?;
        let digits = raw.strip_prefix('-').unwrap_or(raw);
        // `i64::from_str` also takes a leading `+`, so the form is checked first.
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let minutes: i64 = raw.parse().ok()?;
        (-720..=840).contains(&minutes).then_some(Offset {
            seconds: minutes * 60,
        })
    }

    #[cfg(test)]
    pub fn minutes(minutes: i64) -> Self {
        Offset {
            seconds: minutes * 60,
        }
    }

    /// Seconds east of UTC.
    pub fn seconds(self) -> i64 {
        self.seconds
    }
}

/// `at` as the same `YYYY-MM-DDTHH:MM:SSZ` shape on the clock at the offset; unchanged when it
/// is not a timestamp or the shift would leave the years 1970 to 9999.
pub fn local(at: &str, offset: Option<Offset>) -> String {
    let shifted = parse_rfc3339(at).and_then(|time| {
        let seconds = offset?.seconds();
        let by = Duration::from_secs(seconds.unsigned_abs());
        rfc3339(if seconds < 0 {
            time.checked_sub(by)?
        } else {
            time.checked_add(by)?
        })
    });
    // Callers slice fixed byte ranges, so a five-digit year must not get through.
    shifted
        .filter(|text| text.len() == at.len())
        .unwrap_or_else(|| at.to_string())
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
    fn settings_keeps_the_look_theme_tz_and_live_segments_only() {
        let query = Query::parse("project=x&live=off&tz=0&look=nord&open=y&theme=dark");
        assert_eq!(query.settings(), "?live=off&tz=0&look=nord&theme=dark");
        assert_eq!(Query::parse("open=y").settings(), "");
    }

    #[test]
    fn settings_with_keeps_only_the_settings_and_appends_one_segment() {
        let query = Query::parse("project=x&tz=0&open=y&look=nord&theme=dark&failed=1");
        assert_eq!(
            query.settings_with("project", "demo"),
            "?tz=0&look=nord&theme=dark&project=demo"
        );
        assert_eq!(
            Query::parse("open=y&project=x").settings_with("project", "demo"),
            "?project=demo"
        );
    }

    #[test]
    fn only_keeps_the_named_segments_in_the_queries_own_order() {
        let query = Query::parse("project=x&tz=0&%zz&look=nord&failed=1&theme=dark&open=y&tz=5");
        assert_eq!(
            query.only(&["look", "theme", "tz"]),
            "?tz=0&look=nord&theme=dark&tz=5"
        );
        assert_eq!(query.only(&["nope"]), "");
        assert_eq!(Query::parse("").only(&["tz"]), "");
    }

    fn tz(raw: &str) -> Option<i64> {
        Offset::from_query(&Query::parse(raw)).map(Offset::seconds)
    }

    #[test]
    fn tz_is_whole_minutes_east_within_the_real_zones() {
        for (raw, seconds) in [
            ("tz=0", 0),
            ("tz=-0", 0),
            ("tz=060", 3600),
            ("tz=60", 3600),
            ("tz=-300", -18000),
            ("tz=840", 50400),
            ("tz=-720", -43200),
        ] {
            assert_eq!(tz(raw), Some(seconds), "{raw}");
        }
        for raw in [
            "",
            "tz",
            "tz=",
            "tz=+",
            "tz=+60",
            "tz=-",
            "tz=--1",
            "tz=1.5",
            "tz=abc",
            "tz=99999",
            "tz=841",
            "tz=-721",
            "tz= 60",
            "tz=60 ",
            "tz=6e1",
            "tz=99999999999999999999999",
        ] {
            assert_eq!(tz(raw), None, "{raw}");
        }
    }

    #[test]
    fn local_keeps_the_utc_text_when_the_shift_leaves_the_four_digit_years() {
        let east = Some(Offset::minutes(60));
        assert_eq!(local("9999-12-31T23:30:00Z", east), "9999-12-31T23:30:00Z");
        assert_eq!(local("2026-12-23T23:30:00Z", east), "2026-12-24T00:30:00Z");
    }

    #[test]
    fn without_drops_every_segment_named_and_keeps_the_rest_in_order() {
        let query = Query::parse("a=1&tab=x&tabx=1&b&tab&=x&tab=y&%zz");
        assert_eq!(
            query.without("tab").segments(),
            ["a=1", "tabx=1", "b", "=x", "%zz"]
        );
        assert_eq!(query.without("nope").segments(), query.segments());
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
