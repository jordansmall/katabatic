//! Escaping and the plain-segment check, for what reaches a page from a file or a request.

/// Everything that reaches a page from a file or a request goes through here.
pub fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// Non-empty and made only of characters that are the same raw and percent-encoded.
pub(crate) fn is_plain(segment: &str) -> bool {
    !segment.is_empty()
        && segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-._~:".contains(&byte))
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
