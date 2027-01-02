use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use katabatic::{demand, description, errand, launch, state_root};
use serde_json::Value;

const FIXTURE: &str = "tests/fixtures/description.json";

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(FIXTURE)
}

#[test]
fn reading_the_fixture_hands_out_the_host_settings_and_the_project() {
    let description = description::read(&fixture()).unwrap();

    assert_eq!(description.pool_size, 2);
    assert_eq!(description.runtime, "bwrap");
    assert_eq!(
        description.revision.as_deref(),
        Some("fedcba9876543210fedcba9876543210fedcba98")
    );
    assert_eq!(description.spindrift_version, "0.40.2");
    assert_eq!(description.dashboard_listen_address, "127.0.0.1:8098");
    assert_eq!(
        description.secrets_file.as_deref(),
        Some(Path::new("/run/secrets/katabatic.env"))
    );

    let secs = Duration::from_secs;
    let host = &description.host_settings;
    assert_eq!(host.probe_base_interval, secs(61));
    assert_eq!(host.probe_idle_ceiling, secs(601));
    assert_eq!(host.probe_time_limit, secs(121));
    assert_eq!(host.backing_off_threshold, 4);
    assert_eq!(host.backing_off_first_wait, secs(301));
    assert_eq!(host.backing_off_ceiling, secs(3601));
    assert_eq!(host.late_merge_sweep_interval, secs(602));
    assert_eq!(host.late_merge_sweep_time_limit, secs(302));
    assert_eq!(host.child_abort_wait, secs(122));
    assert_eq!(host.child_leftover_check_interval, secs(4));
    assert_eq!(host.child_turn_bound, secs(123));
    assert_eq!(host.box_build_concurrency, 3);
    assert_eq!(host.box_build_time_limit, secs(7201));
    assert_eq!(host.runtime_check_time_limit, secs(124));
    assert_eq!(host.check_interval, secs(303));
    assert_eq!(host.applied_build_check_interval, secs(3));
    assert_eq!(host.applied_build_apply_wait, secs(305));
    assert_eq!(host.requests_max_age, secs(31));
    assert_eq!(host.pause_longest, secs(86_401));
    assert_eq!(host.log_removal_age, Some(secs(7 * 86_400)));
    assert_eq!(host.events_removal_age, None);
    assert_eq!(host.children_removal_age, None);

    assert_eq!(description.projects.len(), 1);
    let demo = &description.projects[0];
    assert_eq!(demo.name, "demo");
    assert!(demo.enabled);
    assert_eq!(demo.pin, "0123456789abcdef0123456789abcdef01234567");
    assert_eq!(demo.driver, "claude");
    assert_eq!(demo.issue_tracker.name, "github");
    assert_eq!(demo.issue_tracker.scope, "example/demo");
    assert_eq!(demo.issue_tracker.route, "");
    assert!(demo.has_pull_requests);

    let launch = demo.launch_project();
    assert_eq!(launch.name, "demo");
    assert_eq!(
        launch.launcher,
        Path::new("/nix/store/00000000000000000000000000000000-spindrift/bin/spindrift")
    );
    assert_eq!(
        launch.runtime_bin,
        Path::new("/nix/store/00000000000000000000000000000000-katabatic-program-bwrap/bin")
    );
    assert_eq!(
        launch.helper_bins,
        [
            Path::new("/nix/store/00000000000000000000000000000000-katabatic-program-pasta/bin"),
            Path::new("/nix/store/00000000000000000000000000000000-katabatic-program-sh/bin")
        ]
    );
    assert_eq!(
        launch.credentials,
        [
            vec!["CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_API_KEY"],
            vec!["GH_TOKEN"]
        ]
    );

    // `VERSION` stands in for katabatic's own version, which the fixture check masks;
    // the reader does not parse it.
    let host = description.launch_host(PathBuf::from("/state"));
    assert_eq!(
        host.katabatic_bins,
        [Path::new(
            "/nix/store/00000000000000000000000000000000-katabatic-VERSION/bin"
        )]
    );
    assert_eq!(
        host.secrets_file.as_deref(),
        Some(Path::new("/run/secrets/katabatic.env"))
    );
}

#[test]
fn reading_the_fixture_hands_out_the_project_weight_cap_and_model_account() {
    let description = description::read(&fixture()).unwrap();

    let demo = &description.projects[0];
    assert_eq!(demo.weight, 3);
    assert_eq!(demo.cap, Some(2));
    assert_eq!(demo.model_acct.as_deref(), Some("team-b"));
}

#[test]
fn reading_the_fixture_hands_out_the_project_probe_idle_ceiling() {
    let description = description::read(&fixture()).unwrap();

    assert_eq!(
        description.projects[0].probe_idle_ceiling,
        Some(Duration::from_secs(900))
    );
}

