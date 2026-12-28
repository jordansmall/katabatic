//! The one list of the Dashboard's `data-part` names, so a part is renamed in one place. The
//! stylesheet and the page script stay hand-written and are checked against it by the tests.

#[derive(Clone, Copy)]
pub(crate) struct Part {
    name: &'static str,
    /// Whether the page script's `PARTS` list swaps it on a refresh.
    #[allow(dead_code)]
    refreshed: bool,
}

impl Part {
    #[allow(dead_code)]
    pub(crate) const fn name(self) -> &'static str {
        self.name
    }
}

pub(crate) const STATUS_AGE: Part = Part {
    name: "status-age",
    refreshed: true,
};
pub(crate) const HEADLINE: Part = Part {
    name: "headline",
    refreshed: true,
};
pub(crate) const SLOTS: Part = Part {
    name: "slots",
    refreshed: true,
};
pub(crate) const PROJECTS: Part = Part {
    name: "projects",
    refreshed: true,
};
pub(crate) const LAST_24_HOURS: Part = Part {
    name: "last-24-hours",
    refreshed: true,
};
pub(crate) const RUNNING: Part = Part {
    name: "running",
    refreshed: true,
};
pub(crate) const HISTORY: Part = Part {
    name: "history",
    refreshed: true,
};
pub(crate) const CHILD: Part = Part {
    name: "child",
    refreshed: true,
};
pub(crate) const EVENTS: Part = Part {
    name: "events",
    refreshed: true,
};
pub(crate) const OPEN_CHILD: Part = Part {
    name: "open-child",
    refreshed: false,
};
pub(crate) const LOOK: Part = Part {
    name: "look",
    refreshed: false,
};
pub(crate) const LIVE: Part = Part {
    name: "live",
    refreshed: false,
};
pub(crate) const THEME: Part = Part {
    name: "theme",
    refreshed: false,
};

// Rendering does not use the list yet; naming the parts there removes this allow.
#[allow(dead_code)]
pub(crate) const ALL: [Part; 13] = [
    STATUS_AGE,
    HEADLINE,
    SLOTS,
    PROJECTS,
    LAST_24_HOURS,
    RUNNING,
    HISTORY,
    CHILD,
    EVENTS,
    OPEN_CHILD,
    LOOK,
    LIVE,
    THEME,
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::{LEDGER_SCRIPT, STYLE};

    /// The part names `text` gives, as `data-part="x"` or the script's `part === 'x'`.
    fn named(text: &str) -> Vec<&str> {
        let mut names = Vec::new();
        for opener in ["data-part=\"", "part === '"] {
            for piece in text.split(opener).skip(1) {
                names.push(piece.split(['"', '\'']).next().unwrap());
            }
        }
        names
    }

    fn unlisted(text: &str) -> Vec<&str> {
        named(text)
            .into_iter()
            .filter(|n| !ALL.iter().any(|p| p.name() == *n))
            .collect()
    }

    #[test]
    fn a_text_naming_an_unlisted_part_is_reported() {
        assert_eq!(
            unlisted(r#"section[data-part="bogus"] { } [data-part="running"]"#),
            ["bogus"]
        );
    }

    #[test]
    fn the_stylesheet_and_the_script_name_only_listed_parts() {
        assert_eq!(unlisted(STYLE), Vec::<&str>::new(), "in the stylesheet");
        assert_eq!(unlisted(LEDGER_SCRIPT), Vec::<&str>::new(), "in the script");
    }

    /// The parts in the script's `const PARTS = [...]`; an entry that is not a `data-part`
    /// selector (the Projects cards' element selector) names no part.
    fn refresh_list(script: &str) -> Vec<&str> {
        let array = script
            .split("const PARTS = [")
            .nth(1)
            .and_then(|rest| rest.split("];").next())
            .expect("the script has no `const PARTS = [...]`");
        named(array)
    }

    fn missing_from_refresh(script: &str) -> Vec<&'static str> {
        let listed = refresh_list(script);
        ALL.iter()
            .filter(|p| p.refreshed && !listed.contains(&p.name()))
            .map(|p| p.name())
            .collect()
    }

    #[test]
    fn a_refresh_list_lacking_a_refreshed_part_is_reported() {
        let script = "const PARTS = [\n  '[data-part=\"headline\"]',\n  'article.project',\n];";
        let missing = missing_from_refresh(script);
        assert!(missing.contains(&"running"), "{missing:?}");
        assert!(!missing.contains(&"headline"), "{missing:?}");
    }

    #[test]
    fn the_scripts_refresh_list_is_the_refreshed_parts() {
        assert_eq!(missing_from_refresh(LEDGER_SCRIPT), Vec::<&str>::new());
        let kept: Vec<_> = refresh_list(LEDGER_SCRIPT)
            .into_iter()
            .filter(|n| !ALL.iter().any(|p| p.refreshed && p.name() == *n))
            .collect();
        assert_eq!(kept, Vec::<&str>::new(), "refreshed but not marked so");
    }
}
