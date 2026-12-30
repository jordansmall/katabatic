//! Golden fixtures: a surface's produced files compared, both ways, with the committed ones under
//! `tests/fixtures/<surface>/`. Shared by `surfaces.rs` and the dashboard tests.
// Each test crate that pulls this in uses only part of it.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

pub fn files(dir: &Path) -> BTreeMap<String, String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return BTreeMap::new();
    };
    entries
        .map(|entry| {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().into_owned();
            (name, fs::read_to_string(entry.path()).unwrap())
        })
        .collect()
}

/// What is random or release-specific in produced text, replaced by a fixed placeholder so it can
/// be compared with a committed fixture: Katabatic's own version (every release bumps it) as
/// `VERSION`, and each event's `"id"` (a fresh UUIDv7 per line) as `ID`. Only a whole JSON string
/// value is masked, so a longer version or a path containing it is left alone.
pub fn mask(text: &str) -> String {
    const KEY: &str = "\"id\":\"";
    const UUID_LEN: usize = 36;
    let quoted_version = format!("\"{}\"", env!("CARGO_PKG_VERSION"));
    let mut masked = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(KEY) {
        let value = at + KEY.len();
        masked.push_str(&rest[..value]);
        rest = &rest[value..];
        // Only a whole 36-character string value is an event id.
        if rest.len() > UUID_LEN
            && rest.as_bytes()[UUID_LEN] == b'"'
            && rest.is_char_boundary(UUID_LEN)
        {
            masked.push_str("ID");
            rest = &rest[UUID_LEN..];
        }
    }
    masked.push_str(rest);
    masked.replace(&quoted_version, "\"VERSION\"")
}

/// Compare every file of `produced` with `tests/fixtures/<surface>/`, both ways, after [`mask`].
pub fn check(surface: &str, produced: &Path) -> Result<(), String> {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(surface);
    let committed = files(&fixtures);
    let produced: BTreeMap<String, String> = files(produced)
        .into_iter()
        .map(|(name, text)| (name, mask(&text)))
        .collect();

    let mut problems = Vec::new();
    for (name, text) in &produced {
        if committed.get(name) != Some(text) {
            problems.push(format!(
                "tests/fixtures/{surface}/{name} is out of step with its writer.\n\
                 Replace it with the following:\n{text}"
            ));
        }
    }
    for name in committed
        .keys()
        .filter(|name| !produced.contains_key(*name))
    {
        problems.push(format!(
            "tests/fixtures/{surface}/{name} is out of step with its writer, which no longer \
             produces it.\nDelete it."
        ));
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems.join("\n"))
    }
}
