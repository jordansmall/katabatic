//! `katabatic compare`: the real binary run over the builder-produced descriptions committed in
//! `tests/fixtures/comparison-builds/`. Only its output is asserted on.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn scratch() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "katabatic-compare-{}-{}-{nanos}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// A build directory holding the named fixture as its `description.json`.
fn build(fixture: &str) -> PathBuf {
    let dir = scratch();
    build_in(&dir, fixture);
    dir
}

/// Puts the named fixture into the existing `dir` as its `description.json`.
fn build_in(dir: &Path, fixture: &str) {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/comparison-builds")
        .join(format!("{fixture}.json"));
    fs::copy(source, dir.join("description.json")).unwrap();
}

fn compare(old: &Path, new: &Path, flags: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_katabatic"))
        .env_clear()
        .arg("compare")
        .arg(old)
        .arg(new)
        .args(flags)
        .output()
        .unwrap()
}

/// The `--json` document of comparing two fixtures.
fn document(old: &str, new: &str) -> Value {
    let (old, new) = (build(old), build(new));
    let output = compare(&old, &new, &["--json"]);
    let _ = fs::remove_dir_all(&old);
    let _ = fs::remove_dir_all(&new);
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

/// Asserts that comparing base with `case` lists exactly the `(setting, old, new)` entries under
/// `host`, none of them under `box`, and nothing Box-only.
fn assert_host(case: &str, expected: &[(&str, Value, Value)]) {
    assert_host_between("base", case, expected);
}

/// `assert_host` for a comparison that starts from `old` rather than from base.
fn assert_host_between(old: &str, new: &str, expected: &[(&str, Value, Value)]) {
    let document = document(old, new);
    let demo = &document["projects"][0];
    let host = demo["host"].as_array().unwrap();
    let boxed = demo["box"].as_array().unwrap();
    assert_eq!(host.len(), expected.len(), "host: {host:?}");
    for (setting, old, new) in expected {
        let found: Vec<_> = host.iter().filter(|d| d["setting"] == *setting).collect();
        assert_eq!(found.len(), 1, "{setting} in host: {host:?}");
        assert_eq!(found[0]["old"], *old, "{setting}");
        assert_eq!(found[0]["new"], *new, "{setting}");
        assert!(
            boxed.iter().all(|d| d["setting"] != *setting),
            "{setting} in box: {boxed:?}"
        );
    }
    assert_eq!(boxed, &Vec::<Value>::new(), "nothing here is Box-only");
}

#[test]
fn identical_builds_are_unchanged() {
    let document = document("base", "base");
    assert_eq!(document["schema"], 1);
    let projects = document["projects"].as_array().unwrap();
    assert_eq!(projects.len(), 1);
    let demo = &projects[0];
    assert_eq!(demo["name"], "demo");
    assert_eq!(demo["change"], "unchanged");
    assert_eq!(demo["pin"]["old"], demo["pin"]["new"]);
    assert_eq!(demo["host"], json!([]));
    assert_eq!(demo["box"], json!([]));
}

#[test]
fn a_pin_and_a_box_only_setting_change() {
    let document = document("base", "box-only");
    let demo = &document["projects"][0];
    assert_eq!(demo["change"], "changed");
    assert_eq!(
        demo["pin"],
        json!({
            "old": "0123456789abcdef0123456789abcdef01234567",
            "new": "89abcdef0123456789abcdef0123456789abcdef",
        })
    );
    assert_eq!(demo["host"], json!([]));
    assert_eq!(
        demo["box"],
        json!([{ "setting": "AUTO_LINT", "old": "", "new": "1" }])
    );
}

#[test]
fn a_setting_present_in_one_build_is_null_in_the_other() {
    let removed = document("base", "no-secrets-file");
    assert_eq!(
        removed["projects"][0]["host"],
        json!([{ "setting": "secretsFile", "old": "/srv/secrets/demo.env", "new": null }])
    );
    let added = document("no-secrets-file", "base");
    assert_eq!(
        added["projects"][0]["host"],
        json!([{ "setting": "secretsFile", "old": null, "new": "/srv/secrets/demo.env" }])
    );
}

#[test]
fn the_human_form_is_produced() {
    let (old, new) = (build("base"), build("changed"));
    let output = compare(&old, &new, &[]);
    let _ = fs::remove_dir_all(&old);
    let _ = fs::remove_dir_all(&new);
    assert!(output.status.success(), "{output:?}");
    assert!(!output.stdout.is_empty());
}

#[test]
fn an_unreadable_build_is_an_error_naming_it() {
    let good = build("base");
    let empty = scratch();
    let garbage = scratch();
    fs::write(garbage.join("description.json"), "not json").unwrap();
    for bad in [&empty, &garbage] {
        let output = compare(&good, bad, &["--json"]);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty());
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains(&bad.display().to_string()), "{stderr}");
        assert!(stderr.contains("new build"), "{stderr}");
    }
    let output = compare(&empty, &good, &[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("old build")
    );
    for dir in [good, empty, garbage] {
        let _ = fs::remove_dir_all(dir);
    }
}