#[test]
fn reading_the_fixture_hands_out_the_awake_windows_and_the_time_zone() {
    let description = description::read(&fixture()).unwrap();
    let at = |hour, minute| description::TimeOfDay { hour, minute };

    assert_eq!(description.time_zone.as_deref(), Some("Europe/London"));
    assert_eq!(
        description.time_zone_file.as_deref(),
        Some(Path::new(
            "/nix/store/00000000000000000000000000000000-tzdata-VERSION/share/zoneinfo/Europe/London"
        ))
    );
    assert_eq!(
        description.awake_window,
        vec![description::Span {
            start: at(22, 0),
            end: at(6, 0),
            days: Some(vec![description::Weekday::Sat]),
        }]
    );
    assert_eq!(
        description.projects[0].awake_window,
        vec![
            description::Span {
                start: at(9, 0),
                end: at(17, 30),
                days: Some(vec![description::Weekday::Mon, description::Weekday::Fri]),
            },
            description::Span {
                start: at(23, 0),
                end: at(2, 0),
                days: None,
            },
        ]
    );
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "katabatic-{label}-{}-{}-{nanos}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn stand_in() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let path = exe
        .parent()
        .and_then(Path::parent)
        .unwrap()
        .join("examples")
        .join("stand_in");
    assert!(
        path.is_file(),
        "stand-in launcher missing at {}; build it with `cargo build --examples` (plain `cargo test` does this)",
        path.display()
    );
    path
}

/// The fixture with the stand-in as its launcher and a Project Secrets file that exists, written
/// under `root` and read back.
fn stand_in_description(root: &Path) -> description::Description {
    let mut text: Value = serde_json::from_slice(&fs::read(fixture()).unwrap()).unwrap();
    text["projects"]["demo"]["launcher"] = stand_in().to_str().unwrap().into();
    let own = root.join("demo.env");
    fs::write(&own, "GH_TOKEN=own\n").unwrap();
    fs::set_permissions(&own, fs::Permissions::from_mode(0o600)).unwrap();
    text["projects"]["demo"]["secretsFile"] = own.to_str().unwrap().into();
    let build = root.join("build");
    fs::create_dir_all(&build).unwrap();
    let path = build.join("description.json");
    fs::write(&path, serde_json::to_vec(&text).unwrap()).unwrap();
    description::read(&path).unwrap()
}

#[test]
fn a_probe_from_what_the_reader_hands_out_has_no_nix_program_on_its_search_path() {
    let root = unique_dir("description-probe");
    let description = stand_in_description(&root);
    let mut host = description.launch_host(root.join("state"));
    let secrets = root.join("secrets");
    fs::write(&secrets, "ANTHROPIC_API_KEY=a\nGH_TOKEN=d\n").unwrap();
    fs::set_permissions(&secrets, fs::Permissions::from_mode(0o600)).unwrap();
    host.secrets_file = Some(secrets);
    let record = root.join("record.json");
    host.extra_vars
        .insert("STAND_IN_RECORD".into(), record.display().to_string());
    host.extra_vars.insert(
        "STAND_IN_STDOUT".into(),
        r#"{"v":1,"kinds":{"work":{"ready":0},"research":{"ready":0},"recover":{"ready":0}},"error":null}"#.into(),
    );
    let probed = description.projects[0].launch_project();
    let (tx, rx) = mpsc::channel();
    errand::Errands::default()
        .start(
            demand::AskForDemand,
            &host,
            &probed,
            Duration::from_secs(30),
            launch::read_credentials(&host, &probed),
            tx,
        )
        .unwrap();
    while let demand::Reading::StateDirectory { .. } =
        rx.recv_timeout(Duration::from_secs(10)).unwrap()
    {}
    let record: Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();

    let path = record["env"]["PATH"].as_str().unwrap();
    let nix_dir = description.nix_program.parent().unwrap();
    assert!(!path.contains(nix_dir.to_str().unwrap()), "{path}");
}

