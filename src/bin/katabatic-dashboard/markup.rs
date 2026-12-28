//! The words every page is built from: escaping, outside links, plain-segment and web-URL checks,
//! key attributes, the palette, and issue links with their tracker lookup.

use katabatic::status_reader::{Project, Tracker};

/// Everything that reaches a page from a file or a request goes through here.
pub fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// The one builder for a link that leaves the Dashboard. `href` and `text` are raw and
/// escaped here; `attrs` is trusted attribute names placed before `href` (empty, or e.g.
/// `data-pr`), spaced here. The caller must pass only an http or https `href`.
pub(crate) fn external_link(attrs: &str, href: &str, text: &str) -> String {
    debug_assert!(is_web_url(href), "not a web URL: {href}");
    let attrs = if attrs.is_empty() {
        String::new()
    } else {
        format!("{attrs} ")
    };
    format!(
        "<a {attrs}href=\"{}\" target=\"_blank\" rel=\"noopener noreferrer\">{}<span class=\"visually-hidden\"> (opens in a new tab)</span></a>",
        escape(href),
        escape(text)
    )
}

pub(crate) fn is_web_url(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

/// Non-empty and made only of characters that are the same raw and percent-encoded.
pub(crate) fn is_plain(segment: &str) -> bool {
    !segment.is_empty()
        && segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-._~:".contains(&byte))
}

const PALETTE: u64 = 8;

/// FNV-1a rather than `DefaultHasher`, whose output differs between runs.
/// Depends on the name alone, so adding a Project never recolours another.
pub(crate) fn palette_slot(name: &str) -> u64 {
    let hash = name.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    hash % PALETTE
}

/// The `data-key` attribute the page script matches a card or row by across refreshes; none
/// without a `key`, since a Child the read model lacks has no durable identity.
pub(crate) fn key_attr(key: Option<&str>) -> String {
    key.map_or_else(String::new, |key| format!(" data-key=\"{}\"", escape(key)))
}

/// The Tracker of the Project named `project`, when the status file gives it one.
pub(crate) fn tracker_of<'a>(projects: &'a [Project], project: &str) -> Option<&'a Tracker> {
    projects
        .iter()
        .find(|candidate| candidate.name == project)?
        .tracker
        .as_ref()
}

/// The page of `issue` on its Tracker, for the Trackers that have one to link to. Both
/// the scope and the issue come from files Katabatic does not control, so the link is built
/// only from a plain `owner/repo` and digits, which need no escaping; `external_link` escapes it.
pub(crate) fn issue_href(tracker: Option<&Tracker>, issue: &str) -> Option<String> {
    let tracker = tracker.filter(|tracker| tracker.name == "github")?;
    let (owner, repo) = tracker.scope.split_once('/')?;
    let plain = |segment: &str| is_plain(segment) && !matches!(segment, "." | "..");
    if !plain(owner)
        || !plain(repo)
        || issue.is_empty()
        || !issue.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some(format!("https://github.com/{owner}/{repo}/issues/{issue}"))
}

/// `issue` as `#number`, linked to its page when `issue_href` names one.
pub(crate) fn issue_html(tracker: Option<&Tracker>, issue: &str) -> String {
    let text = format!("#{issue}");
    match issue_href(tracker, issue) {
        Some(href) => external_link("", &href, &text),
        None => escape(&text),
    }
}

/// The pages a shared module must not reach back into, by path or inside a `crate::{..}` or
/// `super::{..}` group (which may span lines).
#[cfg(test)]
pub(crate) fn assert_names_no_page(file: &str, source: &str) {
    const PAGES: [&str; 8] = [
        "pages", "child", "events", "history", "ledger", "projects", "usage", "settings",
    ];
    let code = source.split("#[cfg(test)]").next().unwrap();
    for page in PAGES {
        for path in [format!("crate::{page}"), format!("super::{page}")] {
            assert!(!code.contains(&path), "{file} reaches {path}");
        }
    }
    for root in ["crate::{", "super::{"] {
        for (at, _) in code.match_indices(root) {
            let mut depth = 1;
            let mut item = String::new();
            for c in code[at + root.len()..].chars() {
                match c {
                    '{' => depth += 1,
                    '}' => depth -= 1,
                    _ => {}
                }
                if depth == 0 || (depth == 1 && c == ',') {
                    let first = item.trim().split("::").next().unwrap_or("").trim();
                    assert!(
                        !PAGES.contains(&first),
                        "{file} reaches {root}{first} in a group"
                    );
                    item.clear();
                } else {
                    item.push(c);
                }
                if depth == 0 {
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn names_no_page_module() {
        super::assert_names_no_page("markup.rs", include_str!("markup.rs"));
    }
}

#[cfg(test)]
mod guard_tests {
    use super::assert_names_no_page;

    #[test]
    #[should_panic(expected = "reaches")]
    fn a_grouped_import_of_a_page_is_caught() {
        assert_names_no_page("x.rs", "use crate::{events, parts};");
    }

    #[test]
    #[should_panic(expected = "reaches")]
    fn a_multi_line_group_is_caught() {
        assert_names_no_page("x.rs", "use super::{\n    parts,\n    ledger::Thing,\n};");
    }

    #[test]
    fn other_crates_and_non_page_modules_are_fine() {
        assert_names_no_page(
            "x.rs",
            "use katabatic::events::parse;\nuse crate::{parts, query::Query};\nuse crate::parts;",
        );
    }

    #[test]
    fn a_page_named_only_in_the_test_tail_is_fine() {
        assert_names_no_page(
            "x.rs",
            "use crate::parts;\n#[cfg(test)]\nuse crate::{events};",
        );
    }
}