#[test]
fn bad_usage_exits_2() {
    let output = Command::new(env!("CARGO_BIN_EXE_katabatic"))
        .env_clear()
        .args(["compare"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn a_new_issue_tracker_is_host_affecting() {
    let anthropic = json!({ "anyOf": ["CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_API_KEY"] });
    let github = json!({ "anyOf": ["GH_TOKEN"] });
    let forgejo = json!({ "anyOf": ["FORGEJO_TOKEN"] });
    assert_host(
        "issue-tracker",
        &[
            ("issueTracker.name", json!("github"), json!("forgejo")),
            ("ISSUE_TRACKER", json!("github"), json!("forgejo")),
            (
                "credentials",
                json!([anthropic, github]),
                json!([anthropic, forgejo, github]),
            ),
        ],
    );
}

#[test]
fn a_new_issue_tracker_scope_is_host_affecting() {
    assert_host(
        "scope",
        &[
            ("issueTracker.scope", json!("example/demo"), json!("ENG")),
            ("issueTracker.name", json!("github"), json!("jira")),
            ("ISSUE_TRACKER", json!("github"), json!("jira")),
            ("JIRA_BASE_URL", json!(""), json!("https://example.invalid")),
            ("JIRA_PROJECT_KEY", json!(""), json!("ENG")),
        ],
    );
}

#[test]
fn a_new_target_repository_is_host_affecting() {
    assert_host(
        "target-repo",
        &[
            ("REPO_SLUG", json!("example/demo"), json!("example/other")),
            (
                "issueTracker.scope",
                json!("example/demo"),
                json!("example/other"),
            ),
        ],
    );
}

#[test]
fn a_new_landing_mode_is_host_affecting() {
    assert_host(
        "landing",
        &[("MERGE_MODE", json!("immediate"), json!("manual"))],
    );
}

#[test]
fn a_changed_credential_list_is_host_affecting() {
    let anthropic = json!({ "anyOf": ["CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_API_KEY"] });
    let github = json!({ "anyOf": ["GH_TOKEN"] });
    let forgejo = json!({ "anyOf": ["FORGEJO_TOKEN"] });
    assert_host(
        "credentials",
        &[
            ("CODE_FORGE", json!("github"), json!("forgejo")),
            (
                "credentials",
                json!([anthropic, github]),
                json!([anthropic, github, forgejo]),
            ),
        ],
    );
}

#[test]
fn a_new_model_is_host_affecting() {
    assert_host(
        "model",
        &[(
            "MODEL",
            json!("claude-sonnet-5-5"),
            json!("claude-opus-4-5"),
        )],
    );
}

#[test]
fn continuous_dispatch_is_host_affecting() {
    assert_host(
        "dispatch",
        &[("CONTINUOUS_DISPATCH", json!(""), json!("1"))],
    );
}

#[test]
fn a_new_runtime_is_host_affecting() {
    assert_host(
        "runtime",
        &[
            ("runtime", json!("bwrap"), json!("podman")),
            (
                "runtimeProgram",
                json!(
                    "/nix/store/00000000000000000000000000000000-katabatic-program-bwrap/bin/bwrap"
                ),
                json!(
                    "/nix/store/00000000000000000000000000000000-katabatic-program-podman/bin/podman"
                ),
            ),
            (
                "helperPrograms",
                json!([
                    "/nix/store/00000000000000000000000000000000-katabatic-program-pasta/bin/pasta",
                    "/nix/store/00000000000000000000000000000000-katabatic-program-sh/bin/sh",
                ]),
                json!([]),
            ),
        ],
    );
}

#[test]
fn a_new_runtime_program_is_host_affecting() {
    assert_host(
        "runtime-program",
        &[(
            "runtimeProgram",
            json!("/nix/store/00000000000000000000000000000000-katabatic-program-bwrap/bin/bwrap"),
            json!("/nix/store/00000000000000000000000000000001-katabatic-program-bwrap/bin/bwrap"),
        )],
    );
}

#[test]
fn a_new_driver_is_host_affecting() {
    let anthropic = json!({ "anyOf": ["CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_API_KEY"] });
    let github = json!({ "anyOf": ["GH_TOKEN"] });
    assert_host(
        "driver",
        &[
            ("driver", json!("claude"), json!("opencode")),
            (
                "MODEL",
                json!("claude-sonnet-5-5"),
                json!("anthropic/claude-sonnet-5-5"),
            ),
            (
                "REVIEW_MODEL",
                json!("claude-opus-5-5"),
                json!("anthropic/claude-opus-5-5"),
            ),
            (
                "SCOUT_MODEL",
                json!("claude-haiku-5-5"),
                json!("anthropic/claude-haiku-5-5"),
            ),
            ("credentials", json!([anthropic, github]), json!([github])),
            (
                "optionalCredentials",
                json!([]),
                json!(["OPENCODE_PROVIDERS_CONTENT", "OPENCODE_AUTH_CONTENT"]),
            ),
        ],
    );
}

#[test]
fn a_tier_change_is_a_credential_change() {
    // Only the review tier moves, onto the prefix that gates `OPENCODE_AUTH_CONTENT`.
    assert_host_between(
        "driver",
        "tier",
        &[
            (
                "REVIEW_MODEL",
                json!("anthropic/claude-opus-5-5"),
                json!("github-copilot/gpt-5"),
            ),
            (
                "credentials",
                json!([{ "anyOf": ["GH_TOKEN"] }]),
                json!([{ "anyOf": ["OPENCODE_AUTH_CONTENT"] }, { "anyOf": ["GH_TOKEN"] }]),
            ),
            (
                "optionalCredentials",
                json!(["OPENCODE_PROVIDERS_CONTENT", "OPENCODE_AUTH_CONTENT"]),
                json!(["OPENCODE_PROVIDERS_CONTENT"]),
            ),
        ],
    );
}

#[test]
fn a_new_weight_is_host_affecting() {
    assert_host("weight", &[("weight", json!(1), json!(3))]);
}

#[test]
fn a_new_cap_is_host_affecting() {
    assert_host("cap", &[("cap", json!(null), json!(2))]);
}

#[test]
fn a_new_model_account_is_host_affecting() {
    assert_host(
        "model-account",
        &[("modelAccount", json!(null), json!("team-b"))],
    );
}

#[test]
fn a_new_probe_idle_ceiling_is_host_affecting() {
    assert_host(
        "probe-idle-ceiling",
        &[("probeIdleCeiling", json!(null), json!(1200))],
    );
}

#[test]
fn a_new_awake_window_is_host_affecting() {
    assert_host(
        "awake-window",
        &[(
            "awakeWindow",
            json!([]),
            json!([{ "start": "09:00", "end": "17:00", "days": ["mon", "tue"] }]),
        )],
    );
}

/// Every path under `root` with its length and modification time.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, (u64, SystemTime)> {
    let mut found = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let meta = fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                pending.push(path.clone());
            }
            found.insert(path, (meta.len(), meta.modified().unwrap()));
        }
    }
    found
}

