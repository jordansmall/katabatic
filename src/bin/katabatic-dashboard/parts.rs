//! The one list of the Dashboard's `data-part` names, so a part is renamed in one place. The
//! stylesheet and the page script stay hand-written and are checked against it by the tests.

pub(crate) use list::*;

/// A `Part` has a private field, so only this module can build one, and it holds only the macro
/// and its one use: a part cannot be declared without joining `ALL`.
mod list {
    #[derive(Clone, Copy)]
    pub(crate) struct Part {
        name: &'static str,
        /// Whether the page script's `PARTS` list swaps it on a refresh.
        #[cfg(test)]
        pub(super) refreshed: bool,
    }

    impl Part {
        pub(crate) const fn name(self) -> &'static str {
            self.name
        }
    }

    macro_rules! parts {
        ($($(#[$meta:meta])* $id:ident = $name:literal, refreshed: $refreshed:literal;)*) => {
            $(
                $(#[$meta])*
                pub(crate) const $id: Part = Part {
                    name: $name,
                    #[cfg(test)]
                    refreshed: $refreshed,
                };
            )*

            #[cfg(test)]
            pub(crate) const ALL: &[Part] = &[$($id),*];
        };
    }

    parts! {
        STATUS_AGE = "status-age", refreshed: true;
        HEADLINE = "headline", refreshed: true;
        SLOTS = "slots", refreshed: true;
        PROJECTS = "projects", refreshed: true;
        LAST_24_HOURS = "last-24-hours", refreshed: true;
        RUNNING = "running", refreshed: true;
        HISTORY = "history", refreshed: true;
        #[cfg_attr(
            not(test),
            expect(
                dead_code,
                reason = "no served page carries this part now the app draws the Child page; only the Ledger script's refresh list still names it"
            )
        )]
        CHILD = "child", refreshed: true;
        #[cfg_attr(
            not(test),
            expect(
                dead_code,
                reason = "the app draws this part; the stylesheet keys on it"
            )
        )]
        EVENTS = "events", refreshed: true;
        #[cfg_attr(
            not(test),
            expect(
                dead_code,
                reason = "the app draws this part; the stylesheet keys on it"
            )
        )]
        NOT_CURRENT = "not-current", refreshed: false;
        #[cfg_attr(
            not(test),
            expect(
                dead_code,
                reason = "only the app draws this part; no stylesheet or Rust page names it"
            )
        )]
        UPDATED = "updated", refreshed: false;
        OPEN_CHILD = "open-child", refreshed: false;
        LOOK = "look", refreshed: false;
        LIVE = "live", refreshed: false;
        THEME = "theme", refreshed: false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::{LEDGER_SCRIPT, STYLE};

    /// The part names `text` gives, in order: `data-part=x` (quoted or not), or a script's
    /// `part === 'x'` / `part !== "x"` (the quote tells a name from a variable).
    fn named(text: &str) -> Vec<&str> {
        const QUOTES: [char; 2] = ['"', '\''];
        let mut names = Vec::new();
        for (i, _) in text.char_indices() {
            let rest = &text[i..];
            let name = if let Some(after) = rest.strip_prefix("data-part=") {
                after.strip_prefix(QUOTES).unwrap_or(after)
            } else if let Some(quoted) = rest
                .strip_prefix("part ")
                .and_then(|r| r.strip_prefix("===").or_else(|| r.strip_prefix("!==")))
                .and_then(|r| r.strip_prefix(' '))
            {
                match quoted.strip_prefix(QUOTES) {
                    Some(name) => name,
                    None => continue,
                }
            } else {
                continue;
            };
            let end = name
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
                .unwrap_or(name.len());
            names.push(&name[..end]);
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
        assert_eq!(
            unlisted(
                r#"[data-part='a'] [data-part=b] x.part !== 'c' && d.dataset.part === "e" && partOf(a) === part"#
            ),
            ["a", "b", "c", "e"]
        );
    }

    #[test]
    fn no_two_parts_share_a_name() {
        let mut names: Vec<_> = ALL.iter().map(|p| p.name()).collect();
        names.sort_unstable();
        let total = names.len();
        names.dedup();
        assert_eq!(names.len(), total, "a name is listed twice");
    }

    #[test]
    fn the_stylesheet_and_the_script_name_only_listed_parts() {
        assert_eq!(unlisted(STYLE), Vec::<&str>::new(), "in the stylesheet");
        assert_eq!(unlisted(LEDGER_SCRIPT), Vec::<&str>::new(), "in the script");
    }

    /// The parts in the script's `const PARTS = [...]`.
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
        let script =
            "const PARTS = [\n  '[data-part=\"headline\"]',\n  '[data-part=\"project\"]',\n];";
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
