//! The front end's files, built by `build.rs` and named by their content, with a gzip copy of each.

#![expect(dead_code, reason = "served from the next commit")]

include!(concat!(env!("OUT_DIR"), "/assets.rs"));

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::STYLE;

    #[test]
    fn the_app_is_named_by_its_content_and_compressed() {
        assert!(APP.path.starts_with("/assets/app-") && APP.path.ends_with(".js"));
        assert!(APP.raw.len() > 1000, "Preact is bundled in");
        assert_eq!(APP.gzip[..2], [0x1f, 0x8b]);
    }

    #[test]
    fn the_stylesheet_is_the_one_the_pages_inline() {
        assert!(STYLESHEET.path.starts_with("/assets/style-") && STYLESHEET.path.ends_with(".css"));
        assert_eq!(STYLESHEET.raw, STYLE.as_bytes());
        assert_eq!(STYLESHEET.gzip[..2], [0x1f, 0x8b]);
    }
}
