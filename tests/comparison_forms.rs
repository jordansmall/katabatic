//! `katabatic compare` in its two forms: the `--json` document and the human text, run over the same
//! builds, show the same facts. Only the command's output is read, and the human text is reduced to
//! facts (a name, a setting, its old and new value) before comparing, so its layout is not asserted.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// One thing a form says: under `scope`, `key` has `value`. A pair of values reads `old -> new`.
type Fact = (String, String, String);

fn scratch() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "katabatic-forms-{}-{}-{nanos}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// A build directory holding the named fixture as its `description.json`.
fn build(fixture: &str) -> PathBuf {
    let dir = scratch();
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/comparison-builds")
        .join(format!("{fixture}.json"));
    fs::copy(source, dir.join("description.json")).unwrap();
    dir
}

/// The build fixtures each comparison case is run over; no earlier build is the new build alone.
fn builds_of(case: &str) -> &'static [&'static str] {
    match case {
        "changed" => &["base", "changed"],
        "identical" => &["base", "base"],
        "set-of-projects" => &["projects-before", "projects-after"],
        "no-earlier-build" => &["projects-after"],
        other => panic!("comparison fixture `{other}` has no build pair in builds_of"),
    }
}

fn cases() -> Vec<String> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/comparison");
    let mut cases: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .map(|path| path.file_stem().unwrap().to_str().unwrap().to_string())
        .collect();
    cases.sort();
    assert!(!cases.is_empty());
    cases
}

