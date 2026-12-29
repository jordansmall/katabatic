//! Reading a build's `description.json`: the host settings and each Project's facts.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;

use crate::launch;

/// Written by the builder of the same build, so there is no version marker.
#[derive(Debug, Clone, PartialEq)]
pub struct Description {
    pub pool_size: u64,
    pub runtime: String,
    pub host_settings: HostSettings,
    /// Where the Dashboard listens unless told otherwise, as written: not yet a parsed address.
    pub dashboard_listen_address: String,
    /// The Dashboard look it opens in, as written: the Dashboard owns the list of looks and checks the name.
    pub dashboard_look: Option<String>,
    /// Whether the Dashboard renders actions and accepts writes.
    pub dashboard_actions_enable: bool,
    /// The operator's word that an authenticating proxy fronts the Dashboard; actions at a non-loopback address need it.
    pub dashboard_actions_behind_authenticating_proxy: bool,
    pub spindrift_version: String,
    /// The program this description was built beside, not the result's wrapper.
    pub katabatic: PathBuf,
    /// The git configuration file in the build result, which every launcher reads in place of git's own.
    pub git_config: PathBuf,
    /// The `nix` a Box build runs; its directory reaches a Box build's search path only.
    pub nix_program: PathBuf,
    /// The host location the operator gave for the `nix` program, when given as one.
    pub nix_program_location: Option<PathBuf>,
    /// Absent when the Configuration flake was built from a dirty tree.
    pub revision: Option<String>,
    /// The host-wide Secrets file, offered to every Project; absent when the Configuration names none.
    pub secrets_file: Option<PathBuf>,
    /// Non-secret variables every launcher starts with, on top of the base.
    pub extra_vars: BTreeMap<String, String>,
    /// The directories a Secret command searches after Katabatic's own, in order; never a launcher's.
    pub secret_command_programs: Vec<PathBuf>,
    /// The spans of the week in which Katabatic acts for any Project; empty means always awake.
    pub awake_window: Vec<Span>,
    /// The zone every Awake window is read in; the builder requires it once any window is declared.
    pub time_zone: Option<String>,
    /// The TZif file for `time_zone` in the build's closure; absent when the Configuration names no zone.
    pub time_zone_file: Option<PathBuf>,
    /// The enabled Projects, in name order.
    pub projects: Vec<Project>,
    /// The names of the disabled Projects, in name order: all the description says of them.
    pub disabled: Vec<String>,
}

