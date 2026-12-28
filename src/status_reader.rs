//! The reading of the status file, which the Dashboard uses. It names only the fields it
//! shows and ignores the rest, so a writer that adds a field does not break it; it does not
//! use the writer's types (only the file's name), so the file stays the only contract between
//! them.

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use serde::Deserialize;
use serde_json::Value;

/// The status file marker this reader was built for, kept apart from the writer's so a bump
/// there cannot pass as understood here.
const SCHEMA: u64 = 1;

/// Also what an absent marker earns: a file with none is not one this Dashboard understands.
const NOT_BUILT_FOR: &str = "It carries a marker this Dashboard was not built for.";

pub enum Reading {
    /// Katabatic may never have run against this State root.
    Absent,
    Unreadable(String),
    /// The file as written, with why it is not interpreted.
    Raw {
        text: String,
        why: String,
    },
    Decoded(Box<Status>),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    /// RFC 3339 time the file was written; kept as text so an unreadable one can still be shown.
    #[serde(default)]
    pub at: Option<String>,
    #[serde(default)]
    pub katabatic: Katabatic,
    pub pool: Pool,
    #[serde(default)]
    pub children: Vec<Child>,
    #[serde(default)]
    pub leftovers: Vec<Leftover>,
    #[serde(default)]
    pub projects: Vec<Project>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Katabatic {
    /// `None` when log removal is disabled.
    #[serde(default)]
    pub log_removal: Option<LogRemoval>,
}

impl Katabatic {
    /// How many days a log is kept, or `None` when the status file names no removal.
    pub fn removal_days(&self) -> Option<u64> {
        self.log_removal.as_ref().map(|removal| removal.days)
    }
}

#[derive(Deserialize)]
pub struct LogRemoval {
    pub days: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pool {
    pub size: u64,
    #[serde(default)]
    pub slots: Vec<Slot>,
}

#[derive(Deserialize)]
pub struct Slot {
    pub slot: u64,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub project: Option<String>,
}

/// A Child left by a dead Katabatic; it holds its Slot until its process is gone.
#[derive(Deserialize)]
pub struct Leftover {
    pub slot: u64,
    #[serde(default)]
    pub child: Option<u64>,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub issue: Option<String>,
}

#[derive(Deserialize)]
pub struct Child {
    /// Child ids restart, so a Slot is matched to its Child by this, not by id.
    #[serde(default)]
    pub slot: Option<u64>,
    #[serde(default)]
    pub child: Option<u64>,
    #[serde(default)]
    pub project: Option<String>,
    /// RFC 3339 time the Child started, as the status file wrote it.
    #[serde(default)]
    pub started: Option<String>,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub issue: Option<String>,
    #[serde(default)]
    pub waiting: Option<Waiting>,
}

/// Present while the Child waits out a usage limit.
#[derive(Deserialize)]
pub struct Waiting {
    /// `None` when the limit reported no reset.
    #[serde(default)]
    pub reset: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub name: String,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub asleep: bool,
    /// A cause this reader does not know reads as `HoldCause::Unknown`, not an error.
    #[serde(default)]
    pub held: Vec<HoldCause>,
    #[serde(default)]
    pub probe_failed: bool,
    #[serde(default)]
    pub probe_interval_seconds: Option<u64>,
    #[serde(default)]
    pub sweep_failing: bool,
    #[serde(default)]
    pub last_sweep: Option<LastSweep>,
    #[serde(default)]
    pub backing_off: Option<BackingOff>,
    /// `None` unless the Project is Paused.
    #[serde(default)]
    pub pause: Option<Pause>,
    #[serde(default)]
    pub running: u64,
    #[serde(default)]
    pub older_build_children: Vec<OlderBuildChild>,
    #[serde(default)]
    pub demand: BTreeMap<String, Demand>,
    #[serde(default)]
    pub external_blockers: Vec<ExternalBlocker>,
    #[serde(default)]
    pub held_on_route: u64,
    #[serde(default)]
    pub pin: Option<String>,
    #[serde(default)]
    pub spindrift_version: Option<String>,
    /// `None` while the writer holds no Weight for the Project, as when it is disabled.
    #[serde(default)]
    pub weight: Option<u64>,
    /// `None` when the Project has no Cap or is disabled.
    #[serde(default)]
    pub cap: Option<u64>,
    /// `None` when the Project is disabled, so no Tracker is known.
    #[serde(default)]
    pub tracker: Option<Tracker>,
    /// `None` when the Project is disabled, or the file predates the field; empty when the
    /// Project has no window of its own.
    #[serde(default)]
    pub awake_window: Option<Vec<Span>>,
}

/// Why a Project is Held, read from the status file by its own wire names. A cause this reader
/// does not know, or an entry that does not fit one, is `Unknown` rather than an error, so one
/// odd entry never turns the whole file into a raw view.
#[derive(Debug, PartialEq)]
pub enum HoldCause {
    Credentials {
        need: Vec<Vec<String>>,
        files: Vec<CredentialFile>,
    },
    ForeignClaim {
        issues: Vec<ClaimedIssue>,
        history: Option<String>,
        stamped_at: Option<String>,
    },
    Box,
    Runtime {
        reason: Option<String>,
    },
    ModelAccount,
    /// Carries the `cause` name when it is a string, so a cause added later shows by name.
    Unknown(Option<String>),
}

#[derive(Debug, PartialEq, Default)]
pub struct CredentialFile {
    pub path: String,
    pub problem: String,
    pub line: Option<u64>,
}

#[derive(Debug, PartialEq, Default)]
pub struct ClaimedIssue {
    pub kind: String,
    pub issue: String,
}

impl<'de> Deserialize<'de> for HoldCause {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
        let items = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
        };
        let name = text("cause");
        Ok(match name.as_deref() {
            Some("credentials") => HoldCause::Credentials {
                need: items("need")
                    .map(|alternative| {
                        alternative
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|item| item.as_str().map(str::to_string))
                            .collect()
                    })
                    .collect(),
                files: items("files")
                    .map(|file| CredentialFile {
                        path: string_in(file, "path"),
                        problem: string_in(file, "problem"),
                        line: file.get("line").and_then(Value::as_u64),
                    })
                    .collect(),
            },
            Some("foreign-claim") => HoldCause::ForeignClaim {
                issues: items("issues")
                    .map(|claimed| ClaimedIssue {
                        kind: string_in(claimed, "kind"),
                        issue: string_in(claimed, "issue"),
                    })
                    .collect(),
                history: text("history"),
                stamped_at: text("stampedAt"),
            },
            Some("box") => HoldCause::Box,
            Some("runtime") => HoldCause::Runtime {
                reason: text("reason"),
            },
            Some("model-account") => HoldCause::ModelAccount,
            _ => HoldCause::Unknown(name),
        })
    }
}