#[test]
fn the_stand_in_launcher_starts_from_what_the_reader_hands_out() {
    let root = unique_dir("description-start");
    let description = stand_in_description(&root);
    let mut host = description.launch_host(root.join("state"));
    let project = description.projects[0].launch_project();
    // Secrets files are the operator's to supply; the Project declares three names in two rules.
    let secrets = root.join("secrets");
    fs::write(
        &secrets,
        "ANTHROPIC_API_KEY=a\nCLAUDE_CODE_OAUTH_TOKEN=b\nFORGEJO_TOKEN=c\nGH_TOKEN=d\nUNDECLARED=e\n",
    )
    .unwrap();
    fs::set_permissions(&secrets, fs::Permissions::from_mode(0o600)).unwrap();
    host.secrets_file = Some(secrets);
    let record = root.join("record.json");
    let (tx, rx) = mpsc::channel();
    launch::start(
        &host,
        &project,
        launch::Run {
            args: vec![],
            time_limit: Duration::from_secs(30),
            output: None,
            env: BTreeMap::from([("STAND_IN_RECORD".to_owned(), record.display().to_string())]),
            report_pipe: None,
        },
        launch::read_credentials(&host, &project),
        tx,
    )
    .unwrap();
    let report = loop {
        match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            launch::Report::StateDirectory { .. } => {}
            report => break report,
        }
    };
    let record: Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();

    assert_eq!(
        report,
        launch::Report::Exited {
            project: "demo".into(),
            code: Some(0),
            signal: None
        }
    );
    let cwd = fs::canonicalize(record["cwd"].as_str().unwrap()).unwrap();
    assert_eq!(
        cwd,
        fs::canonicalize(state_root::project_dir(&host.state_root, "demo")).unwrap()
    );
    let path = record["env"]["PATH"].as_str().unwrap();
    assert_eq!(record["env"]["GH_TOKEN"], "own");
    assert_eq!(record["env"]["TZ"], "UTC");
    assert!(record["env"].get("UNDECLARED").is_none());
    assert!(record["env"].get("FORGEJO_TOKEN").is_none());
    let nix_dir = description.nix_program.parent().unwrap();
    assert!(!path.contains(nix_dir.to_str().unwrap()), "{path}");
    assert_eq!(
        path,
        "/nix/store/00000000000000000000000000000000-katabatic-program-bwrap/bin:\
         /nix/store/00000000000000000000000000000000-katabatic-program-pasta/bin:\
         /nix/store/00000000000000000000000000000000-katabatic-program-sh/bin:\
         /nix/store/00000000000000000000000000000000-katabatic-VERSION/bin"
    );
}

/// Reads `text` as a build's description; returns the build directory and the refusal.
fn refused(label: &str, text: &str) -> (PathBuf, String) {
    let build = unique_dir(label);
    let path = build.join("description.json");
    fs::write(&path, text).unwrap();
    let message = description::read(&path).unwrap_err().to_string();
    (build, message)
}

fn fixture_with(change: impl FnOnce(&mut Value)) -> String {
    let mut text: Value = serde_json::from_slice(&fs::read(fixture()).unwrap()).unwrap();
    change(&mut text);
    text.to_string()
}

#[test]
fn a_relative_launcher_is_refused_naming_the_build_and_the_project() {
    let text = fixture_with(|d| d["projects"]["demo"]["launcher"] = "bin/launcher".into());
    let (build, message) = refused("relative-launcher", &text);

    assert!(message.contains(&build.display().to_string()), "{message}");
    assert!(message.contains("demo"), "{message}");
    assert!(
        message.contains("launcher must be an absolute path"),
        "{message}"
    );
}

#[test]
fn a_credential_name_launch_would_refuse_is_refused_naming_it() {
    for bad in ["PATH", "has=equals", "", "1LEADING_DIGIT", "with space"] {
        let text = fixture_with(|d| {
            d["projects"]["demo"]["credentials"] = serde_json::json!([{ "anyOf": [bad] }])
        });
        let (build, message) = refused("bad-credential", &text);

        assert!(message.contains(&build.display().to_string()), "{message}");
        assert!(message.contains("demo"), "{message}");
        assert!(
            message.contains(&format!("credential name {bad:?}")),
            "{message}"
        );
    }
}

#[test]
fn an_optional_credential_name_launch_would_refuse_is_refused_naming_it() {
    for bad in ["PATH", "has=equals", "", "1LEADING_DIGIT", "with space"] {
        let text = fixture_with(|d| {
            d["projects"]["demo"]["optionalCredentials"] = serde_json::json!([bad])
        });
        let (build, message) = refused("bad-optional-credential", &text);

        assert!(message.contains(&build.display().to_string()), "{message}");
        assert!(message.contains("demo"), "{message}");
        assert!(
            message.contains(&format!("credential name {bad:?}")),
            "{message}"
        );
    }
}

#[test]
fn a_program_launch_could_not_put_on_the_path_is_refused_naming_it() {
    for (field, bad) in [
        ("runtimeProgram", serde_json::json!("bin/bwrap")),
        ("runtimeProgram", serde_json::json!("/")),
        ("runtimeProgram", serde_json::json!("/opt/a:b/bwrap")),
        (
            "helperPrograms",
            serde_json::json!(["/ok/bin/pasta", "pasta"]),
        ),
        ("helperPrograms", serde_json::json!(["/"])),
    ] {
        let text = fixture_with(|d| d["projects"]["demo"][field] = bad.clone());
        let (build, message) = refused("bad-program", &text);

        assert!(message.contains(&build.display().to_string()), "{message}");
        assert!(message.contains("demo"), "{message}");
        assert!(message.contains(field), "{field} {bad}: {message}");
    }
}