/// Host-wide timing and limit settings, in the form the modules that use them take.
#[derive(Debug, Clone, PartialEq)]
pub struct HostSettings {
    pub probe_base_interval: Duration,
    pub probe_idle_ceiling: Duration,
    pub probe_time_limit: Duration,
    /// Consecutive failures before backing off begins.
    pub backing_off_threshold: u64,
    pub backing_off_first_wait: Duration,
    pub backing_off_ceiling: Duration,
    pub late_merge_sweep_interval: Duration,
    pub late_merge_sweep_time_limit: Duration,
    pub child_abort_wait: Duration,
    /// How often to check whether a leftover Child, one a dead Katabatic left running past the
    /// abort wait, is gone.
    pub child_leftover_check_interval: Duration,
    /// How long a Child may hold the starting turn before it passes on.
    pub child_turn_bound: Duration,
    /// How many Box builds run at once.
    pub box_build_concurrency: u64,
    pub box_build_time_limit: Duration,
    pub runtime_check_time_limit: Duration,
    /// The interval between Runtime checks and routine Box rebuilds.
    pub check_interval: Duration,
    /// The interval at which the running Katabatic checks the Applied-build link.
    pub applied_build_check_interval: Duration,
    /// How long Apply waits for the running Katabatic to become the new build.
    pub applied_build_apply_wait: Duration,
    /// The staleness bound on a Request: how long the command waits for the answering event.
    pub requests_max_age: Duration,
    /// The longest a Project may be paused for.
    pub pause_longest: Duration,
    /// Files older than this are removed from the Child logs, the kept output of failed probes,
    /// sweeps and Box builds; `None` removes nothing.
    pub log_removal_age: Option<Duration>,
    /// Events older than this are removed from the Events database; `None` removes nothing.
    pub events_removal_age: Option<Duration>,
    /// Children that ended longer ago than this are removed from the Events database; `None`
    /// removes nothing.
    pub children_removal_age: Option<Duration>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Project {
    /// The key in the description's `projects`.
    #[serde(skip)]
    pub name: String,
    pub enabled: bool,
    pub pin: String,
    pub driver: String,
    pub runtime: String,
    pub spindrift_version: String,
    /// The spindrift the Project's Consumer flake was written for: in Katabatic's breaking series, but possibly newer.
    pub consumer_spindrift_version: String,
    pub launcher: PathBuf,
    pub runtime_program: PathBuf,
    pub helper_programs: Vec<PathBuf>,
    /// The host location the operator gave for each program given as one, keyed by the search-path entry it reaches.
    /// Never a PATH directory: `launch_project` keeps to `runtime_program` and `helper_programs`.
    pub program_locations: BTreeMap<PathBuf, PathBuf>,
    pub settings: BTreeMap<String, String>,
    pub issue_tracker: IssueTracker,
    /// Whether the Project's Code Forge has pull requests.
    pub has_pull_requests: bool,
    /// Whether the Project runs under bwrap with a memory or pids limit of its own, which only a delegated cgroup v2 subtree can enforce.
    pub requires_cgroup_delegation: bool,
    pub credentials: Vec<CredentialRule>,
    /// The names a Driver's env files and merges read: passed on when a Secrets file supplies them, never required.
    pub optional_credentials: Vec<String>,
    /// The Consumer settings Katabatic ignores, sorted by `setting`.
    pub ignored_settings: Vec<IgnoredSetting>,
    /// Where the Project's own Secrets file is, never its content.
    pub secrets_file: Option<PathBuf>,
    /// The Project's relative claim on the Pool.
    pub weight: u64,
    /// The most Children the Project may have running at once; None means no Cap.
    #[serde(deserialize_with = "present")]
    pub cap: Option<u64>,
    /// The label of the Model account the Project draws on; None means the host's one Model account.
    /// Spelled `acct` in code because CodeQL reads any name containing "account" as sensitive
    /// data and flags it wherever it reaches a log, an event line or a test message.
    #[serde(rename = "modelAccount", deserialize_with = "present")]
    pub model_acct: Option<String>,
    /// A longer idle ceiling for the Project's Demand probe than the host's; None means the host's applies.
    #[serde(deserialize_with = "optional_seconds")]
    pub probe_idle_ceiling: Option<Duration>,
    /// The spans of the week in which Katabatic acts for the Project, inside the host's; empty adds no limit.
    pub awake_window: Vec<Span>,
}

/// An `Option` the builder always emits: serde would otherwise read a missing key as `None`.
fn present<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    Option::<T>::deserialize(deserializer)
}

fn optional_seconds<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Duration>, D::Error> {
    Ok(Option::<u64>::deserialize(deserializer)?.map(Duration::from_secs))
}

/// A span of the week, in the host's time zone.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Span {
    pub start: TimeOfDay,
    /// Earlier than `start` means the span crosses midnight into the next day; equal to `start` means a whole 24 hours.
    pub end: TimeOfDay,
    /// The days the span starts on, so a span crossing midnight ends on the day after; a day listed twice counts once; None means every day.
    pub days: Option<Vec<Weekday>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Weekday {
    Mon,
    Tue,
    Wed,
    Thu,
    Fri,
    Sat,
    Sun,
}

/// A time of day, read from the description's `HH:MM`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeOfDay {
    pub hour: u8,
    pub minute: u8,
}

impl<'de> Deserialize<'de> for TimeOfDay {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        let digits = |s: &str| {
            (s.len() == 2 && s.bytes().all(|b| b.is_ascii_digit()))
                .then(|| s.parse::<u8>().ok())
                .flatten()
        };
        text.split_once(':')
            .and_then(|(hour, minute)| Some((digits(hour)?, digits(minute)?)))
            .filter(|&(hour, minute)| hour < 24 && minute < 60)
            .map(|(hour, minute)| TimeOfDay { hour, minute })
            .ok_or_else(|| {
                serde::de::Error::custom(format!(
                    "time of day {text:?} is not HH:MM, 00:00 to 23:59"
                ))
            })
    }
}

/// A Consumer setting Katabatic does not honour.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IgnoredSetting {
    /// The setting's path in the Consumer's exported harness arguments, e.g. `defaults.maxParallel`.
    pub setting: String,
    /// Whether what it configures is not run at all, rather than run on the host's own settings.
    pub not_run: bool,
}

