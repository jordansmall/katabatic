//! The front end's files, built by `build.rs` and named by their content, with a gzip copy of each.

use crate::http::Response;

include!(concat!(env!("OUT_DIR"), "/assets.rs"));

/// The asset at `path`, compressed when the client accepts it; `None` for any other path, so a
/// previous build's name is as unknown as any other. Range is not honoured: an asset is small
/// and whole-body answers are always valid.
pub fn serve(path: &str, accept_encoding: Option<&str>) -> Option<Response> {
    let asset = [APP, FIRST_FRAME, STYLESHEET]
        .into_iter()
        .find(|asset| asset.path == path)?;
    let gzip = accepts_gzip(accept_encoding);
    // The name changes with the content, so the answer can never go stale.
    let mut headers = vec![
        (
            "Cache-Control",
            "public, max-age=31536000, immutable".to_string(),
        ),
        ("Vary", "Accept-Encoding".to_string()),
    ];
    if gzip {
        headers.push(("Content-Encoding", "gzip".to_string()));
    }
    Some(Response {
        status: 200,
        content_type: asset.content_type,
        content_range: None,
        headers,
        body: if gzip { asset.gzip } else { asset.raw }.to_vec(),
    })
}

/// Whether `Accept-Encoding` accepts gzip: named with a nonzero weight, or else covered by a
/// `*` of nonzero weight. A weight that does not parse counts as refusal, since the raw bytes
/// are always acceptable.
fn accepts_gzip(accept_encoding: Option<&str>) -> bool {
    let mut gzip = None;
    let mut any = None;
    for coding in accept_encoding.unwrap_or("").split(',') {
        let (name, params) = coding.split_once(';').unwrap_or((coding, ""));
        let weight = params
            .split(';')
            .find_map(|param| {
                let (key, value) = param.split_once('=')?;
                key.trim().eq_ignore_ascii_case("q").then(|| value.trim())
            })
            .map_or(Some(1.0), |value| value.parse::<f32>().ok());
        let accepted = weight.is_some_and(|weight| weight > 0.0);
        match name.trim().to_ascii_lowercase().as_str() {
            "gzip" => gzip = Some(accepted),
            "*" => any = Some(accepted),
            _ => {}
        }
    }
    gzip.or(any).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::STYLE;

    fn header<'a>(response: &'a Response, name: &str) -> Option<&'a str> {
        let mut found = response.headers.iter().filter(|(n, _)| *n == name);
        let value = found.next().map(|(_, value)| value.as_str());
        assert!(found.next().is_none(), "{name} sent twice");
        value
    }

    #[test]
    fn a_client_accepting_gzip_gets_the_compressed_bundle() {
        let response = serve(APP.path, Some("gzip, deflate")).expect("the bundle is served");
        assert_eq!(response.status, 200);
        assert_eq!(response.content_type, APP.content_type);
        assert_eq!(response.body, APP.gzip);
        assert_eq!(header(&response, "Content-Encoding"), Some("gzip"));
    }

    #[test]
    fn a_client_not_accepting_gzip_gets_the_raw_bytes() {
        for accept in [None, Some(""), Some("br, deflate")] {
            let response = serve(STYLESHEET.path, accept).expect("the stylesheet is served");
            assert_eq!(response.body, STYLESHEET.raw, "{accept:?}");
            assert_eq!(header(&response, "Content-Encoding"), None, "{accept:?}");
        }
    }

    #[test]
    fn the_app_is_named_by_its_content_and_compressed() {
        assert!(APP.path.starts_with("/assets/app-") && APP.path.ends_with(".js"));
        assert!(APP.raw.len() > 1000, "Preact is bundled in");
        assert_eq!(APP.gzip[..2], [0x1f, 0x8b]);
    }

    #[test]
    fn the_first_frame_script_is_named_by_its_content_compressed_and_small() {
        assert!(
            FIRST_FRAME.path.starts_with("/assets/first-frame-")
                && FIRST_FRAME.path.ends_with(".js")
        );
        assert!(FIRST_FRAME.raw.len() < 2000, "no Preact in it");
        assert_eq!(FIRST_FRAME.gzip[..2], [0x1f, 0x8b]);
        let served = serve(FIRST_FRAME.path, None).expect("the script is served");
        assert_eq!(served.body, FIRST_FRAME.raw);
    }

    #[test]
    fn both_forms_are_cached_for_as_long_as_the_build_lasts_and_vary_by_encoding() {
        for accept in [None, Some("gzip")] {
            let response = serve(APP.path, accept).expect("the bundle is served");
            assert_eq!(
                header(&response, "Cache-Control"),
                Some("public, max-age=31536000, immutable")
            );
            assert_eq!(header(&response, "Vary"), Some("Accept-Encoding"));
        }
    }

    #[test]
    fn another_builds_name_is_not_served() {
        assert!(serve("/assets/app-0000000000000000.js", Some("gzip")).is_none());
        assert!(serve("/assets/", None).is_none());
    }

    #[test]
    fn gzip_is_accepted_by_name_or_wildcard_unless_refused() {
        for accept in [
            "GZIP",
            "br, gzip;q=0.5",
            " gzip ; q=1 ",
            "*",
            "deflate, *;q=0.1",
            "*, gzip;q=1",
        ] {
            assert!(accepts_gzip(Some(accept)), "{accept}");
        }
        for accept in [
            "gzip;q=0",
            "gzip;q=0.0, *",
            "*;q=0",
            "*;q=0, gzip;q=0",
            "gzip;q=0.000",
            "x-gzip",
            "gzip;q=junk",
        ] {
            assert!(!accepts_gzip(Some(accept)), "{accept}");
        }
    }

    #[test]
    fn the_stylesheet_is_the_one_build_rs_compiled() {
        assert!(STYLESHEET.path.starts_with("/assets/style-") && STYLESHEET.path.ends_with(".css"));
        assert_eq!(STYLESHEET.raw, STYLE.as_bytes());
        assert_eq!(STYLESHEET.gzip[..2], [0x1f, 0x8b]);
    }
}