#[test]
fn a_project_name_that_is_not_a_single_path_component_is_refused() {
    for bad in ["", ".", "..", "a/b"] {
        let text = fixture_with(|d| {
            let demo = d["projects"]["demo"].take();
            d["projects"] = serde_json::json!({ bad: demo });
        });
        let (build, message) = refused("bad-name", &text);

        assert!(message.contains(&build.display().to_string()), "{message}");
        assert!(message.contains(&format!("{bad:?}")), "{message}");
        assert!(message.contains("single safe path component"), "{message}");
    }
}

#[test]
fn a_missing_description_is_refused_naming_the_build() {
    let build = unique_dir("missing");
    let message = description::read(&build.join("description.json"))
        .unwrap_err()
        .to_string();

    assert!(message.contains(&build.display().to_string()), "{message}");
    assert!(message.contains("No such file"), "{message}");
}

#[test]
fn text_that_is_not_json_is_refused_with_its_position() {
    let (build, message) = refused("not-json", "{\n  \"host\": nope\n}");

    assert!(message.contains(&build.display().to_string()), "{message}");
    assert!(message.contains("line 2"), "{message}");
}

#[test]
fn an_unknown_field_is_refused_naming_it() {
    for place in [
        &[][..],
        &["host"],
        &["projects", "demo"],
        &["projects", "demo", "issueTracker"],
    ] {
        let text = fixture_with(|d| {
            let at = place.iter().fold(d, |v, key| &mut v[*key]);
            at["surprise"] = true.into();
        });
        let (build, message) = refused("unknown-field", &text);

        assert!(message.contains(&build.display().to_string()), "{message}");
        assert!(
            message.contains("unknown field `surprise`"),
            "{place:?}: {message}"
        );
    }
}

#[test]
fn a_missing_field_is_refused_naming_it() {
    for (place, field) in [
        (&["host"][..], "pool"),
        (&["host"], "programLocations"),
        (&["projects", "demo"], "programLocations"),
        (&["projects", "demo"], "launcher"),
        (&["projects", "demo"], "credentials"),
        (&["projects", "demo"], "consumerSpindriftVersion"),
        (&["projects", "demo"], "probeIdleCeiling"),
        (&["projects", "demo"], "awakeWindow"),
        (&["projects", "demo"], "cap"),
        (&["projects", "demo"], "requiresCgroupDelegation"),
        (&["projects", "demo"], "modelAccount"),
        (&["host"], "awakeWindow"),
        (&["host"], "timeZone"),
        (&[], "spindriftVersion"),
    ] {
        let text = fixture_with(|d| {
            let at = place.iter().fold(d, |v, key| &mut v[*key]);
            at.as_object_mut().unwrap().remove(field);
        });
        let (build, message) = refused("missing-field", &text);

        assert!(message.contains(&build.display().to_string()), "{message}");
        assert!(
            message.contains(&format!("missing field `{field}`")),
            "{place:?}: {message}"
        );
    }
}

#[test]
fn a_description_without_a_revision_hands_out_none() {
    let build = unique_dir("no-revision");
    let path = build.join("description.json");
    fs::write(
        &path,
        fixture_with(|d| {
            d.as_object_mut().unwrap().remove("revision");
        }),
    )
    .unwrap();

    assert_eq!(description::read(&path).unwrap().revision, None);
}

#[test]
fn the_launch_host_carries_the_git_configuration_the_description_names() {
    let description = description::read(&fixture()).unwrap();

    assert_eq!(
        description.launch_host(PathBuf::from("/state")).git_config,
        Path::new("/nix/store/00000000000000000000000000000000-katabatic-gitconfig")
    );
}

#[test]
fn the_launch_host_carries_the_secret_command_programs_the_description_names() {
    let text = fixture_with(|d| {
        d["host"]["secretCommandPrograms"] =
            serde_json::json!(["/nix/store/aaa-jq/bin", "/nix/store/bbb-pass/bin"]);
    });
    let build = unique_dir("secret-command-programs");
    let path = build.join("description.json");
    fs::write(&path, text).unwrap();
    let description = description::read(&path).unwrap();

    assert_eq!(
        description
            .launch_host(PathBuf::from("/state"))
            .secret_command_bins,
        [
            Path::new("/nix/store/aaa-jq/bin"),
            Path::new("/nix/store/bbb-pass/bin")
        ]
    );
}

#[test]
fn the_launch_host_carries_the_extra_variables_the_description_names() {
    let description = description::read(&fixture()).unwrap();

    assert_eq!(
        description.launch_host(PathBuf::from("/state")).extra_vars,
        BTreeMap::from([
            (
                "HTTPS_PROXY".to_owned(),
                "http://proxy.internal:3128".to_owned()
            ),
            ("TZ".to_owned(), "UTC".to_owned()),
        ])
    );
}

#[test]
fn the_launch_project_carries_the_secrets_file_the_description_names() {
    let description = description::read(&fixture()).unwrap();

    assert_eq!(
        description.projects[0]
            .launch_project()
            .secrets_file
            .as_deref(),
        Some(Path::new("/srv/secrets/demo.env"))
    );
}