/// The string at `key`, or empty: a field that is missing or the wrong type is shown blank.
fn string_in(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// One span of a Project's Awake window, as the Configuration flake wrote it.
#[derive(Deserialize)]
pub struct Span {
    #[serde(default)]
    pub start: String,
    #[serde(default)]
    pub end: String,
    /// Lowercase three-letter weekdays; `None` is every day.
    #[serde(default)]
    pub days: Option<Vec<String>>,
}

/// Where a Project's issues live; `scope` is as the Tracker names it (`owner/repo` on GitHub).
#[derive(Deserialize)]
pub struct Tracker {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub scope: String,
}

#[derive(Deserialize)]
pub struct LastSweep {
    #[serde(default)]
    pub ended: String,
    #[serde(default)]
    pub succeeded: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackingOff {
    #[serde(default)]
    pub failures: u64,
    #[serde(default)]
    pub next_trial: Option<String>,
}

/// Only when the pause ends is shown; `made` and `origin` are left unread.
#[derive(Deserialize)]
pub struct Pause {
    #[serde(default)]
    pub ends: String,
}

#[derive(Deserialize)]
pub struct OlderBuildChild {
    pub child: u64,
    #[serde(default)]
    pub build: String,
}

#[derive(Deserialize)]
pub struct Demand {
    #[serde(default)]
    pub count: Option<u64>,
    #[serde(default)]
    pub asked: String,
    #[serde(default)]
    pub failed: bool,
}

#[derive(Deserialize)]
pub struct ExternalBlocker {
    #[serde(default)]
    pub issue: String,
    #[serde(default)]
    pub blocker: String,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub error: Option<String>,
}

pub fn read(state_root: &Path) -> Reading {
    let text = match fs::read_to_string(state_root.join(crate::status::FILE)) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Reading::Absent,
        Err(error) => return Reading::Unreadable(error.to_string()),
    };
    let raw = |why: String| Reading::Raw {
        text: text.clone(),
        why,
    };
    let document: serde_json::Value = match serde_json::from_str(&text) {
        Ok(document) => document,
        Err(error) => return raw(format!("It is not valid JSON ({error}).")),
    };
    if document.get("schema").and_then(serde_json::Value::as_u64) != Some(SCHEMA) {
        return raw(NOT_BUILT_FOR.into());
    }
    match serde_json::from_value(document) {
        Ok(status) => Reading::Decoded(Box::new(status)),
        Err(error) => raw(format!(
            "It does not have the shape this Dashboard reads ({error})."
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes `text` as the status file of a fresh State root and reads it back through `read`.
    fn read_text(label: &str, text: &str) -> Reading {
        let root = std::env::temp_dir().join(format!(
            "katabatic-status-reader-{label}-{}",
            std::process::id()
        ));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join(crate::status::FILE), text).unwrap();
        let reading = read(&root);
        fs::remove_dir_all(&root).unwrap();
        reading
    }

    fn decoded(label: &str, text: &str) -> Status {
        match read_text(label, text) {
            Reading::Decoded(status) => *status,
            _ => panic!("expected a decoded status file"),
        }
    }

    fn raw(label: &str, text: &str) -> (String, String) {
        match read_text(label, text) {
            Reading::Raw { text, why } => (text, why),
            _ => panic!("expected the file to be shown raw"),
        }
    }

    #[test]
    fn a_projects_weight_and_cap_decode_and_default_to_absent() {
        let both: Project = serde_json::from_str(r#"{"name":"a","weight":2,"cap":3}"#).unwrap();
        assert_eq!((both.weight, both.cap), (Some(2), Some(3)));
        let neither: Project = serde_json::from_str(r#"{"name":"a"}"#).unwrap();
        assert_eq!((neither.weight, neither.cap), (None, None));
    }

    #[test]
    fn a_projects_tracker_decodes_and_defaults_to_absent() {
        let github: Project = serde_json::from_str(
            r#"{"name":"a","tracker":{"name":"github","scope":"owner/repo"}}"#,
        )
        .unwrap();
        let tracker = github.tracker.unwrap();
        assert_eq!(
            (tracker.name.as_str(), tracker.scope.as_str()),
            ("github", "owner/repo")
        );
        let disabled: Project = serde_json::from_str(r#"{"name":"a","tracker":null}"#).unwrap();
        assert!(disabled.tracker.is_none());
        let missing: Project = serde_json::from_str(r#"{"name":"a"}"#).unwrap();
        assert!(missing.tracker.is_none());
    }

    const FIXTURE: &str = include_str!("../tests/fixtures/status/status.json");

    /// The fixture is what the writer's pin in tests/surfaces.rs regenerates, so a field the
    /// writer renames or drops falls to a default here and fails one of these values.
    #[test]
    fn the_writers_fixture_reads_completely() {
        let status = decoded("fixture", FIXTURE);
        assert_eq!(status.at.as_deref(), Some("2026-01-02T03:04:05Z"));
        assert_eq!(status.katabatic.removal_days(), Some(14));

        assert_eq!(status.pool.size, 3);
        let slots: Vec<_> = status
            .pool
            .slots
            .iter()
            .map(|slot| (slot.slot, slot.state.as_str(), slot.project.as_deref()))
            .collect();
        assert_eq!(
            slots,
            [
                (0, "busy", Some("demo")),
                (1, "busy", Some("demo")),
                (2, "busy", Some("demo"))
            ]
        );

        assert_eq!(status.children.len(), 2);
        let first = &status.children[0];
        assert_eq!(
            (first.slot, first.child, first.project.as_deref()),
            (Some(0), Some(7), Some("demo"))
        );
        assert_eq!(first.started.as_deref(), Some("2026-01-02T03:04:03Z"));
        assert_eq!(
            (first.kind.as_str(), first.issue.as_deref()),
            ("work", None)
        );
        assert_eq!(first.waiting.as_ref().unwrap().reset, None);
        let second = &status.children[1];
        assert_eq!(
            (second.slot, second.child, second.project.as_deref()),
            (Some(1), Some(8), Some("demo"))
        );
        assert_eq!(second.started.as_deref(), Some("2026-01-02T03:00:00Z"));
        assert_eq!(
            (second.kind.as_str(), second.issue.as_deref()),
            ("work", Some("42"))
        );
        assert_eq!(
            second.waiting.as_ref().unwrap().reset.as_deref(),
            Some("2026-01-02T04:00:00Z")
        );

        assert_eq!(status.leftovers.len(), 1);
        let leftover = &status.leftovers[0];
        assert_eq!(
            (
                leftover.slot,
                leftover.child,
                leftover.project.as_deref(),
                leftover.issue.as_deref()
            ),
            (2, Some(3), Some("demo"), Some("17"))
        );

        let names: Vec<_> = status.projects.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["demo", "locked", "limited", "quiet"]);
        let [demo, locked, limited, quiet] = &status.projects[..] else {
            panic!("four Projects")
        };

        assert_eq!(demo.enabled, Some(true));
        let tracker = demo.tracker.as_ref().unwrap();
        assert_eq!(
            (tracker.name.as_str(), tracker.scope.as_str()),
            ("github", "example/demo")
        );
        assert!(demo.asleep);
        let window = demo.awake_window.as_ref().unwrap();
        assert_eq!(window.len(), 2);
        assert_eq!(
            (window[0].start.as_str(), window[0].end.as_str()),
            ("09:00", "17:30")
        );
        assert_eq!(
            window[0].days.as_deref(),
            Some(&["mon".to_string(), "tue".to_string(), "fri".to_string()][..])
        );
        assert_eq!(
            (window[1].start.as_str(), window[1].end.as_str()),
            ("22:00", "06:00")
        );
        assert_eq!(window[1].days, None);
        assert_eq!((demo.weight, demo.cap), (Some(2), Some(3)));
        assert!(demo.held.is_empty());
        assert!(!demo.probe_failed);
        assert_eq!(demo.probe_interval_seconds, Some(8));
        assert!(!demo.sweep_failing);
        let sweep = demo.last_sweep.as_ref().unwrap();
        assert_eq!(sweep.ended, "2026-01-02T03:03:30Z");
        assert!(sweep.succeeded);
        let backing_off = demo.backing_off.as_ref().unwrap();
        assert_eq!(backing_off.failures, 3);
        assert_eq!(
            backing_off.next_trial.as_deref(),
            Some("2026-01-02T03:04:35Z")
        );
        assert!(demo.pause.is_none());
        assert_eq!(demo.running, 3);
        assert_eq!(demo.older_build_children.len(), 1);
        assert_eq!(demo.older_build_children[0].child, 3);
        assert_eq!(
            demo.older_build_children[0].build,
            "/nix/store/cccccccccccccccccccccccccccccccc-katabatic-1.4.1"
        );
        let demand: Vec<_> = demo
            .demand
            .iter()
            .map(|(kind, d)| (kind.as_str(), d.count, d.asked.as_str(), d.failed))
            .collect();
        assert_eq!(
            demand,
            [
                ("recover", Some(0), "2026-01-02T03:04:00Z", false),
                ("research", Some(2), "2026-01-02T03:04:00Z", false),
                ("work", Some(5), "2026-01-02T03:04:00Z", false)
            ]
        );
        let blockers: Vec<_> = demo
            .external_blockers
            .iter()
            .map(|b| {
                (
                    b.issue.as_str(),
                    b.blocker.as_str(),
                    b.project.as_deref(),
                    b.state.as_str(),
                    b.error.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            blockers,
            [
                ("152", "example/other#5", Some("other"), "open", None),
                ("153", "#9", None, "open", None),
                (
                    "154",
                    "example/gone#2",
                    None,
                    "unreadable",
                    Some("could not read the issue")
                ),
            ]
        );
        assert_eq!(demo.held_on_route, 3);
        assert_eq!(
            demo.pin.as_deref(),
            Some("0123456789abcdef0123456789abcdef01234567")
        );
        assert_eq!(demo.spindrift_version.as_deref(), Some("1.4.2"));

        assert_eq!(
            locked.held,
            [HoldCause::Credentials {
                need: vec![
                    vec!["ANTHROPIC_API_KEY".to_string()],
                    vec!["CLAUDE_CODE_OAUTH_TOKEN".to_string()]
                ],
                files: vec![CredentialFile {
                    path: "/etc/katabatic/locked.env".into(),
                    problem: "absent".into(),
                    line: None
                }]
            }]
        );
        assert!(locked.probe_failed);
        assert_eq!(locked.probe_interval_seconds, Some(60));
        assert!(locked.sweep_failing);
        assert!(!locked.last_sweep.as_ref().unwrap().succeeded);
        assert_eq!(locked.weight, Some(1));
        assert_eq!(locked.cap, None);
        assert_eq!(locked.awake_window.as_ref().unwrap().len(), 1);
        assert!(locked.demand["work"].failed);
        assert_eq!(locked.demand["work"].count, None);

        assert_eq!(limited.held, [HoldCause::ModelAccount]);
        assert_eq!(limited.pause.as_ref().unwrap().ends, "2026-01-02T05:00:00Z");
        assert_eq!(limited.awake_window.as_ref().unwrap().len(), 0);
        assert!(limited.demand.is_empty());

        assert_eq!(quiet.enabled, Some(false));
        assert!(quiet.tracker.is_none());
        assert!(quiet.awake_window.is_none());
        assert_eq!((quiet.weight, quiet.cap), (None, None));
        assert_eq!(quiet.probe_interval_seconds, None);
        assert_eq!(
            (quiet.pin.as_deref(), quiet.spindrift_version.as_deref()),
            (None, None)
        );
    }

    #[test]
    fn optional_fields_default_and_unknown_fields_are_ignored() {
        let status = decoded(
            "defaults",
            r#"{"schema":1,"pool":{"size":2,"future":true},"later":{"x":1},
                "projects":[{"name":"a","novel":[1]}]}"#,
        );
        assert_eq!(status.at, None);
        assert_eq!(status.katabatic.removal_days(), None);
        assert!(status.pool.slots.is_empty());
        assert!(status.children.is_empty() && status.leftovers.is_empty());
        let project = &status.projects[0];
        assert_eq!(project.enabled, None);
        assert!(!project.asleep && !project.probe_failed && !project.sweep_failing);
        assert!(project.held.is_empty() && project.demand.is_empty());
        assert_eq!(project.running, 0);
        assert!(project.awake_window.is_none() && project.tracker.is_none());
    }

    #[test]
    fn another_marker_or_none_shows_the_file_raw() {
        for (label, text) in [
            ("marker-two", r#"{"schema":2,"pool":{"size":1}}"#),
            ("no-marker", r#"{"pool":{"size":1}}"#),
        ] {
            let (shown, why) = raw(label, text);
            assert_eq!(shown, text);
            assert_eq!(why, "It carries a marker this Dashboard was not built for.");
        }
    }

    #[test]
    fn invalid_json_shows_the_file_raw_with_the_parse_error() {
        let (shown, why) = raw("invalid", "{not json");
        assert_eq!(shown, "{not json");
        assert!(why.starts_with("It is not valid JSON ("), "{why}");
        assert!(why.ends_with(")."), "{why}");
    }

    #[test]
    fn a_missing_required_field_shows_the_file_raw_with_the_shape_why() {
        let (_, why) = raw("no-pool", r#"{"schema":1}"#);
        assert!(
            why.starts_with("It does not have the shape this Dashboard reads ("),
            "{why}"
        );
        assert!(why.contains("pool"), "{why}");
        let (_, why) = raw(
            "no-name",
            r#"{"schema":1,"pool":{"size":1},"projects":[{}]}"#,
        );
        assert!(why.contains("name"), "{why}");
    }

    fn held(json: &str) -> Vec<HoldCause> {
        let project: Project =
            serde_json::from_str(&format!(r#"{{"name":"a","held":[{json}]}}"#)).unwrap();
        project.held
    }

    /// Every writer cause, serialized as the writer does, reads back as its own variant with
    /// each field intact: a wire name the writer renames falls to a default here.
    #[test]
    fn every_cause_the_writer_serializes_reads_back_with_its_fields() {
        use crate::events::{
            ClaimedIssue as WrittenIssue, CredentialFile as WrittenFile, HeldCause,
        };
        let read = |cause: &HeldCause| {
            let json = serde_json::to_string(cause).unwrap();
            let mut entries = held(&json);
            assert_eq!(entries.len(), 1, "{json}");
            entries.remove(0)
        };

        assert_eq!(
            read(&HeldCause::Credentials {
                need: vec![vec!["A".into(), "B".into()], vec!["C".into()]],
                files: vec![WrittenFile {
                    path: "/etc/key".into(),
                    problem: "malformed".into(),
                    line: Some(4),
                }],
            }),
            HoldCause::Credentials {
                need: vec![vec!["A".into(), "B".into()], vec!["C".into()]],
                files: vec![CredentialFile {
                    path: "/etc/key".into(),
                    problem: "malformed".into(),
                    line: Some(4),
                }],
            }
        );
        assert_eq!(
            read(&HeldCause::ForeignClaim {
                issues: vec![WrittenIssue {
                    kind: "github".into(),
                    issue: "42".into(),
                }],
                history: "not-katabatic".into(),
                stamped_at: Some("2026-01-02T03:04:05Z".into()),
            }),
            HoldCause::ForeignClaim {
                issues: vec![ClaimedIssue {
                    kind: "github".into(),
                    issue: "42".into(),
                }],
                history: Some("not-katabatic".into()),
                stamped_at: Some("2026-01-02T03:04:05Z".into()),
            }
        );
        assert_eq!(read(&HeldCause::Box), HoldCause::Box);
        assert_eq!(
            read(&HeldCause::Runtime {
                reason: "docker is not running".into()
            }),
            HoldCause::Runtime {
                reason: Some("docker is not running".into())
            }
        );
        assert_eq!(read(&HeldCause::ModelAccount), HoldCause::ModelAccount);
    }

    #[test]
    fn credentials_read_with_their_need_and_files() {
        let [HoldCause::Credentials { need, files }] = &held(
            r#"{"cause":"credentials","need":[["a","b"],["c"]],
                "files":[{"path":"/p","problem":"is empty"},
                         {"path":"/q","problem":"bad","line":3}],"later":1}"#,
        )[..] else {
            panic!("one Credentials cause")
        };
        assert_eq!(need, &[vec!["a", "b"], vec!["c"]]);
        let files: Vec<_> = files
            .iter()
            .map(|f| (f.path.as_str(), f.problem.as_str(), f.line))
            .collect();
        assert_eq!(files, [("/p", "is empty", None), ("/q", "bad", Some(3))]);
    }

    #[test]
    fn box_reads_as_box() {
        assert_eq!(held(r#"{"cause":"box"}"#), [HoldCause::Box]);
    }

    #[test]
    fn runtime_reads_with_its_reason_or_none() {
        assert_eq!(
            held(r#"{"cause":"runtime","reason":"no docker."}"#),
            [HoldCause::Runtime {
                reason: Some("no docker.".into())
            }]
        );
        assert_eq!(
            held(r#"{"cause":"runtime"}"#),
            [HoldCause::Runtime { reason: None }]
        );
    }

    #[test]
    fn foreign_claim_reads_with_its_issues_history_and_stamp() {
        let [
            HoldCause::ForeignClaim {
                issues,
                history,
                stamped_at,
            },
        ] = &held(
            r#"{"cause":"foreign-claim","issues":[{"kind":"issue","issue":"7","x":1},{"kind":"pr","issue":"8"}],
                "history":"edited","stampedAt":"2026-01-02T03:04:05Z"}"#,
        )[..]
        else {
            panic!("one ForeignClaim cause")
        };
        let issues: Vec<_> = issues
            .iter()
            .map(|c| (c.kind.as_str(), c.issue.as_str()))
            .collect();
        assert_eq!(issues, [("issue", "7"), ("pr", "8")]);
        assert_eq!(history.as_deref(), Some("edited"));
        assert_eq!(stamped_at.as_deref(), Some("2026-01-02T03:04:05Z"));
    }

    #[test]
    fn a_known_cause_missing_its_fields_reads_with_defaults() {
        assert_eq!(
            held(r#"{"cause":"credentials"}"#),
            [HoldCause::Credentials {
                need: vec![],
                files: vec![]
            }]
        );
        assert_eq!(
            held(r#"{"cause":"credentials","files":[{}],"need":[7]}"#),
            [HoldCause::Credentials {
                need: vec![vec![]],
                files: vec![CredentialFile::default()]
            }]
        );
        assert_eq!(
            held(r#"{"cause":"foreign-claim","issues":[{}]}"#),
            [HoldCause::ForeignClaim {
                issues: vec![ClaimedIssue::default()],
                history: None,
                stamped_at: None
            }]
        );
    }

    #[test]
    fn an_unknown_string_cause_keeps_its_name() {
        assert_eq!(
            held(r#"{"cause":"sleeping-on-it","why":1}"#),
            [HoldCause::Unknown(Some("sleeping-on-it".into()))]
        );
    }

    #[test]
    fn an_entry_without_a_string_cause_is_unknown_without_a_name() {
        for entry in [
            "{}",
            r#"{"cause":7}"#,
            r#"{"cause":null}"#,
            "null",
            "7",
            r#""box""#,
            "[]",
        ] {
            assert_eq!(held(entry), [HoldCause::Unknown(None)], "{entry}");
        }
    }

    #[test]
    fn a_malformed_held_entry_does_not_make_the_file_raw() {
        let status = decoded(
            "malformed-held",
            r#"{"schema":1,"pool":{"size":1},"projects":[{"name":"a",
                "held":[7,{"cause":"credentials","need":"x","files":3},{"cause":"box"}]}]}"#,
        );
        assert_eq!(
            status.projects[0].held,
            [
                HoldCause::Unknown(None),
                HoldCause::Credentials {
                    need: vec![],
                    files: vec![]
                },
                HoldCause::Box
            ]
        );
    }

    #[test]
    fn an_absent_file_is_absent() {
        let root = std::env::temp_dir().join(format!(
            "katabatic-status-reader-absent-{}",
            std::process::id()
        ));
        fs::create_dir_all(&root).unwrap();
        assert!(matches!(read(&root), Reading::Absent));
        fs::remove_dir_all(&root).unwrap();
    }
}