#[test]
fn comparing_needs_nothing_and_writes_nothing() {
    let root = scratch();
    let (old, new, cwd) = (root.join("old"), root.join("new"), root.join("cwd"));
    for (dir, fixture) in [(&old, "base"), (&new, "changed")] {
        fs::create_dir(dir).unwrap();
        build_in(dir, fixture);
    }
    fs::create_dir(&cwd).unwrap();
    let before = snapshot(&root);

    // No HOME, no credentials, no PATH, no State root, and a working directory of its own.
    let output = Command::new(env!("CARGO_BIN_EXE_katabatic"))
        .env_clear()
        .current_dir(&cwd)
        .arg("compare")
        .arg(&old)
        .arg(&new)
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(snapshot(&root), before);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_builds_own_program_passes_its_description_first() {
    let (old, new) = (build("base"), build("changed"));
    let output = Command::new(env!("CARGO_BIN_EXE_katabatic"))
        .env_clear()
        .args(["--description", "/nonexistent/description.json", "compare"])
        .arg(&old)
        .arg(&new)
        .arg("--json")
        .output()
        .unwrap();
    let plain = compare(&old, &new, &["--json"]);
    let _ = fs::remove_dir_all(&old);
    let _ = fs::remove_dir_all(&new);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, plain.stdout);
}