#[test]
fn the_launch_project_carries_the_optional_credential_names() {
    let text = fixture_with(|d| {
        d["projects"]["demo"]["optionalCredentials"] =
            serde_json::json!(["PI_SETTINGS_CONTENT", "PI_MODELS_CONTENT"])
    });
    let build = unique_dir("optional-credentials");
    let path = build.join("description.json");
    fs::write(&path, text).unwrap();
    let description = description::read(&path).unwrap();

    assert_eq!(
        description.projects[0].launch_project().optional,
        vec!["PI_SETTINGS_CONTENT", "PI_MODELS_CONTENT"]
    );
}

#[test]
fn the_project_hands_out_the_consumer_settings_katabatic_ignores() {
    let description = description::read(&fixture()).unwrap();

    assert_eq!(
        description.projects[0].ignored_settings,
        vec![
            description::IgnoredSetting {
                setting: "defaults.butlerChores".to_owned(),
                not_run: true,
            },
            description::IgnoredSetting {
                setting: "runtime".to_owned(),
                not_run: false,
            },
        ]
    );
}

#[test]
fn a_description_without_a_secrets_file_hands_out_none() {
    let build = unique_dir("no-secrets-file");
    let path = build.join("description.json");
    fs::write(
        &path,
        fixture_with(|d| {
            d["host"].as_object_mut().unwrap().remove("secretsFile");
        }),
    )
    .unwrap();

    let description = description::read(&path).unwrap();
    assert_eq!(description.secrets_file, None);
    assert_eq!(
        description
            .launch_host(PathBuf::from("/state"))
            .secrets_file,
        None
    );
}

#[test]
fn a_relative_secrets_file_is_refused_naming_the_build_and_the_setting() {
    let text = fixture_with(|d| d["host"]["secretsFile"] = "secrets/katabatic.env".into());
    let (build, message) = refused("relative-secrets-file", &text);

    assert!(message.contains(&build.display().to_string()), "{message}");
    assert!(
        message.contains("secretsFile must be an absolute path"),
        "{message}"
    );
}

#[test]
fn a_relative_secret_command_program_is_refused_naming_the_key() {
    let text = fixture_with(|d| {
        d["host"]["secretCommandPrograms"] = serde_json::json!(["/nix/store/aaa-jq/bin", "jq/bin"]);
    });
    let (build, message) = refused("relative-secret-command-program", &text);

    assert!(message.contains(&build.display().to_string()), "{message}");
    assert!(message.contains("secretCommandPrograms"), "{message}");
    assert!(message.contains("\"jq/bin\""), "{message}");
    assert!(message.contains("absolute"), "{message}");
}

#[test]
fn a_secret_command_program_with_a_colon_is_refused_naming_the_key() {
    let text = fixture_with(|d| {
        d["host"]["secretCommandPrograms"] = serde_json::json!(["/opt/a:b/bin"]);
    });
    let (build, message) = refused("colon-secret-command-program", &text);

    assert!(message.contains(&build.display().to_string()), "{message}");
    assert!(message.contains("secretCommandPrograms"), "{message}");
    assert!(message.contains("\"/opt/a:b/bin\""), "{message}");
}

#[test]
fn a_description_without_secret_command_programs_is_refused_naming_the_field() {
    let text = fixture_with(|d| {
        d["host"]
            .as_object_mut()
            .unwrap()
            .remove("secretCommandPrograms");
    });
    let (build, message) = refused("no-secret-command-programs", &text);

    assert!(message.contains(&build.display().to_string()), "{message}");
    assert!(
        message.contains("missing field `secretCommandPrograms`"),
        "{message}"
    );
}

#[test]
fn a_katabatic_program_launch_could_not_put_on_the_path_is_refused_naming_it() {
    for bad in ["bin/katabatic", "/", "/opt/a:b/katabatic"] {
        let text = fixture_with(|d| d["katabatic"] = bad.into());
        let (build, message) = refused("bad-katabatic", &text);

        let prefix = format!(
            "cannot read the description of the build at {}: ",
            build.display()
        );
        let reason = message
            .strip_prefix(&prefix)
            .unwrap_or_else(|| panic!("{message}"));
        assert_eq!(
            reason,
            format!(
                "katabatic {bad:?} is not an absolute path to a file in a directory without ':'"
            ),
        );
    }
}

#[test]
fn an_unreadable_bare_filename_names_the_current_directory_as_the_build() {
    let path = unique_dir("bare").file_name().unwrap().to_owned();
    let message = description::read(Path::new(&path)).unwrap_err().to_string();

    assert!(
        message.starts_with("cannot read the description of the build at .: "),
        "{message}"
    );
}