/// Runs `katabatic compare` over the case's builds and returns standard output.
fn run(case: &str, flags: &[&str]) -> String {
    let dirs: Vec<PathBuf> = builds_of(case).iter().map(|name| build(name)).collect();
    let output = Command::new(env!("CARGO_BIN_EXE_katabatic"))
        .env_clear()
        .arg("compare")
        .args(&dirs)
        .args(flags)
        .output()
        .unwrap();
    for dir in &dirs {
        let _ = fs::remove_dir_all(dir);
    }
    assert!(output.status.success(), "{case}: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}

/// How the human text shows a value: `null` as `(absent)`, a string bare when `bare`, anything else
/// as compact JSON. This copies the renderer's encoding, so the check cannot see what the text
/// loses (the string "true" against true, a literal "(absent)" against null).
fn shown(value: &Value, bare: bool) -> String {
    match value {
        Value::Null => "(absent)".to_string(),
        Value::String(text) if bare => text.clone(),
        other => other.to_string(),
    }
}

fn pair(value: &Value, bare: bool) -> String {
    format!(
        "{} -> {}",
        shown(&value["old"], bare),
        shown(&value["new"], bare)
    )
}

fn fact(scope: &str, key: &str, value: impl Into<String>) -> Fact {
    (scope.to_string(), key.to_string(), value.into())
}

fn differences(facts: &mut Vec<Fact>, scope: &str, group: &Value) {
    for difference in group.as_array().unwrap() {
        facts.push(fact(
            scope,
            difference["setting"].as_str().unwrap(),
            pair(difference, false),
        ));
    }
}

/// Every fact the JSON document states.
fn facts_of_document(document: &Value) -> Vec<Fact> {
    let mut facts = vec![
        fact(
            "build",
            "earlier build",
            if document["earlierBuild"].as_bool().unwrap() {
                "yes"
            } else {
                "none"
            },
        ),
        fact(
            "build",
            "katabatic spindrift version",
            pair(&document["katabatic"]["spindriftVersion"], true),
        ),
        fact(
            "build",
            "katabatic revision",
            pair(&document["katabatic"]["revision"], true),
        ),
        fact("build", "group", "host"),
    ];
    differences(&mut facts, "build/host", &document["host"]);
    let projects = document["projects"].as_array().unwrap();
    if projects.is_empty() {
        facts.push(fact("build", "no Project", ""));
    }
    for project in projects {
        let name = project["name"].as_str().unwrap();
        let scope = format!("project {name}");
        facts.push(fact("projects", name, project["change"].as_str().unwrap()));
        facts.push(fact(&scope, "enabled", pair(&project["enabled"], true)));
        facts.push(fact(&scope, "pin", pair(&project["pin"], true)));
        facts.push(fact(
            &scope,
            "consumer spindrift version",
            pair(&project["consumerSpindriftVersion"], true),
        ));
        for group in ["host", "box"] {
            facts.push(fact(&scope, "group", group));
            differences(&mut facts, &format!("{scope}/{group}"), &project[group]);
        }
        if let Some(ignored) = project.get("ignoredSettings") {
            facts.push(fact(&scope, "group", "ignored settings"));
            for setting in ignored.as_array().unwrap() {
                let run = if setting["notRun"].as_bool().unwrap() {
                    "not run"
                } else {
                    "run"
                };
                facts.push(fact(
                    &format!("{scope}/ignored settings"),
                    setting["setting"].as_str().unwrap(),
                    run,
                ));
            }
        }
    }
    facts
}

/// Every fact the human text states. A line with no indent starts a block (the build's `host:` or a
/// Project); indented lines are the block's entries, under a group heading when they are deeper.
fn facts_of_text(text: &str) -> Vec<Fact> {
    let mut facts = Vec::new();
    let mut project: Option<String> = None;
    let mut group: Option<String> = None;
    for line in text.lines() {
        let content = line.trim_start();
        let indent = line.len() - content.len();
        let pair_of = |value: &str| match value.split_once(" -> ") {
            Some(_) => value.to_string(),
            None => panic!("not a `old -> new` value in {line:?}"),
        };
        if indent == 0 {
            group = None;
            if content == "host:" {
                project = None;
                group = Some("build/host".to_string());
                facts.push(fact("build", "group", "host"));
            } else if content == "no Project in either build" {
                facts.push(fact("build", "no Project", ""));
            } else if let Some(value) = content.strip_prefix("earlier build: ") {
                facts.push(fact("build", "earlier build", value));
            } else if let Some((key, value)) = content
                .split_once(": ")
                .filter(|(key, _)| key.starts_with("katabatic "))
            {
                facts.push(fact("build", key, pair_of(value)));
            } else {
                let (name, change) = content
                    .rsplit_once(": ")
                    .unwrap_or_else(|| panic!("unrecognised line {line:?}"));
                facts.push(fact("projects", name, change));
                project = Some(name.to_string());
            }
        } else if indent == 2 && project.is_some() {
            let scope = format!("project {}", project.as_ref().unwrap());
            if let Some(heading) = content.strip_suffix(':') {
                facts.push(fact(&scope, "group", heading));
                group = Some(format!("{scope}/{heading}"));
            } else {
                let (key, value) = content
                    .split_once(": ")
                    .unwrap_or_else(|| panic!("unrecognised line {line:?}"));
                facts.push(fact(&scope, key, pair_of(value)));
            }
        } else {
            let scope = group
                .clone()
                .unwrap_or_else(|| panic!("indented line outside any block {line:?}"));
            if scope.ends_with("/ignored settings") {
                let (setting, run) = match content.strip_suffix(" (not run)") {
                    Some(setting) => (setting, "not run"),
                    None => (content, "run"),
                };
                facts.push(fact(&scope, setting, run));
            } else {
                let (setting, value) = content
                    .split_once(": ")
                    .unwrap_or_else(|| panic!("unrecognised line {line:?}"));
                facts.push(fact(&scope, setting, pair_of(value)));
            }
        }
    }
    facts
}

fn lacking(from: &[Fact], other: &[Fact]) -> Vec<Fact> {
    let mut remaining = other.to_vec();
    let mut lacking = Vec::new();
    for fact in from {
        match remaining.iter().position(|candidate| candidate == fact) {
            Some(at) => {
                remaining.swap_remove(at);
            }
            None => lacking.push(fact.clone()),
        }
    }
    lacking
}

#[test]
fn both_forms_show_the_same_facts_for_every_comparison_fixture() {
    for case in cases() {
        let json = run(&case, &["--json"]);
        // Masked as `check()` in tests/surfaces.rs does, since every release bumps the version.
        let committed = fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/comparison")
                .join(format!("{case}.json")),
        )
        .unwrap();
        let quoted_version = format!("\"{}\"", env!("CARGO_PKG_VERSION"));
        assert!(
            json.replace(&quoted_version, "\"VERSION\"") == committed,
            "{case}: the builds of `{case}` in builds_of are not the ones its fixture was made from"
        );
        let document: Value = serde_json::from_str(&json).unwrap();
        let (document, text) = (
            facts_of_document(&document),
            facts_of_text(&run(&case, &[])),
        );
        let missing = lacking(&document, &text);
        assert!(
            missing.is_empty(),
            "{case}: in the JSON document, not in the human text (scope, key, value): {missing:?}"
        );
        let invented = lacking(&text, &document);
        assert!(
            invented.is_empty(),
            "{case}: in the human text, not in the JSON document (scope, key, value): {invented:?}"
        );
    }
}