#[test]
fn the_document_names_each_builds_katabatic_and_that_an_earlier_build_was_given() {
    let document = document("projects-before", "projects-after");
    assert_eq!(document["earlierBuild"], true);
    // No fixture declares a Configuration revision, so only its null side can be seen here.
    assert_eq!(
        document["katabatic"],
        json!({
            "spindriftVersion": { "old": "0.40.2", "new": "0.40.3" },
            "revision": { "old": null, "new": null },
        })
    );
}

#[test]
fn a_project_enabled_in_both_builds_says_so_and_names_its_consumers_spindrift() {
    let document = document("base", "base");
    let demo = &document["projects"][0];
    assert_eq!(demo["enabled"], json!({ "old": true, "new": true }));
    assert_eq!(
        demo["consumerSpindriftVersion"],
        json!({ "old": "0.40.2", "new": "0.40.2" })
    );
    assert!(demo.get("ignoredSettings").is_none(), "{demo}");
}

/// The Project named `name` in the comparison of two fixtures.
fn project(old: &str, new: &str, name: &str) -> Value {
    let document = document(old, new);
    document["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == name)
        .unwrap_or_else(|| panic!("{name} in {document}"))
        .clone()
}

#[test]
fn a_project_only_in_the_new_build_is_added_with_every_setting_and_its_ignored_ones() {
    let fresh = project("projects-before", "projects-after", "fresh");
    assert_eq!(fresh["change"], "added");
    assert_eq!(fresh["enabled"], json!({ "old": null, "new": true }));
    assert_eq!(fresh["pin"]["old"], Value::Null);
    assert_eq!(
        fresh["pin"]["new"],
        "0123456789abcdef0123456789abcdef01234567"
    );
    assert_eq!(
        fresh["consumerSpindriftVersion"],
        json!({ "old": null, "new": "0.40.2" })
    );
    assert_eq!(
        fresh["ignoredSettings"],
        json!([
            { "setting": "extraClosures", "notRun": false },
            { "setting": "runtime", "notRun": false },
        ])
    );
    for list in ["host", "box"] {
        let entries = fresh[list].as_array().unwrap();
        assert!(!entries.is_empty(), "{list}");
        assert!(entries.iter().all(|d| d["old"].is_null()), "{list}");
    }
    let host = fresh["host"].as_array().unwrap();
    // Listed although its value is null, because every setting is.
    let cap = host.iter().find(|d| d["setting"] == "cap").unwrap();
    assert_eq!(cap["new"], Value::Null);
    let names: Vec<_> = host
        .iter()
        .map(|d| d["setting"].as_str().unwrap())
        .collect();
    assert!(names.is_sorted(), "{names:?}");
    assert!(names.contains(&"driver") && names.contains(&"issueTracker.scope"));
}

#[test]
fn a_project_only_in_the_earlier_build_is_removed_and_nothing_of_it_runs() {
    let gone = project("projects-before", "projects-after", "gone");
    assert_eq!(gone["change"], "removed");
    assert_eq!(gone["enabled"], json!({ "old": true, "new": null }));
    assert_eq!(
        gone["pin"],
        json!({ "old": "0123456789abcdef0123456789abcdef01234567", "new": null })
    );
    assert_eq!(
        gone["consumerSpindriftVersion"],
        json!({ "old": "0.40.2", "new": null })
    );
    assert_eq!(gone["host"], json!([]));
    assert_eq!(gone["box"], json!([]));
    assert!(gone.get("ignoredSettings").is_none(), "{gone}");
}

#[test]
fn a_project_disabled_then_enabled_lists_every_setting_and_its_ignored_ones() {
    let waking = project("projects-before", "projects-after", "waking");
    assert_eq!(waking["change"], "enabled");
    assert_eq!(waking["enabled"], json!({ "old": false, "new": true }));
    assert_eq!(waking["pin"]["old"], Value::Null);
    assert_eq!(
        waking["consumerSpindriftVersion"],
        json!({ "old": null, "new": "0.40.2" })
    );
    assert_eq!(
        waking["ignoredSettings"],
        json!([{ "setting": "runtime", "notRun": false }])
    );
    let host = waking["host"].as_array().unwrap();
    assert!(!host.is_empty());
    assert!(host.iter().all(|d| d["old"].is_null()));
}

#[test]
fn a_project_enabled_then_disabled_is_disabled_and_nothing_of_it_runs() {
    let sleeper = project("projects-before", "projects-after", "sleeper");
    assert_eq!(sleeper["change"], "disabled");
    assert_eq!(sleeper["enabled"], json!({ "old": true, "new": false }));
    assert_eq!(sleeper["pin"]["new"], Value::Null);
    assert_eq!(
        sleeper["consumerSpindriftVersion"],
        json!({ "old": "0.40.2", "new": null })
    );
    assert_eq!(sleeper["host"], json!([]));
    assert_eq!(sleeper["box"], json!([]));
    assert!(sleeper.get("ignoredSettings").is_none(), "{sleeper}");
}

#[test]
fn a_project_added_while_disabled_is_added_with_nothing_to_run() {
    let sleeper = project("base", "projects-after", "sleeper");
    assert_eq!(sleeper["change"], "added");
    assert_eq!(sleeper["enabled"], json!({ "old": null, "new": false }));
    assert_eq!(sleeper["pin"], json!({ "old": null, "new": null }));
    assert_eq!(
        sleeper["consumerSpindriftVersion"],
        json!({ "old": null, "new": null })
    );
    assert_eq!(sleeper["host"], json!([]));
    assert_eq!(sleeper["box"], json!([]));
    assert!(sleeper.get("ignoredSettings").is_none(), "{sleeper}");
}

#[test]
fn a_project_disabled_in_both_builds_is_unchanged() {
    let waking = project("projects-before", "projects-before", "waking");
    assert_eq!(waking["change"], "unchanged");
    assert_eq!(waking["enabled"], json!({ "old": false, "new": false }));
    assert_eq!(waking["pin"], json!({ "old": null, "new": null }));
    assert_eq!(
        waking["consumerSpindriftVersion"],
        json!({ "old": null, "new": null })
    );
    assert_eq!(waking["host"], json!([]));
    assert_eq!(waking["box"], json!([]));
    assert!(waking.get("ignoredSettings").is_none(), "{waking}");
}

#[test]
fn every_project_in_either_build_is_listed_sorted_by_name() {
    let document = document("projects-before", "projects-after");
    let names: Vec<_> = document["projects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["demo", "fresh", "gone", "sleeper", "waking"]);
}

#[test]
fn a_host_wide_change_leaves_a_project_unchanged() {
    // projects-after raises pool.size, which is not a Project's own setting.
    let demo = project("projects-before", "projects-after", "demo");
    assert_eq!(demo["change"], "unchanged");
}

#[test]
fn identical_builds_have_no_host_setting_that_differs() {
    assert_eq!(document("base", "base")["host"], json!([]));
}

#[test]
fn a_changed_pool_size_is_the_one_host_setting_that_differs() {
    assert_eq!(
        document("projects-before", "projects-after")["host"],
        json!([{ "setting": "pool.size", "old": 2, "new": 3 }])
    );
}

#[test]
fn a_time_zone_set_in_the_new_build_is_listed_against_null() {
    assert_eq!(
        document("base", "awake-window")["host"],
        json!([
            { "setting": "timeZone", "old": null, "new": "Europe/London" },
            {
                "setting": "timeZoneFile",
                "old": null,
                "new": "/nix/store/00000000000000000000000000000000-tzdata-VERSION/share/zoneinfo/Europe/London"
            }
        ])
    );
}

#[test]
fn host_settings_are_named_by_their_option_path() {
    assert_eq!(
        document("base", "host-settings")["host"],
        json!([
            { "setting": "extraVars.EXTRA_ONE", "old": null, "new": "1" },
            { "setting": "extraVars.EXTRA_TWO", "old": null, "new": "2" },
            { "setting": "probe.baseInterval", "old": 60, "new": 30 },
            { "setting": "secretsFile", "old": null, "new": "/srv/secrets/host.env" },
        ])
    );
}

#[test]
fn a_change_to_the_secret_command_programs_is_listed_as_a_host_setting() {
    assert_eq!(
        document("base", "secret-command-programs")["host"],
        json!([{
            "setting": "secretCommandPrograms",
            "old": [],
            "new": ["/nix/store/00000000000000000000000000000000-jq/bin"],
        }])
    );
}

#[test]
fn a_configuration_revision_set_in_the_new_build_is_listed_against_null() {
    assert_eq!(
        document("base", "host-settings")["katabatic"]["revision"],
        json!({ "old": null, "new": "fedcba9876543210fedcba9876543210fedcba98" })
    );
}

/// Runs `katabatic compare <new> [flags]`: one build means there is no earlier one.
fn compare_one(new: &Path, flags: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_katabatic"))
        .env_clear()
        .arg("compare")
        .arg(new)
        .args(flags)
        .output()
        .unwrap()
}

/// The `--json` document of comparing one fixture against no earlier build.
fn document_alone(new: &str) -> Value {
    let new = build(new);
    let output = compare_one(&new, &["--json"]);
    let _ = fs::remove_dir_all(&new);
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn a_single_build_has_no_earlier_build() {
    assert_eq!(document_alone("projects-after")["earlierBuild"], false);
}

#[test]
fn with_no_earlier_build_every_project_is_added_and_every_old_is_null() {
    let document = document_alone("projects-after");
    assert_eq!(
        document["katabatic"]["spindriftVersion"]["old"],
        Value::Null
    );
    assert_eq!(document["katabatic"]["revision"]["old"], Value::Null);
    let projects = document["projects"].as_array().unwrap();
    let names: Vec<_> = projects
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["demo", "fresh", "sleeper", "waking"]);
    for project in projects {
        assert_eq!(project["change"], "added", "{project}");
        for pair in ["enabled", "pin", "consumerSpindriftVersion"] {
            assert_eq!(project[pair]["old"], Value::Null, "{project}");
        }
        for group in ["host", "box"] {
            for entry in project[group].as_array().unwrap() {
                assert_eq!(entry["old"], Value::Null, "{entry}");
            }
        }
    }
    // A Project disabled in the new build has nothing that will run.
    let sleeper = &projects[2];
    assert_eq!(sleeper["enabled"]["new"], false);
    assert!(sleeper["host"].as_array().unwrap().is_empty());
    assert!(sleeper["box"].as_array().unwrap().is_empty());
    assert!(!projects[0]["host"].as_array().unwrap().is_empty());
}

#[test]
fn with_no_earlier_build_every_host_setting_is_listed_against_null() {
    let document = document_alone("projects-after");
    let host = document["host"].as_array().unwrap();
    assert!(host.iter().all(|d| d["old"] == Value::Null), "{host:?}");
    assert!(host.contains(&json!({"setting": "pool.size", "old": null, "new": 3})));
    assert!(host.contains(&json!({"setting": "timeZone", "old": null, "new": null})));
    // The description omits `secretsFile` when it is null, but it is still a host setting.
    assert!(host.contains(&json!({"setting": "secretsFile", "old": null, "new": null})));
}

#[test]
fn the_human_form_of_one_build_is_produced() {
    let new = build("projects-after");
    let output = compare_one(&new, &[]);
    let _ = fs::remove_dir_all(&new);
    assert!(output.status.success(), "{output:?}");
    assert!(!output.stdout.is_empty());
}

#[test]
fn three_builds_or_an_unknown_flag_are_a_usage_error() {
    let (a, b) = (build("base"), build("changed"));
    let three = Command::new(env!("CARGO_BIN_EXE_katabatic"))
        .env_clear()
        .arg("compare")
        .args([&a, &b, &a])
        .output()
        .unwrap();
    let flagged = compare_one(Path::new("--yaml"), &[]);
    let extra = compare(&a, &b, &["--yaml"]);
    let one_flagged = compare_one(&a, &["--yaml"]);
    let _ = fs::remove_dir_all(&a);
    let _ = fs::remove_dir_all(&b);
    for output in [three, flagged, extra, one_flagged] {
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("usage:"));
    }
}

#[test]
fn an_ignored_consumer_setting_that_was_not_run_is_flagged_with_no_earlier_build() {
    let new = scratch();
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/description.json"),
        new.join("description.json"),
    )
    .unwrap();
    let json = compare_one(&new, &["--json"]);
    let human = compare_one(&new, &[]);
    let _ = fs::remove_dir_all(&new);
    assert!(json.status.success(), "{json:?}");
    assert!(human.status.success(), "{human:?}");
    assert!(!human.stdout.is_empty());
    let document: Value = serde_json::from_slice(&json.stdout).unwrap();
    let project = document["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "demo")
        .unwrap_or_else(|| panic!("demo in {document}"));
    assert_eq!(
        project["ignoredSettings"],
        json!([
            {"setting": "defaults.butlerChores", "notRun": true},
            {"setting": "runtime", "notRun": false},
        ])
    );
}