#[test]
fn a_credential_rule_with_no_alternatives_is_refused_naming_it() {
    let text = fixture_with(|d| {
        d["projects"]["demo"]["credentials"] = serde_json::json!([{ "anyOf": [] }])
    });
    let (build, message) = refused("empty-rule", &text);

    assert!(message.contains(&build.display().to_string()), "{message}");
    assert!(message.contains("demo"), "{message}");
    assert!(
        message.contains("credential rule with no alternatives"),
        "{message}"
    );
}

#[test]
fn a_description_without_a_git_config_is_refused_naming_the_build_and_the_key() {
    let text = fixture_with(|d| {
        d["host"].as_object_mut().unwrap().remove("gitConfig");
    });
    let (build, message) = refused("no-git-config", &text);

    assert!(message.contains(&build.display().to_string()), "{message}");
    assert!(message.contains("gitConfig"), "{message}");
}

#[test]
fn a_relative_git_config_is_refused_naming_the_build_and_the_setting() {
    let text = fixture_with(|d| d["host"]["gitConfig"] = "gitconfig".into());
    let (build, message) = refused("relative-git-config", &text);

    assert!(message.contains(&build.display().to_string()), "{message}");
    assert!(
        message.contains("gitConfig must be an absolute path"),
        "{message}"
    );
}

#[test]
fn reading_the_fixture_hands_out_the_nix_program() {
    let description = description::read(&fixture()).unwrap();

    assert_eq!(
        description.nix_program,
        Path::new("/nix/store/00000000000000000000000000000000-katabatic-program-nix/bin/nix")
    );
}

#[test]
fn a_nix_program_launch_could_not_put_on_the_path_is_refused_naming_it() {
    for bad in ["bin/nix", "/", "/opt/a:b/nix"] {
        let text = fixture_with(|d| d["host"]["nixProgram"] = bad.into());
        let (build, message) = refused("bad-nix-program", &text);

        assert!(message.contains(&build.display().to_string()), "{message}");
        assert!(message.contains("nixProgram"), "{bad}: {message}");
    }
}

#[test]
fn a_description_without_a_nix_program_is_refused_naming_it() {
    let text = fixture_with(|d| {
        d["host"].as_object_mut().unwrap().remove("nixProgram");
    });
    let (_, message) = refused("no-nix-program", &text);

    assert!(message.contains("nixProgram"), "{message}");
}

#[test]
fn a_disabled_project_is_accepted_and_handed_out_to_nobody() {
    let text = fixture_with(|d| d["projects"]["off"] = serde_json::json!({ "enabled": false }));
    let build = unique_dir("disabled-project");
    let path = build.join("description.json");
    fs::write(&path, text).unwrap();

    let description = description::read(&path).unwrap();

    let names: Vec<_> = description.projects.iter().map(|p| &p.name[..]).collect();
    assert_eq!(names, ["demo"]);
    assert_eq!(description.disabled, ["off"]);
}

#[test]
fn a_disabled_project_with_other_fields_is_refused_naming_the_field() {
    let text = fixture_with(|d| {
        d["projects"]["off"] = serde_json::json!({ "enabled": false, "pin": "abc" })
    });
    let (build, message) = refused("disabled-with-fields", &text);

    assert!(message.contains(&build.display().to_string()), "{message}");
    assert!(message.contains("unknown field `pin`"), "{message}");
}

#[test]
fn a_disabled_project_still_needs_a_usable_name() {
    let text = fixture_with(|d| d["projects"]["a/b"] = serde_json::json!({ "enabled": false }));
    let (_, message) = refused("disabled-bad-name", &text);

    assert!(message.contains("a/b"), "{message}");
}

#[test]
fn a_relative_project_secrets_file_is_refused_naming_the_build_and_the_project() {
    let text = fixture_with(|d| d["projects"]["demo"]["secretsFile"] = "demo.env".into());
    let (build, message) = refused("relative-project-secrets-file", &text);

    assert!(message.contains(&build.display().to_string()), "{message}");
    assert!(message.contains("project \"demo\""), "{message}");
    assert!(
        message.contains("secretsFile must be an absolute path"),
        "{message}"
    );
}

#[test]
fn an_extra_variable_name_launch_would_refuse_is_refused_naming_it() {
    for bad in ["LANG", "PATH", "has=equals", ""] {
        let text = fixture_with(|d| d["host"]["extraVars"][bad] = "x".into());
        let (build, message) = refused("bad-extra-var-name", &text);

        assert!(message.contains(&build.display().to_string()), "{message}");
        assert!(
            message.contains(&format!("extraVars name {bad:?}")),
            "{message}"
        );
    }
}

#[test]
fn an_extra_variable_value_with_nul_is_refused_naming_the_variable() {
    let text = fixture_with(|d| d["host"]["extraVars"]["TZ"] = "UT\0C".into());
    let (build, message) = refused("nul-extra-var-value", &text);

    assert!(message.contains(&build.display().to_string()), "{message}");
    assert!(message.contains("extraVars"), "{message}");
    assert!(message.contains("\"TZ\""), "{message}");
    assert!(message.contains("NUL"), "{message}");
}