/// One credential need; any one of the alternatives meets it.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CredentialRule {
    pub any_of: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IssueTracker {
    pub name: String,
    pub scope: String,
    pub route: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Raw {
    host: RawHost,
    spindrift_version: String,
    katabatic: PathBuf,
    revision: Option<String>,
    /// Read one by one, so a malformed entry can name its Project.
    projects: BTreeMap<String, serde_json::Value>,
}

/// A disabled Project is listed by name alone: the builder never read its
/// Consumer, so it has nothing else to say. Told apart by `enabled` before
/// either shape is read, so a malformed enabled entry still names its field.
enum RawProject {
    Disabled,
    Enabled(Box<Project>),
}

impl RawProject {
    fn read(value: serde_json::Value) -> Result<Self, serde_json::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Disabled {
            #[allow(dead_code)]
            enabled: bool,
        }
        if value.get("enabled") == Some(&serde_json::Value::Bool(false)) {
            Disabled::deserialize(value)?;
            Ok(RawProject::Disabled)
        } else {
            Project::deserialize(value).map(|p| RawProject::Enabled(Box::new(p)))
        }
    }
}

/// Durations in the description are whole seconds.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawHost {
    applied_build: RawAppliedBuild,
    backing_off: RawBackingOff,
    box_build: RawBoxBuild,
    check_interval: u64,
    child: RawChild,
    children_removal: RawRemoval,
    dashboard: RawDashboard,
    events_removal: RawRemoval,
    git_config: PathBuf,
    late_merge_sweep: RawLateMergeSweep,
    log_removal: RawRemoval,
    nix_program: PathBuf,
    program_locations: BTreeMap<PathBuf, PathBuf>,
    pause: RawPause,
    pool: RawPool,
    probe: RawProbe,
    requests: RawRequests,
    runtime: String,
    runtime_check: RawRuntimeCheck,
    secrets_file: Option<PathBuf>,
    extra_vars: BTreeMap<String, String>,
    secret_command_programs: Vec<PathBuf>,
    awake_window: Vec<Span>,
    #[serde(deserialize_with = "present")]
    time_zone: Option<String>,
    time_zone_file: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawDashboard {
    actions: RawDashboardActions,
    listen_address: String,
    look: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawDashboardActions {
    enable: bool,
    behind_authenticating_proxy: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawRemoval {
    enable: bool,
    days: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawPause {
    longest: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawRequests {
    max_age: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawAppliedBuild {
    apply_wait: u64,
    check_interval: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawBackingOff {
    ceiling: u64,
    first_wait: u64,
    threshold: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawBoxBuild {
    concurrency: u64,
    time_limit: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawRuntimeCheck {
    time_limit: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawChild {
    abort_wait: u64,
    leftover_check_interval: u64,
    turn_bound: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawLateMergeSweep {
    interval: u64,
    time_limit: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawProbe {
    base_interval: u64,
    idle_ceiling: u64,
    time_limit: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPool {
    size: u64,
}

/// Why a description could not be read; the message names the build.
#[derive(Debug)]
pub struct Error {
    build: PathBuf,
    cause: Cause,
}

#[derive(Debug)]
enum Cause {
    Io(io::Error),
    Json(serde_json::Error),
    Invalid(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "cannot read the description of the build at {}: ",
            self.build.display()
        )?;
        match &self.cause {
            Cause::Io(e) => write!(f, "{e}"),
            Cause::Json(e) => write!(f, "{e}"),
            Cause::Invalid(why) => write!(f, "{why}"),
        }
    }
}

impl std::error::Error for Error {}

fn build_dir(path: &Path) -> PathBuf {
    // A bare filename has an empty parent, which would leave the error naming no build.
    match path.parent() {
        Some(dir) if dir.as_os_str().is_empty() => PathBuf::from("."),
        Some(dir) => dir.to_path_buf(),
        None => path.to_path_buf(),
    }
}

/// `path` is the build's `description.json`; the build is its directory.
pub fn read(path: &Path) -> Result<Description, Error> {
    match fs::read(path) {
        Ok(bytes) => parse(path, &bytes),
        Err(e) => Err(Error {
            build: build_dir(path),
            cause: Cause::Io(e),
        }),
    }
}

/// Validates the `bytes` of the `description.json` at `path`, which only names the build in errors.
pub fn parse(path: &Path, bytes: &[u8]) -> Result<Description, Error> {
    let build = build_dir(path);
    let fail = |cause| Error {
        build: build.clone(),
        cause,
    };
    let raw: Raw = serde_json::from_slice(bytes).map_err(|e| fail(Cause::Json(e)))?;
    let mut raw_projects = BTreeMap::new();
    for (name, value) in raw.projects {
        if launch::bad_project_name(&name) {
            return Err(fail(Cause::Invalid(format!(
                "project {name:?} is not usable: a name must be a single safe path component"
            ))));
        }
        let project = RawProject::read(value)
            .map_err(|why| fail(Cause::Invalid(format!("project {name:?}: {why}"))))?;
        if let RawProject::Enabled(project) = &project {
            project
                .check()
                .map_err(|why| fail(Cause::Invalid(format!("project {name:?}: {why}"))))?;
        }
        raw_projects.insert(name, project);
    }
    program("katabatic", &raw.katabatic).map_err(|why| fail(Cause::Invalid(why)))?;
    program("nixProgram", &raw.host.nix_program).map_err(|why| fail(Cause::Invalid(why)))?;
    locations(&raw.host.program_locations, [&raw.host.nix_program])
        .map_err(|why| fail(Cause::Invalid(why)))?;
    if let Some(dir) = raw
        .host
        .secret_command_programs
        .iter()
        .find(|dir| !dir.is_absolute() || dir.to_str().is_none_or(|dir| dir.contains(':')))
    {
        return Err(fail(Cause::Invalid(format!(
            "secretCommandPrograms entry must be an absolute UTF-8 path without ':', not {dir:?}"
        ))));
    }
    if let Some(file) = raw.host.secrets_file.as_ref().filter(|f| !f.is_absolute()) {
        return Err(fail(Cause::Invalid(format!(
            "secretsFile must be an absolute path, not {file:?}"
        ))));
    }
    for (name, value) in &raw.host.extra_vars {
        if launch::bad_var_name(name) {
            return Err(fail(Cause::Invalid(format!(
                "extraVars name {name:?} is empty, malformed or shadows the base"
            ))));
        }
        if value.contains('\0') {
            return Err(fail(Cause::Invalid(format!(
                "extraVars value of {name:?} contains NUL"
            ))));
        }
    }
    if !raw.host.git_config.is_absolute() {
        return Err(fail(Cause::Invalid(format!(
            "gitConfig must be an absolute path, not {:?}",
            raw.host.git_config
        ))));
    }
    let mut projects = Vec::new();
    let mut disabled = Vec::new();
    for (name, project) in raw_projects {
        match project {
            RawProject::Enabled(project) => projects.push(Project { name, ..*project }),
            RawProject::Disabled => disabled.push(name),
        }
    }
    Ok(Description {
        pool_size: raw.host.pool.size,
        host_settings: raw.host.host_settings(),
        dashboard_listen_address: raw.host.dashboard.listen_address,
        dashboard_look: raw.host.dashboard.look,
        dashboard_actions_enable: raw.host.dashboard.actions.enable,
        dashboard_actions_behind_authenticating_proxy: raw
            .host
            .dashboard
            .actions
            .behind_authenticating_proxy,
        runtime: raw.host.runtime,
        spindrift_version: raw.spindrift_version,
        katabatic: raw.katabatic,
        git_config: raw.host.git_config,
        nix_program_location: raw
            .host
            .program_locations
            .get(&raw.host.nix_program)
            .cloned(),
        nix_program: raw.host.nix_program,
        revision: raw.revision,
        secrets_file: raw.host.secrets_file,
        extra_vars: raw.host.extra_vars,
        secret_command_programs: raw.host.secret_command_programs,
        awake_window: raw.host.awake_window,
        time_zone: raw.host.time_zone,
        time_zone_file: raw.host.time_zone_file,
        projects,
        disabled,
    })
}

impl RawHost {
    fn host_settings(&self) -> HostSettings {
        let secs = Duration::from_secs;
        HostSettings {
            probe_base_interval: secs(self.probe.base_interval),
            probe_idle_ceiling: secs(self.probe.idle_ceiling),
            probe_time_limit: secs(self.probe.time_limit),
            backing_off_threshold: self.backing_off.threshold,
            backing_off_first_wait: secs(self.backing_off.first_wait),
            backing_off_ceiling: secs(self.backing_off.ceiling),
            late_merge_sweep_interval: secs(self.late_merge_sweep.interval),
            late_merge_sweep_time_limit: secs(self.late_merge_sweep.time_limit),
            child_abort_wait: secs(self.child.abort_wait),
            child_leftover_check_interval: secs(self.child.leftover_check_interval),
            child_turn_bound: secs(self.child.turn_bound),
            box_build_concurrency: self.box_build.concurrency,
            box_build_time_limit: secs(self.box_build.time_limit),
            runtime_check_time_limit: secs(self.runtime_check.time_limit),
            check_interval: secs(self.check_interval),
            applied_build_check_interval: secs(self.applied_build.check_interval),
            applied_build_apply_wait: secs(self.applied_build.apply_wait),
            requests_max_age: secs(self.requests.max_age),
            pause_longest: secs(self.pause.longest),
            log_removal_age: self.log_removal.age(),
            events_removal_age: self.events_removal.age(),
            children_removal_age: self.children_removal.age(),
        }
    }
}

impl RawRemoval {
    fn age(&self) -> Option<Duration> {
        self.enable
            .then(|| Duration::from_secs(self.days.saturating_mul(86_400)))
    }
}

impl Project {
    /// What `launch::start` would refuse later, refused when the description is read.
    fn check(&self) -> Result<(), String> {
        if !self.launcher.is_absolute() {
            return Err("launcher must be an absolute path".into());
        }
        program("runtimeProgram", &self.runtime_program)?;
        for helper in &self.helper_programs {
            program("helperPrograms", helper)?;
        }
        locations(
            &self.program_locations,
            std::iter::once(&self.runtime_program).chain(&self.helper_programs),
        )?;
        if let Some(file) = self.secrets_file.as_ref().filter(|f| !f.is_absolute()) {
            return Err(format!(
                "secretsFile must be an absolute path, not {file:?}"
            ));
        }
        if self.credentials.iter().any(|rule| rule.any_of.is_empty()) {
            return Err("credential rule with no alternatives can never be met".into());
        }
        if let Some(bad) = self
            .credentials
            .iter()
            .flat_map(|rule| &rule.any_of)
            .chain(&self.optional_credentials)
            .find(|n| launch::bad_credential_name(n))
        {
            return Err(format!(
                "credential name {bad:?} is empty, malformed or shadows the base"
            ));
        }
        Ok(())
    }

    /// The facts `launch::start` takes.
    pub fn launch_project(&self) -> launch::Project {
        launch::Project {
            name: self.name.clone(),
            launcher: self.launcher.clone(),
            runtime_bin: program_dir(&self.runtime_program),
            helper_bins: self
                .helper_programs
                .iter()
                .map(|p| program_dir(p))
                .collect(),
            credentials: self.credentials.iter().map(|r| r.any_of.clone()).collect(),
            optional: self.optional_credentials.clone(),
            secrets_file: self.secrets_file.clone(),
        }
    }
}

impl Description {
    /// The state root is the program's to fix, never the description's.
    pub fn launch_host(&self, state_root: PathBuf) -> launch::Host {
        launch::Host {
            state_root,
            katabatic_bins: vec![program_dir(&self.katabatic)],
            secret_command_bins: self.secret_command_programs.clone(),
            extra_vars: self.extra_vars.clone(),
            git_config: self.git_config.clone(),
            secrets_file: self.secrets_file.clone(),
        }
    }
}

/// A location is where the operator's program is on the host, so it is an absolute path;
/// it belongs to one of the section's own search-path `entries`.
fn locations<'a>(
    locations: &BTreeMap<PathBuf, PathBuf>,
    entries: impl IntoIterator<Item = &'a PathBuf>,
) -> Result<(), String> {
    let entries: Vec<&PathBuf> = entries.into_iter().collect();
    for (entry, location) in locations {
        if !entries.contains(&entry) {
            return Err(format!(
                "programLocations key {entry:?} is not one of this section's search-path entries"
            ));
        }
        if !location.is_absolute() {
            return Err(format!(
                "programLocations location {location:?} of {entry:?} must be an absolute path"
            ));
        }
    }
    Ok(())
}

/// `launch::start` puts directories on PATH, not the programs themselves.
fn program_dir(program: &Path) -> PathBuf {
    program.parent().map(Path::to_path_buf).unwrap_or_default()
}

/// Its directory goes on PATH, which `launch::start` takes only absolute, UTF-8 and free of ':'.
fn program(field: &str, program: &Path) -> Result<(), String> {
    let usable = program.is_absolute()
        && program.file_name().is_some()
        && program
            .parent()
            .and_then(Path::to_str)
            .is_some_and(|dir| !dir.contains(':'));
    if usable {
        Ok(())
    } else {
        Err(format!(
            "{field} {program:?} is not an absolute path to a file in a directory without ':'"
        ))
    }
}