#[test]
fn a_description_without_extra_vars_is_refused_naming_the_field() {
    let text = fixture_with(|d| {
        d["host"].as_object_mut().unwrap().remove("extraVars");
    });
    let (build, message) = refused("no-extra-vars", &text);

    assert!(message.contains(&build.display().to_string()), "{message}");
    assert!(message.contains("missing field `extraVars`"), "{message}");
}

#[test]
fn a_project_without_a_secrets_file_hands_out_none() {
    let build = unique_dir("no-project-secrets-file");
    let path = build.join("description.json");
    fs::write(
        &path,
        fixture_with(|d| {
            d["projects"]["demo"]
                .as_object_mut()
                .unwrap()
                .remove("secretsFile");
        }),
    )
    .unwrap();

    let description = description::read(&path).unwrap();
    assert_eq!(description.projects[0].launch_project().secrets_file, None);
}

#[test]
fn a_removal_setting_is_an_age_only_when_enabled() {
    let build = unique_dir("removal-enabled");
    let path = build.join("description.json");
    fs::write(
        &path,
        fixture_with(|d| {
            d["host"]["eventsRemoval"] = serde_json::json!({ "enable": true, "days": 120 });
            d["host"]["logRemoval"]["enable"] = false.into();
        }),
    )
    .unwrap();
    let host = description::read(&path).unwrap().host_settings;

    assert_eq!(
        host.events_removal_age,
        Some(Duration::from_secs(120 * 86_400))
    );
    assert_eq!(host.log_removal_age, None);
}

#[test]
fn a_children_removal_setting_is_an_age_only_when_enabled() {
    let build = unique_dir("children-removal");
    let path = build.join("description.json");
    fs::write(
        &path,
        fixture_with(|d| {
            d["host"]["childrenRemoval"] = serde_json::json!({ "enable": true, "days": 90 });
        }),
    )
    .unwrap();
    let host = description::read(&path).unwrap().host_settings;
    assert_eq!(
        host.children_removal_age,
        Some(Duration::from_secs(90 * 86_400))
    );

    fs::write(
        &path,
        fixture_with(|d| d["host"]["childrenRemoval"]["enable"] = false.into()),
    )
    .unwrap();
    let host = description::read(&path).unwrap().host_settings;
    assert_eq!(host.children_removal_age, None);
}

#[test]
fn a_description_without_a_removal_setting_is_refused_naming_it() {
    for field in ["logRemoval", "eventsRemoval", "childrenRemoval"] {
        let text = fixture_with(|d| {
            d["host"].as_object_mut().unwrap().remove(field);
        });
        let (_, message) = refused("no-removal", &text);

        assert!(
            message.contains(&format!("missing field `{field}`")),
            "{message}"
        );
    }
}

#[test]
fn a_malformed_time_of_day_is_refused_naming_it() {
    for bad in [
        "24:00", "7:00", "12:60", "noon", "12:5", "+1:00", "12:00:00", "",
    ] {
        let host = fixture_with(|d| d["host"]["awakeWindow"][0]["start"] = bad.into());
        let project = fixture_with(|d| d["projects"]["demo"]["awakeWindow"][1]["end"] = bad.into());
        for (label, text) in [("host", host), ("project", project)] {
            let (build, message) = refused("malformed-time-of-day", &text);

            assert!(message.contains(&build.display().to_string()), "{message}");
            assert!(
                message.contains(&format!("time of day {bad:?} is not HH:MM")),
                "{label} {bad:?}: {message}"
            );
        }
    }
}

fn locations_fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/description-locations.json")
}

#[test]
fn reading_a_description_with_locations_hands_them_out_keyed_by_their_entry() {
    let description = description::read(&locations_fixture()).unwrap();

    let store = "/nix/store/00000000000000000000000000000000-katabatic-program";
    assert_eq!(
        description.projects[0].program_locations,
        BTreeMap::from([
            (
                PathBuf::from(format!("{store}-bwrap/bin/bwrap")),
                PathBuf::from("/nonexistent-host/bwrap-bin/bwrap")
            ),
            (
                PathBuf::from(format!("{store}-newuidmap/bin/newuidmap")),
                PathBuf::from("/nonexistent-host/usr/bin/newuidmap")
            ),
        ])
    );
    assert_eq!(
        description.nix_program_location.as_deref(),
        Some(Path::new("/nonexistent-host/nix-bin/nix"))
    );
}

#[test]
fn reading_the_plain_fixture_hands_out_no_locations() {
    let description = description::read(&fixture()).unwrap();

    assert!(description.projects[0].program_locations.is_empty());
    assert_eq!(description.nix_program_location, None);
}

fn locations_fixture_with(change: impl FnOnce(&mut Value)) -> String {
    let mut text: Value = serde_json::from_slice(&fs::read(locations_fixture()).unwrap()).unwrap();
    change(&mut text);
    text.to_string()
}

#[test]
fn a_relative_location_is_refused_naming_the_field() {
    let bwrap = "/nix/store/00000000000000000000000000000000-katabatic-program-bwrap/bin/bwrap";
    let nix = "/nix/store/00000000000000000000000000000000-katabatic-program-nix/bin/nix";
    for (section, entry) in [("project", bwrap), ("host", nix)] {
        let text = locations_fixture_with(|d| {
            let locations = match section {
                "project" => &mut d["projects"]["demo"]["programLocations"],
                _ => &mut d["host"]["programLocations"],
            };
            locations[entry] = "usr/bin/tool".into();
        });
        let (build, message) = refused("relative-location", &text);

        assert!(message.contains(&build.display().to_string()), "{message}");
        assert!(message.contains("programLocations"), "{section}: {message}");
        assert!(message.contains("usr/bin/tool"), "{section}: {message}");
    }
}

#[test]
fn a_weekday_that_is_not_one_of_the_seven_is_refused_naming_it() {
    let text = fixture_with(|d| d["host"]["awakeWindow"][0]["days"] = ["monday"].into());
    let (_, message) = refused("malformed-weekday", &text);

    assert!(message.contains("monday"), "{message}");
}

#[test]
fn a_project_without_the_pull_request_fact_is_refused_naming_the_project() {
    let text = fixture_with(|d| {
        d["projects"]["demo"]
            .as_object_mut()
            .unwrap()
            .remove("hasPullRequests");
    });
    let (build, message) = refused("no-pull-requests", &text);

    assert!(message.contains(&build.display().to_string()), "{message}");
    assert!(message.contains("\"demo\""), "{message}");
    assert!(message.contains("hasPullRequests"), "{message}");
}

#[test]
fn a_project_with_a_non_boolean_pull_request_fact_is_refused_naming_the_project() {
    let text = fixture_with(|d| {
        d["projects"]["demo"]["hasPullRequests"] = Value::from("yes");
    });
    let (build, message) = refused("non-boolean-pull-requests", &text);

    assert!(message.contains(&build.display().to_string()), "{message}");
    assert!(message.contains("\"demo\""), "{message}");
}

#[test]
fn a_location_keyed_by_no_search_path_entry_is_refused_naming_the_field() {
    for section in ["project", "host"] {
        let text = locations_fixture_with(|d| {
            let locations = match section {
                "project" => &mut d["projects"]["demo"]["programLocations"],
                _ => &mut d["host"]["programLocations"],
            };
            locations["/nix/store/not-an-entry/bin/other"] = "/usr/bin/other".into();
        });
        let (build, message) = refused("stray-location", &text);

        assert!(message.contains(&build.display().to_string()), "{message}");
        assert!(message.contains("programLocations"), "{section}: {message}");
        assert!(
            message.contains("/nix/store/not-an-entry/bin/other"),
            "{section}: {message}"
        );
    }
}

#[test]
fn the_project_hands_out_whether_it_requires_cgroup_delegation() {
    let description = description::read(&fixture()).unwrap();
    assert!(!description.projects[0].requires_cgroup_delegation);

    let build = unique_dir("requires-cgroup-delegation");
    let path = build.join("description.json");
    fs::write(
        &path,
        fixture_with(|d| d["projects"]["demo"]["requiresCgroupDelegation"] = Value::Bool(true)),
    )
    .unwrap();
    let description = description::read(&path).unwrap();
    assert!(description.projects[0].requires_cgroup_delegation);
}

#[test]
fn a_dashboard_look_the_description_names_is_handed_out_as_written() {
    let build = unique_dir("dashboard-look");
    let path = build.join("description.json");
    fs::write(
        &path,
        fixture_with(|d| {
            d["host"]["dashboard"]["look"] = Value::from("nord");
        }),
    )
    .unwrap();

    assert_eq!(
        description::read(&path).unwrap().dashboard_look.as_deref(),
        Some("nord")
    );
}

#[test]
fn a_description_without_a_dashboard_look_hands_out_none() {
    let build = unique_dir("no-dashboard-look");
    let path = build.join("description.json");
    fs::write(
        &path,
        fixture_with(|d| {
            d["host"]["dashboard"]
                .as_object_mut()
                .unwrap()
                .remove("look");
        }),
    )
    .unwrap();

    assert_eq!(description::read(&path).unwrap().dashboard_look, None);
}

#[test]
fn the_fixture_hands_out_the_dashboard_actions_settings() {
    let description = description::read(&fixture()).unwrap();

    assert!(description.dashboard_actions_enable);
    assert!(description.dashboard_actions_behind_authenticating_proxy);
}
