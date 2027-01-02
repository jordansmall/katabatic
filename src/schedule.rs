//! The scheduling core: events in, actions out. It never waits and never
//! reads a clock; time is a `Duration` since an origin the edge chooses.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::awake::{self, Zone};
use crate::demand::{BlockerState, Held};
use crate::description::Span;
use crate::events::{self, rfc3339};
use crate::report::launcher_text;
use crate::requests::{Kind as RequestKind, Refusal, Request};
use crate::subject::Subject;

pub struct ProjectConfig {
    pub name: String,
    pub enabled: bool,
    /// The Issue Tracker scope the Project's issues live in. Enabled Projects sharing one are
    /// siblings, compared without letter case as the build does for blocker references.
    pub scope: String,
    /// The name of the Issue Tracker the scope belongs to, compared exactly.
    pub tracker: String,
    /// The route of the Project's Issue Tracker, narrowing the scope; empty when it takes the
    /// whole scope, as a blocker's owner must.
    pub route: String,
    /// Whether the Project's Code Forge has pull requests.
    pub has_pull_requests: bool,
    /// Its share of the Pool: a free Slot goes to the lowest running Children
    /// divided by this. A Weight of 0 is taken as 1.
    pub weight: usize,
    /// The most Children it may have running at once; none when absent. A Cap of 0
    /// is taken literally: the Project starts nothing.
    pub cap: Option<usize>,
    /// A longer idle ceiling of the Project's own; the host's applies when it is
    /// absent or shorter.
    pub idle_ceiling: Option<Duration>,
    /// The name of the Model account its Children use; the host's when absent. Only a label:
    /// Projects naming the same one, or none, share one limit.
    pub model_acct: Option<String>,
    /// The Project's own window of the week; empty is always awake. It narrows the host's,
    /// which no Project can widen.
    pub awake_window: Vec<Span>,
}

pub struct Config {
    pub pool_size: usize,
    pub base_interval: Duration,
    /// The longest an idle Project's probe interval grows to.
    pub idle_ceiling: Duration,
    /// The longest a failing Project's probe interval grows to.
    pub backing_off_ceiling: Duration,
    /// How long a Child may hold the starting turn before it passes on.
    pub turn_bound: Duration,
    /// Consecutive failed Children that put a Project into Backing off; 0 is taken as 1.
    pub backing_off_threshold: u32,
    /// The first wait of a Project that is Backing off before its Trial Child.
    pub backing_off_first_wait: Duration,
    /// The wait between a Project's sweeps.
    pub sweep_interval: Duration,
    /// The wait before a Box build that failed is tried again.
    pub check_interval: Duration,
    /// How many Box builds may run at once across the host; 0 is taken as 1.
    pub box_builds: usize,
    /// The Unix time of the instant `at` counts from, which the core cannot read for itself.
    pub wall_origin: Duration,
    /// The longest age a Request may have before it is refused as stale.
    pub requests_max_age: Duration,
    /// The host's window of the week, in `time_zone`; empty is always awake.
    pub awake_window: Vec<Span>,
    // Boxed so `Event::Configured`, which carries `Config`, stays small (clippy `large_enum_variant`).
    pub time_zone: Box<Zone>,
    pub projects: Vec<ProjectConfig>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Recover,
    Security,
    Research,
    Work,
    /// A Child a Handoff carried over whose kind this build does not know: it holds its Slot
    /// but is never demanded, and its end moves no failure count.
    Unknown,
}

impl Kind {
    /// The name the Events and the Program give the kind.
    pub fn name(self) -> &'static str {
        match self {
            Kind::Recover => "recover",
            Kind::Security => "security",
            Kind::Research => "research",
            Kind::Work => "work",
            Kind::Unknown => "unknown",
        }
    }
}

/// How a recover Child settled the issue it recovered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoverOutcome {
    Landed,
    Released,
    Parked,
}

impl RecoverOutcome {
    /// The name the `recover-outcome` and `child-ended` events carry.
    pub fn name(self) -> &'static str {
        match self {
            RecoverOutcome::Landed => "landed",
            RecoverOutcome::Released => "released",
            RecoverOutcome::Parked => "parked",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ChildId(pub u64);

/// How a Child's end reads for its Project's failure count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ending {
    /// Settled `complete`.
    Complete,
    /// Settled `failed`, `ambiguous` or `recoverable` with no note class.
    SettledFailing,
    /// Settled with a budget exhausted, or gave up on a model limit.
    SettledSpent,
    /// Ended with no settle: a claimed Child that exited unsettled, or one with no claim that
    /// failed, had its configuration invalid, exited with an unknown code, was killed by a
    /// signal, or could not be started.
    Failed,
    /// Exited 0 with no claim (lost or already in flight), was asked to stop, found its Box
    /// absent, or was left over from before a restart and ended unwatched.
    Excused,
}

/// The plain facts of how a Child ended, as the Program saw them; the core decides how they
/// count.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChildEnd {
    /// `None` when no settled record for its claim arrived.
    pub settled: Option<Settled>,
    /// The launcher ended after the abort reached it still running.
    pub stopped_on_request: bool,
    pub exit: ChildExit,
    pub claimed: bool,
}

impl ChildEnd {
    /// How the end reads for its Project's failure count. `None` for a Child that found nothing:
    /// the found-nothing rule decides whether that counts.
    pub fn ending(&self) -> Option<Ending> {
        let Some(settled) = self.settled else {
            return match self.exit {
                _ if self.stopped_on_request => Some(Ending::Excused),
                ChildExit::Exited {
                    unclaimed: Some(Unclaimed::StoppedOnRequest | Unclaimed::BoxAbsent),
                    ..
                } => Some(Ending::Excused),
                ChildExit::Exited {
                    unclaimed: Some(Unclaimed::NothingToDo | Unclaimed::NoneDispatchable),
                    ..
                } => None,
                // A clean exit with no claim: the claim was lost or already in flight.
                ChildExit::Exited { code: 0, .. } if !self.claimed => Some(Ending::Excused),
                ChildExit::Unwatched => Some(Ending::Excused),
                _ => Some(Ending::Failed),
            };
        };
        Some(if settled.complete {
            Ending::Complete
        } else if self.stopped_on_request {
            Ending::Excused
        } else if settled.note.is_some() {
            Ending::SettledSpent
        } else {
            Ending::SettledFailing
        })
    }
}

/// What the settled record for a Child's claim said.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settled {
    pub complete: bool,
    pub note: Option<SettleNote>,
}

/// Why a settled record says the issue was given up on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettleNote {
    BudgetExhausted,
    LimitGiveUp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChildExit {
    /// Exited with a code; `unclaimed` is what the code says of a Child that claimed nothing.
    Exited {
        code: i32,
        unclaimed: Option<Unclaimed>,
    },
    /// Ended by a signal.
    Killed,
    /// Ran past its time limit and was stopped.
    TimedOut,
    /// Could not be started.
    NotStarted,
    /// Left over from before a restart: it ended while unwatched, so how is not known.
    Unwatched,
}

/// What a Child that claimed nothing said by its exit code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unclaimed {
    NothingClaimed,
    NothingToDo,
    NoneDispatchable,
    ConfigInvalid,
    StoppedOnRequest,
    BoxAbsent,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Demand {
    pub recover: usize,
    pub security: usize,
    pub research: usize,
    pub work: usize,
}

/// One kind's in-progress issues as a reading found them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InProgress {
    /// No Local trace.
    pub untraced: Vec<String>,
    /// A Local trace and a live launcher.
    pub live: Vec<String>,
    /// A Local trace and no launcher.
    pub stranded: Vec<String>,
}

/// The hold cause the core raises itself; an edge never reports it.
pub const FOREIGN_CLAIM_CAUSE: &str = "foreign-claim";

/// The hold cause for a Project whose Box is not yet made ready; the core raises it itself.
pub const BOX_CAUSE: &str = "box";

/// The hold cause for a Project whose latest Runtime check failed; the core raises it itself.
pub const RUNTIME_CAUSE: &str = "runtime";

/// The hold cause for a Project whose credentials are missing; the core raises it itself, on
/// the edge's word that they are.
pub const CREDENTIALS_CAUSE: &str = "credentials";

/// The hold cause for a Project whose Model account has a Child waiting out a limit; the core
/// raises it itself.
pub const MODEL_ACCOUNT_CAUSE: &str = "model-account";

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ForeignClaim {
    pub issue: String,
    pub kind: Kind,
}

/// An issue in one Project's in-progress lists that a sibling on the same scope traces.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Matched {
    pub issue: String,
    pub sibling: String,
}

/// What the edge found or did about a Project's state directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StateDirectory {
    /// Katabatic created and stamped it in this run.
    Created { stamped_at_unix: u64 },
    /// It already existed with a stamp giving this time.
    Stamped { at_unix: u64 },
    /// It already existed with no stamp.
    Unstamped,
}

/// How a Foreign claim Hold began, as far as the core can tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForeignClaimHistory {
    /// The Hold began at the first clean reading after the core was told it created the directory.
    AlreadyInProgress,
    /// Any other Hold; the stamp's time when the core knows one.
    Other { stamped_at_unix: Option<u64> },
}

/// How a Runtime check ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuntimeCheckResult {
    Passed,
    /// `reason` is opaque to the core.
    Failed {
        reason: String,
    },
}

/// How a Box build ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoxResult {
    Passed,
    Failed,
    TimedOut,
}

impl BoxResult {
    /// The name the `box-built` event carries.
    pub fn name(self) -> &'static str {
        match self {
            BoxResult::Passed => "passed",
            BoxResult::Failed => "failed",
            BoxResult::TimedOut => "timed-out",
        }
    }
}

/// The groups of the Box build queue, in the order they are served.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum BuildGroup {
    BoxAbsent,
    NotReady,
    Failed,
    Routine,
}

/// A Box build that has ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxBuild {
    pub at: Duration,
    pub result: BoxResult,
    /// The file the build's output was written to.
    pub output: String,
}

/// An issue claimed with a Local trace but no launcher.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StrandedClaim {
    pub issue: String,
    pub kind: Kind,
    /// Whether a recover Child will take the claim up. False when the Code Forge
    /// has no pull requests, which leaves the operator to relabel it.
    pub recover: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Timer {
    Probe(String),
    Trial(String),
    Retry(String),
    Turn(ChildId),
    Sweep(String),
    BoxBuild(String),
    RuntimeCheck(String),
    /// The Project's awake state may have changed.
    Window(String),
    /// The Project's pause may have reached its end.
    PauseEnd(String),
}

/// A Child waiting out a limit of its Model account. `reset` is the time it reported, for
/// display only: nothing compares it with a clock.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WaitingChild {
    pub child: ChildId,
    pub reset: Option<String>,
}

/// A pause file as the Program read it: its end on the core's clock, and what the events and
/// the status file say of it. Two looks found the same pause when these are equal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pause {
    pub ends: Duration,
    /// `ends` as the file names it, `YYYY-MM-DDTHH:MM:SSZ` on the wall clock.
    pub ends_stamp: String,
    /// Absent, with `origin`, for a pause this build can read only the end of.
    pub made: Option<String>,
    pub origin: Option<crate::requests::Origin>,
}

/// What came of removing an ended pause.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Removal {
    Removed,
    /// Not removed: the file held this pause instead, or none when it was already gone.
    Left(Option<Pause>),
    /// The file could not be removed; the error as the Program would print it.
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectStatus {
    /// The pause the Project is under; `None` when it is not Paused.
    pub pause: Option<Pause>,
    pub running: usize,
    /// The causes the Project is Held for, sorted; empty when it is not Held.
    pub held: Vec<String>,
    /// Outside the Project's own window or the host's: nothing new starts for it. It is not Held.
    pub asleep: bool,
    /// The Project's Foreign claims, sorted; empty when it has none.
    pub foreign_claims: Vec<ForeignClaim>,
    /// How the Foreign claim Hold began; `None` unless the Project is Held for that cause.
    pub foreign_claim_hold: Option<ForeignClaimHistory>,
    /// The Project's Stranded claims, sorted; empty when it has none. They
    /// never Hold the Project.
    pub stranded_claims: Vec<StrandedClaim>,
    /// `None` before the first reading, while a probe is in flight, or while the Project is disabled.
    pub next_probe: Option<Duration>,
    /// The interval in force: the gap the latest reading timed, or the base since a
    /// reset. A probe already set may stay due on an older, shorter gap, or, after a
    /// rate-limit refusal, at its reset, past this interval. `None` while the Project
    /// is disabled.
    pub probe_interval: Option<Duration>,
    /// The latest probe failed. The Project is not Held for it.
    pub probe_failing: bool,
    /// The latest sweep failed. The Project is not Held for it.
    pub sweep_failing: bool,
    /// Found-nothing exits in a row with no claim by the Project's Children
    /// between, leaving recover and security Children out.
    pub empty_exits: u32,
    /// Consecutive failed Children, counted in the order their endings arrived.
    pub failures: u32,
    /// The Project starts only Trial Children until a non-recover Child completes.
    pub backing_off: bool,
    /// When the Trial Child may start; set while Backing off with no Trial running.
    pub next_trial: Option<Duration>,
    /// The Project's latest Box build, whatever its result; `None` before the first ends.
    pub last_box_build: Option<BoxBuild>,
    /// When the next Box build falls due; `None` while a build runs.
    pub next_box_build: Option<Duration>,
    /// When the Project's latest Runtime check ended, whatever its result; `None` before the first ends.
    pub last_runtime_check: Option<Duration>,
    /// The reason of the failing check while the Project is Held for its Runtime; opaque to the
    /// core.
    pub runtime_hold: Option<String>,
    /// The full cause while the Project is Held for credentials; `None` otherwise.
    pub credentials_hold: Option<events::HeldCause>,
    /// The latest reading's counts; `None` before the first, which a count of zero is not.
    pub demand: Option<Demand>,
    /// The latest reading's External blockers, sorted, each named for its owner.
    pub external_blockers: Vec<events::BlockedIssue>,
    /// The latest reading's count of issues held by a blocker on the Project's own route.
    pub held_on_route: u64,
    /// The Project's running Children waiting out a limit, in start order.
    pub waiting: Vec<WaitingChild>,
    /// The Weight the rules divide by, never below 1; `None` while the Project is disabled.
    pub weight: Option<usize>,
    /// The most Children it may run at once; `None` when it has no Cap or is disabled.
    pub cap: Option<usize>,
}

/// Why a probe gave no counts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProbeFailure {
    /// The probe ran but gave no counts. `output` is its kept output file as text, opaque to the
    /// core.
    Failed {
        cause: ProbeCause,
        output: Option<String>,
    },
    /// The Issue Tracker refused the probe for its rate limit, whether or not it said when the
    /// limit resets.
    RateLimited {
        /// When the limit resets, on the same clock as the event's `at`; `None` for no time or one
        /// already passed.
        reset: Option<Duration>,
        /// The reset as the Issue Tracker said it, already RFC 3339 text, for the event only.
        said: Option<String>,
        output: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProbeCause {
    /// `class` and `message` are the launcher's own words, unclipped.
    Exited {
        code: Option<i32>,
        signal: Option<i32>,
        class: Option<String>,
        message: Option<String>,
    },
    TimedOut {
        time_limit: Duration,
    },
    Undecodable,
}

pub enum Event {
    Configured {
        config: Config,
        at: Duration,
    },
    Reading {
        project: String,
        at: Duration,
        /// The time up to which this reading has seen claims: when its probe began.
        seen: Duration,
        demand: Demand,
        /// One entry per issue-backed kind; a missing kind has none in progress.
        in_progress: BTreeMap<Kind, InProgress>,
        /// Issues waiting on an External blocker, as the probe listed them.
        held: Vec<Held>,
        /// Issues waiting on a blocker on the Project's own route.
        held_on_route: u64,
    },
    /// A probe that gave no counts: the Issue Tracker could not be asked.
    ProbeFailed {
        project: String,
        at: Duration,
        /// As `Reading`'s `seen`, so a late failure is dropped the same way.
        seen: Duration,
        failure: ProbeFailure,
    },
    /// A probe gave counts. It comes just ahead of the `Reading` carrying them.
    ProbeAnswered {
        project: String,
        at: Duration,
    },
    /// The edge could not read a Project's credentials, by a probe or by a Child about to start,
    /// so nothing was asked.
    CredentialsMissing {
        project: String,
        need: Vec<Vec<String>>,
        files: Vec<events::CredentialFile>,
        at: Duration,
    },
    ChildStarted {
        child: ChildId,
        at: Duration,
    },
    /// A Child began waiting out a limit of its Model account. `reset` is the time it reported,
    /// kept for display only: the core never compares it with anything.
    WaitingOutALimit {
        child: ChildId,
        at: Duration,
        reset: Option<String>,
    },
    /// A Child stopped waiting: it runs its Box again.
    WaitingOutALimitEnded {
        child: ChildId,
        at: Duration,
    },
    ChildClaimed {
        child: ChildId,
        at: Duration,
        subject: Subject,
    },
    /// A Child reported a recover settle of `issue`; the core's own kind decides whether it is an
    /// outcome. The edge sends it just before `ChildEnded`, and also while the program is stopping.
    RecoverSettled {
        child: ChildId,
        issue: String,
        outcome: RecoverOutcome,
        at: Duration,
    },
    /// A Child exited without a claim, having found nothing to do or nothing dispatchable. The
    /// edge sends it just before `ChildEnded`.
    ChildFoundNothing {
        child: ChildId,
        at: Duration,
    },
    /// A Child exited because its Box is absent; spindrift exits so before any claim. The edge
    /// sends it just before `ChildEnded`, so the Hold is in place before the next start is
    /// weighed.
    ChildBoxAbsent {
        child: ChildId,
        at: Duration,
    },
    /// The plain facts of how a Child ended; the core reads them for its Project's failure count.
    /// The edge sends it just before `ChildEnded`, or before `ChildNotStarted` for a Child it
    /// could not start.
    ChildEndReported {
        child: ChildId,
        end: ChildEnd,
        at: Duration,
    },
    ChildEnded {
        child: ChildId,
        at: Duration,
    },
    /// The edge could not start the Child at all, so it never ran.
    ChildNotStarted {
        child: ChildId,
        at: Duration,
    },
    TimerFired {
        timer: Timer,
        at: Duration,
    },
    Held {
        project: String,
        cause: String,
        at: Duration,
    },
    HoldEnded {
        project: String,
        cause: String,
        at: Duration,
    },
    /// The edge reports the state directory it found or created for a Project.
    StateDirectory {
        project: String,
        directory: StateDirectory,
        at: Duration,
    },
    /// A sweep the core asked for ran to success.
    Swept {
        project: String,
        at: Duration,
    },
    /// The edge reports a sweep that failed, including one that could not be started.
    SweepFailed {
        project: String,
        at: Duration,
        /// The sweep's kept output file as text, opaque to the core; `None` when it never started.
        output: Option<String>,
    },
    /// A Runtime check the core asked for has ended.
    RuntimeChecked {
        project: String,
        result: RuntimeCheckResult,
        at: Duration,
    },
    /// A Box build the core asked for has ended; `output` is its output file, opaque to the core.
    BoxBuilt {
        project: String,
        result: BoxResult,
        output: String,
        /// Whole seconds the build ran, for the `box-built` event.
        seconds: u64,
        at: Duration,
    },
    /// From then the core starts no Child; the current starting turn still ends as usual. When
    /// it is sent, and what follows, is the Lifecycle spec's: the core only offers it.
    StopStarting {
        at: Duration,
    },
    /// Sent only after `StopStarting`, when the edge took back its stop because the replacement
    /// did not happen. While stopped the edge ended every probe and sweep the core had asked for
    /// and dropped every non-Turn timer that fired and every reading and sweep result, so the
    /// core heard none of them. The core starts again: it treats those probes and sweeps as gone,
    /// probes every Project afresh, sets a timer for each due time it holds, then starts
    /// whatever is due. Failure counts, Holds and Backing off are kept.
    ResumeStarting {
        at: Duration,
    },
    /// A Request, taken up by the program. The core answers it with a `RequestAccepted` or
    /// `RequestRefused` record.
    Request {
        request: Request,
        /// The running Child the program holds under an abort Request's target; `None` for any
        /// other kind, or when it holds no Child by that identity.
        child: Option<ChildId>,
        /// How long ago the Request was made, as the program observed it; `None` when it was
        /// made after now, by a clock ahead of this one.
        age: Option<Duration>,
        at: Duration,
    },
    /// A Request file the program removed but could not read as a Request. `request` is the
    /// file's stem, which names the Request. The core does not read `at`; it is carried because
    /// every event says when it happened.
    RequestUnreadable {
        request: String,
        at: Duration,
    },
    /// On each look, the pause file found for an enabled Project, or none.
    PauseLooked {
        project: String,
        pause: Option<Pause>,
        at: Duration,
    },
    /// What came of an `Action::RemovePause`.
    PauseRemoved {
        project: String,
        removal: Removal,
        at: Duration,
    },
}

/// An event the Program finishes because it adds facts the core does not hold, plus
/// `ClaimsMatched`, which names no library event. The core describes every other event
/// completely and publishes it as `Action::Publish`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Record {
    /// The Program adds the Child's id, its log, the Pin, the Spindrift version, the
    /// configuration revision and the Model account from the build, and the Slot it holds the
    /// Child in.
    ChildStarted {
        child: ChildId,
        project: String,
        kind: Kind,
        slot: usize,
    },
    /// The Program adds the Child's Project, Slot and id.
    TurnExpired { child: ChildId },
    /// A clean reading of `project` found these issues matched with a sibling for the first
    /// time; neither Project is Held. The Program writes nothing for it.
    ClaimsMatched {
        project: String,
        matched: Vec<Matched>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    WriteEvent(Record),
    /// A library event the core describes completely, written as it stands.
    Publish(Box<events::Event>),
    /// Asks the Child to abort as a whole-host stop would: the program sends whichever of the two
    /// stop signals it has not yet sent.
    AbortChild {
        child: ChildId,
    },
    StartChild {
        child: ChildId,
        project: String,
        kind: Kind,
        slot: usize,
    },
    Probe {
        project: String,
    },
    BuildBox {
        project: String,
    },
    CheckRuntime {
        project: String,
    },
    Sweep {
        project: String,
    },
    SetTimer {
        timer: Timer,
        at: Duration,
    },
    /// Removes the Project's pause file only if it still holds `pause`, and answers with
    /// `Event::PauseRemoved`.
    RemovePause {
        project: String,
        pause: Pause,
    },
    /// The Program prints `katabatic: cannot remove the ended pause of {project}: {error}` to
    /// stderr.
    PauseStuck {
        project: String,
        error: String,
    },
}

/// What a Project's latest reading said, for the changes it writes. Kept apart from
/// `ProjectState` for the same reason as `Reports`: a stale reading still moves it.
struct LatestReading {
    demand: Demand,
    blockers: Vec<events::BlockedIssue>,
    held_on_route: u64,
}

fn owners_of(projects: &[ProjectConfig]) -> Vec<Owner> {
    projects
        .iter()
        .filter(|p| p.enabled)
        .map(|p| Owner {
            name: p.name.clone(),
            tracker: p.tracker.clone(),
            scope: p.scope.clone(),
            route: p.route.clone(),
        })
        .collect()
}

/// An enabled Project as far as naming a blocker's owner needs it. A disabled Project reaches the
/// core by name alone, so a disabled owner cannot be recognised.
struct Owner {
    name: String,
    tracker: String,
    scope: String,
    route: String,
}

/// The held list as written to the event and the status. Sorted by issue then blocker as text (so
/// `10` comes before `7`), so a probe that lists the same set in another order is not a change.
fn blocked_issues(owners: &[Owner], project: &str, held: Vec<Held>) -> Vec<events::BlockedIssue> {
    let mut blocked: Vec<events::BlockedIssue> = held
        .into_iter()
        .map(|h| events::BlockedIssue {
            project: owning_project(owners, project, &h.blocker),
            issue: launcher_text(&h.issue),
            blocker: launcher_text(&h.blocker),
            state: match h.state {
                BlockerState::Open => "open",
                BlockerState::Unreadable => "unreadable",
            }
            .into(),
            error: h.error.as_deref().map(launcher_text),
        })
        .collect();
    blocked.sort_by(|a, b| (&a.issue, &a.blocker).cmp(&(&b.issue, &b.blocker)));
    blocked
}

/// The Project a blocker reference points at. A reference carries no labels, so only a Project
/// whose route is its whole scope is certain to hold the issue; one with a narrower route is
/// never named. The holder is never named as the owner of its own External blocker. A reference
/// is `owner/repo#N`, `#N`, a bare number, or a Jira key `KEY-N`; any other form names nobody.
/// Scopes compare without letter case, as GitHub and Jira compare them.
fn owning_project(owners: &[Owner], holder: &str, blocker: &str) -> Option<String> {
    if blocker.contains("://") {
        return None;
    }
    let held_by = owners.iter().find(|o| o.name == holder)?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let scope = match blocker.rsplit_once('#') {
        Some((repo, n)) if digits(n) && repo.is_empty() => held_by.scope.as_str(),
        Some((repo, n)) if digits(n) && repo.contains('/') => repo,
        Some(_) => return None,
        None if digits(blocker) => held_by.scope.as_str(),
        None => match blocker.rsplit_once('-') {
            Some((key, n)) if digits(n) && !key.is_empty() => key,
            _ => return None,
        },
    };
    let mut candidates = owners.iter().filter(|o| {
        o.tracker == held_by.tracker
            && o.scope.eq_ignore_ascii_case(scope)
            && o.route.is_empty()
            && o.name != holder
    });
    match (candidates.next(), candidates.next()) {
        (Some(only), None) => Some(only.name.clone()),
        _ => None,
    }
}

/// What the core has published about a Project's probes and sweeps. Kept apart from
/// `ProjectState` so a reload that disables the Project, or a result for a Project the
/// core does not schedule, neither forgets nor repeats a report.
#[derive(Default)]
struct Reports {
    /// A failing period is open: a probe failure was published and no answer has come
    /// since. Unlike `ProjectState::failing`, a stale failure opens it too, and a refusal
    /// leaves it alone.
    probe_failure_open: bool,
    /// The latest probe was refused for the rate limit; a repeat is not published again.
    refused: bool,
    /// A sweep failure was published and no sweep has succeeded since.
    sweep_failed: bool,
}

#[derive(Default)]
struct ProjectState {
    has_pull_requests: bool,
    weight: usize,
    cap: Option<usize>,
    recover: usize,
    security: usize,
    research: usize,
    work: usize,
    read_at: Duration,
    next_probe: Option<Duration>,
    /// The `next_probe` that is a credentials re-ask: an early probe or an accepted Request does
    /// not take it, since that would shorten the base interval it is meant to keep.
    reask_due: Option<Duration>,
    next_sweep: Option<Duration>,
    /// A sweep was asked for and its result has not come back.
    sweeping: bool,
    /// The latest sweep failed; only a sweep that succeeds ends it.
    sweep_failing: bool,
    /// The interval in force: the gap the latest reading timed, or the base since a
    /// reset. A probe already set may stay due on an older, shorter gap.
    interval: Duration,
    /// The last reading was empty and nothing has reset `interval` since, so the
    /// next empty reading doubles it.
    growing: bool,
    /// The latest reading showed Demand while the Pool was full, so `interval` is the ceiling.
    slowed: bool,
    /// The latest reading was a failed probe. Only a successful reading ends it,
    /// and until then a Child's exit leaves `interval` alone.
    failing: bool,
    /// `failing`, and the Issue Tracker refused the latest probe for its rate limit.
    rate_limited: bool,
    /// `None` means the host's ceiling applies; an own value is taken only when
    /// longer.
    idle_ceiling: Option<Duration>,
    model_acct: Option<String>,
    awake_window: Vec<Span>,
    /// Outside its own window or the host's; kept in step with them by `sync_window`.
    asleep: bool,
    /// The pause it is under; `None` when it is not Paused. A Paused Project starts no Child and
    /// is not probed, while its Children and sweeps go on. Kept apart from `asleep` and from
    /// Backing off, which a pause leaves as they are.
    pause: Option<Pause>,
    /// The ended pause an `Action::RemovePause` is out for. Looks and the pause timer are
    /// ignored until `Event::PauseRemoved` answers. It may differ from `pause`, or be set while
    /// the Project is not Paused.
    removing: Option<Pause>,
    /// When the timer for its next window change fires; `None` when neither window changes.
    window_due: Option<Duration>,
    stranded: BTreeSet<(String, Kind)>,
    scope: String,
    tracker: String,
    /// Every issue the latest clean reading listed live or stranded, of any kind. Kept
    /// whatever its age, so siblings on the same scope do not claim them as Foreign.
    traced: BTreeSet<String>,
    /// Every issue the latest clean reading listed in any group, traced or not.
    listed: BTreeSet<String>,
    /// Kinds whose latest Child found nothing, with its exit time. Only a reading that
    /// began after the exit and shows Demand for the kind lifts one.
    spent: BTreeMap<Kind, Duration>,
}

impl ProjectState {
    fn ceiling(&self, host: Duration, base: Duration) -> Duration {
        self.idle_ceiling
            .map_or(host, |own| own.max(host))
            .max(base)
    }

    /// Returns the new due time when a probe set further off than `soon`
    /// (the lengthened `at + base`) is pulled in; the core cannot cancel the
    /// older timer, which then fires to no effect.
    fn reset_interval(&mut self, base: Duration, soon: Duration) -> Option<Duration> {
        self.interval = base;
        self.growing = false;
        self.slowed = false;
        match self.next_probe {
            Some(due) if soon < due => {
                self.next_probe = Some(soon);
                Some(soon)
            }
            _ => None,
        }
    }
}

/// A Project that is Backing off: it waits `wait` between a failure and its next
/// Trial Child, which may start from `due`.
struct BackOff {
    wait: Duration,
    due: Duration,
    /// The Trial Child while it runs; nothing else starts for the Project meanwhile.
    trial: Option<ChildId>,
}

struct Child {
    id: ChildId,
    project: String,
    kind: Kind,
    slot: usize,
    started_at: Duration,
    claimed_at: Option<Duration>,
    /// The issue it claimed, stamped with `claimed_at`.
    issue: Option<String>,
    ended_at: Option<Duration>,
    /// Set by `ChildFoundNothing`, consumed by the first `ChildEnded`.
    found_nothing: bool,
    /// Set by `ChildEndReported`, consumed by the first `ChildEnded`.
    ending: Option<Ending>,
    /// Its starting turn expired, which already counted as its failure.
    expired: bool,
    /// Its Project's Model account when it started: the Project may be reconfigured or
    /// disabled while the Child runs, and the limit is the account's.
    acct: Option<String>,
    /// It is waiting out a limit of `account`, whatever model it was using.
    waiting: bool,
    /// The reset time it reported, for display only.
    reset: Option<String>,
}

impl Child {
    /// Takes its ending for the failure count: a failing ending of a Child whose turn
    /// expired is left out, as a Child counts as at most one failure.
    fn counted_ending(&mut self) -> Option<Ending> {
        let ending = self.ending.take()?;
        let failing = matches!(ending, Ending::SettledFailing | Ending::Failed);
        (!(self.expired && failing)).then_some(ending)
    }
}

/// See `Core::empty_exits`.
#[derive(Default)]
struct EmptyRuns {
    exits: Vec<Duration>,
    latest_claim: Option<Duration>,
}

/// Where the core gets a random amount. Each draw is read as a fraction of
/// `u32::MAX`: 0 is the smallest, `u32::MAX` the largest.
pub trait Source {
    fn draw(&mut self) -> u32;
}

/// The Hold cause of the Foreign claims in `claims`: the Hold's history, and when another
/// holder stamped the directory, that time as the Events write it.
pub fn foreign_claim_cause<'a>(
    claims: impl IntoIterator<Item = &'a ForeignClaim>,
    history: ForeignClaimHistory,
) -> events::HeldCause {
    let (history, stamped_at) = match history {
        ForeignClaimHistory::AlreadyInProgress => ("already-in-progress", None),
        ForeignClaimHistory::Other { stamped_at_unix } => (
            "not-katabatic",
            stamped_at_unix
                .and_then(|at| UNIX_EPOCH.checked_add(Duration::from_secs(at)))
                .and_then(rfc3339),
        ),
    };
    events::HeldCause::ForeignClaim {
        issues: claimed_issues(claims),
        history: history.into(),
        stamped_at,
    }
}

fn claimed_issues<'a>(
    claims: impl IntoIterator<Item = &'a ForeignClaim>,
) -> Vec<events::ClaimedIssue> {
    claims
        .into_iter()
        .map(|c| events::ClaimedIssue {
            kind: c.kind.name().into(),
            issue: c.issue.clone(),
        })
        .collect()
}

fn box_held(project: String) -> Action {
    Action::Publish(Box::new(events::Event::Held {
        project,
        cause: events::HeldCause::Box.into(),
    }))
}

fn accepted(request: Request) -> Action {
    Action::Publish(Box::new(events::Event::RequestAccepted {
        request: request.id,
        kind: request.kind.into(),
        target: request.target,
        origin: request.origin.into(),
    }))
}

pub(crate) fn probe_failure_event(project: &str, failure: &ProbeFailure) -> events::Event {
    let project = project.to_string();
    match failure {
        ProbeFailure::Failed { cause, output } => {
            let (cause, code, signal, class, message, time_limit_seconds) = match cause {
                ProbeCause::Exited {
                    code,
                    signal,
                    class,
                    message,
                } => (
                    "exited",
                    *code,
                    *signal,
                    class.as_deref().map(launcher_text),
                    message.as_deref().map(launcher_text),
                    None,
                ),
                ProbeCause::TimedOut { time_limit } => (
                    "timed-out",
                    None,
                    None,
                    None,
                    None,
                    Some(time_limit.as_secs()),
                ),
                ProbeCause::Undecodable => ("undecodable", None, None, None, None, None),
            };
            events::Event::ProbeFailed {
                project,
                cause: cause.into(),
                code,
                signal,
                class,
                message,
                time_limit_seconds,
                output: output.clone(),
            }
        }
        ProbeFailure::RateLimited { said, output, .. } => events::Event::ProbeRateLimited {
            project,
            reset: said.clone(),
            output: output.clone(),
        },
    }
}

/// A Request file that could not be read has no kind, target or origin to report.
fn refused_unreadable(request: String) -> Action {
    Action::Publish(Box::new(events::Event::RequestRefused {
        request,
        kind: None,
        target: None,
        origin: None,
        reason: Refusal::Unreadable.into(),
    }))
}

fn refused(request: Request, reason: Refusal) -> Action {
    Action::Publish(Box::new(events::Event::RequestRefused {
        request: request.id,
        kind: Some(request.kind.into()),
        target: Some(request.target),
        origin: Some(request.origin.into()),
        reason: reason.into(),
    }))
}

/// When a repeated wait begun at `at` falls due. Every repeated wait goes
/// through here so none skips the draw.
fn due_after(source: &mut dyn Source, at: Duration, wait: Duration) -> Duration {
    at.saturating_add(lengthened(source, wait))
}

/// A wait made up to a quarter longer by a draw.
fn lengthened(source: &mut dyn Source, wait: Duration) -> Duration {
    let nanos = wait.as_nanos();
    let extra = nanos / 4 * u128::from(source.draw()) / u128::from(u32::MAX);
    from_nanos(nanos + extra)
}

/// Places a Project's first probe as after a start: a point within one base interval,
/// at once when the draw is zero.
fn place_probe(
    source: &mut dyn Source,
    base: Duration,
    state: &mut ProjectState,
    project: &str,
    at: Duration,
) -> Action {
    let offset = within(source, base);
    if offset.is_zero() {
        state.next_probe = None;
        return Action::Probe {
            project: project.to_string(),
        };
    }
    let due = at.saturating_add(offset);
    state.next_probe = Some(due);
    Action::SetTimer {
        timer: Timer::Probe(project.to_string()),
        at: due,
    }
}

/// A point within `span`, placed by a draw: none of it at the smallest, all of it at the largest.
fn within(source: &mut dyn Source, span: Duration) -> Duration {
    from_nanos(span.as_nanos() * u128::from(source.draw()) / u128::from(u32::MAX))
}

/// Wait arithmetic is done in u128 nanoseconds so it cannot overflow; saturates at
/// `Duration::MAX`.
fn from_nanos(nanos: u128) -> Duration {
    let Ok(secs) = u64::try_from(nanos / 1_000_000_000) else {
        return Duration::MAX;
    };
    Duration::new(secs, (nanos % 1_000_000_000) as u32)
}

/// A Child already running, handed over by the Katabatic this core replaces.
/// `child` is the id the old core gave it: the edge reports its claim and end by it.
/// `waiting` is whether it is Waiting out a limit; its Model account is limited from the start.
/// `account` is the Model account the Child started under (`None` is the host's), not the one
/// its Project has in the new description.
/// The caller gives each Handed Child its own `child` and its own `slot`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Handed {
    pub child: ChildId,
    pub project: String,
    pub kind: Kind,
    pub slot: usize,
    pub claimed: bool,
    /// The Issue the Child claimed; only read when `claimed`.
    pub issue: Option<String>,
    pub waiting: bool,
    pub acct: Option<String>,
}

pub struct Core {
    source: Box<dyn Source>,
    base_interval: Duration,
    idle_ceiling: Duration,
    backing_off_ceiling: Duration,
    turn_bound: Duration,
    pool_size: usize,
    children: Vec<Child>,
    projects: BTreeMap<String, ProjectState>,
    /// Kept apart from `projects`: disabling a Project must not release it,
    /// and a hold may be reported before the Project is enabled.
    holds: BTreeMap<String, BTreeSet<String>>,
    /// What each Project Held for credentials was told is missing; kept by `CredentialsMissing` and
    /// released by the ProbeAnswered that ends the Hold. A Hold with that cause sent as a bare
    /// `Event::Held` gets no entry, so does not release itself. Survives disabling, like `holds`.
    credentials_held: BTreeMap<String, events::HeldCause>,
    /// Per Project, when it last started a Child. Survives disabling, like `holds`;
    /// kept here, not read off the Children, because a reading prunes ended ones.
    last_starts: BTreeMap<String, Duration>,
    /// Per Project, the counted found-nothing exits and the latest claim seen, recover
    /// Children left out. Events may arrive out of stamp order, so a claim drops only the
    /// exits stamped at or before it, and an exit stamped at or before a seen claim is
    /// not counted. Survives disabling, like `last_starts`.
    empty_exits: BTreeMap<String, EmptyRuns>,
    /// Per Project, consecutive failed Children. Survives disabling, like `empty_exits`.
    failures: BTreeMap<String, u32>,
    /// Per Project, when it may next start a Child after a counted failure. Cleared by a
    /// Complete ending and a new configuration, like `failures`.
    retry_at: BTreeMap<String, Duration>,
    /// Projects that start no Child but a Trial Child, until one completes.
    backing_off: BTreeMap<String, BackOff>,
    backing_off_threshold: u32,
    backing_off_first_wait: Duration,
    sweep_interval: Duration,
    check_interval: Duration,
    box_builds: usize,
    /// The configured Projects in configuration order, which `projects` does not keep: the
    /// order Box builds are handed out in.
    box_order: Vec<String>,
    /// When each Project's next Box build falls due; an entry only while no build runs. One
    /// past due waits here, overdue, for a free build place.
    box_due: BTreeMap<String, Duration>,
    /// When each enabled Project is next asked for a Runtime check.
    runtime_due: BTreeMap<String, Duration>,
    /// Enabled Projects whose latest Runtime check passed; a Box is built only for these.
    runtime_passing: BTreeSet<String>,
    /// Projects whose Runtime check was asked for and has not ended. Kept through a disable:
    /// the result of a check asked before it still arrives, and only then is another asked.
    runtime_checking: BTreeSet<String>,
    /// Projects whose ended pause could not be removed and were reported for it, so a look that
    /// finds it again does not report it every time.
    pause_stuck: BTreeSet<String>,
    /// When each Project's latest Runtime check ended. Kept through a disable, as `runtime_held` is.
    last_runtime_check: BTreeMap<String, Duration>,
    /// The undrawn retry wait a Project's last failed build was given; absent once a build
    /// passes, a new configuration arrives, or the core starts.
    box_wait: BTreeMap<String, Duration>,
    last_box_build: BTreeMap<String, BoxBuild>,
    /// Kept apart from `projects` for the same reason as `holds`.
    foreign: BTreeMap<String, BTreeSet<ForeignClaim>>,
    /// How each current Foreign claim Hold began; has an entry exactly when `foreign` does.
    foreign_history: BTreeMap<String, ForeignClaimHistory>,
    /// Issues currently matched between two Projects, as (issue, lower name, higher name);
    /// only a clean reading of either Project replaces its pairs.
    matched: BTreeSet<(String, String, String)>,
    /// The stamp time of the latest state directory reported per Project, if it had one.
    /// Neither this nor `fresh` is pruned when a Project is disabled or removed: a Project re-added
    /// later still has its first clean reading after `Created` counted as such.
    stamps: BTreeMap<String, Option<u64>>,
    /// Per Project, what was published about its probes and sweeps. Not pruned when a Project
    /// is disabled, so the reports survive a reload and cover Projects the core does not schedule.
    reports: BTreeMap<String, Reports>,
    /// Each Project's latest reading, whatever its age; kept for a Project the core does not
    /// schedule too, as the Program wrote these changes for any name it read.
    latest: BTreeMap<String, LatestReading>,
    /// The enabled Projects a blocker reference is matched against.
    owners: Vec<Owner>,
    /// Projects whose state directory was just created and have had no clean reading since.
    fresh: BTreeSet<String>,
    next_child: u64,
    /// Projects Held for their Box, kept apart from the `holds` an edge reports. A disable leaves
    /// a Box Hold in place; enabling a Project raises one only if it is not already Held.
    box_held: BTreeSet<String>,
    /// Projects Held for their Runtime, each with the reason of the check that failed. Kept
    /// through a disable like `box_held`: the Hold is recorded as begun until a check passes.
    runtime_held: BTreeMap<String, String>,
    /// Projects a Child found with no Box; their build goes first in the queue.
    box_absent: BTreeSet<String>,
    /// Projects whose Box build was asked for and has not ended.
    box_building: BTreeSet<String>,
    /// Running builds asked before their Project was disabled. They still take a build place and
    /// their Project cannot be built again until they end, but their end changes no Hold.
    box_stale: BTreeSet<String>,
    /// The one Child, Pool-wide, between its start and its claim or exit.
    starting: Option<ChildId>,
    /// Set by `StopStarting`; only `ResumeStarting` clears it.
    stopping: bool,
    /// The Unix time of the instant `at` counts from.
    wall_origin: Duration,
    /// The longest age a Request may have before it is refused as stale.
    requests_max_age: Duration,
    host_window: Vec<Span>,
    zone: Box<Zone>,
}

impl Core {
    pub fn new(
        config: Config,
        at: Duration,
        source: Box<dyn Source>,
        handed: Vec<Handed>,
    ) -> (Core, Vec<Action>) {
        Core::new_paused(config, at, source, handed, &BTreeMap::new())
    }

    /// `new` with Projects already Paused, each until its time on the core's clock. A pause must
    /// be given here rather than as an `Event::Paused` after, which would come once the first
    /// probe was already asked for.
    pub fn new_paused(
        config: Config,
        at: Duration,
        source: Box<dyn Source>,
        handed: Vec<Handed>,
        pauses: &BTreeMap<String, Pause>,
    ) -> (Core, Vec<Action>) {
        let mut core = Core {
            source,
            base_interval: config.base_interval,
            idle_ceiling: config.idle_ceiling,
            backing_off_ceiling: config.backing_off_ceiling,
            turn_bound: config.turn_bound,
            pool_size: config.pool_size,
            children: Vec::new(),
            projects: BTreeMap::new(),
            holds: BTreeMap::new(),
            credentials_held: BTreeMap::new(),
            last_starts: BTreeMap::new(),
            empty_exits: BTreeMap::new(),
            failures: BTreeMap::new(),
            retry_at: BTreeMap::new(),
            backing_off: BTreeMap::new(),
            backing_off_threshold: config.backing_off_threshold.max(1),
            backing_off_first_wait: config.backing_off_first_wait,
            sweep_interval: config.sweep_interval,
            check_interval: config.check_interval,
            box_builds: config.box_builds,
            box_order: config.projects.iter().map(|p| p.name.clone()).collect(),
            box_due: BTreeMap::new(),
            runtime_due: BTreeMap::new(),
            runtime_passing: BTreeSet::new(),
            runtime_checking: BTreeSet::new(),
            pause_stuck: BTreeSet::new(),
            last_runtime_check: BTreeMap::new(),
            box_wait: BTreeMap::new(),
            last_box_build: BTreeMap::new(),
            foreign: BTreeMap::new(),
            box_held: BTreeSet::new(),
            runtime_held: BTreeMap::new(),
            box_absent: BTreeSet::new(),
            box_building: BTreeSet::new(),
            box_stale: BTreeSet::new(),
            foreign_history: BTreeMap::new(),
            matched: BTreeSet::new(),
            stamps: BTreeMap::new(),
            reports: BTreeMap::new(),
            latest: BTreeMap::new(),
            owners: owners_of(&config.projects),
            fresh: BTreeSet::new(),
            next_child: 0,
            starting: None,
            stopping: false,
            wall_origin: config.wall_origin,
            requests_max_age: config.requests_max_age,
            host_window: config.awake_window,
            zone: config.time_zone,
        };
        debug_assert!(
            handed.iter().enumerate().all(|(i, h)| handed[..i]
                .iter()
                .all(|e| e.child != h.child && e.slot != h.slot)),
            "handed Children share an id or a Slot"
        );
        // Handed ids stay in use, so new ones start past them.
        core.next_child = handed
            .iter()
            .map(|h| {
                h.child
                    .0
                    .checked_add(1)
                    .expect("handed id leaves room for new ones")
            })
            .max()
            .unwrap_or(0);
        core.children = handed
            .into_iter()
            .map(|h| Child {
                id: h.child,
                kind: h.kind,
                slot: h.slot,
                started_at: at,
                claimed_at: h.claimed.then_some(at),
                issue: h.issue.filter(|_| h.claimed),
                ended_at: None,
                found_nothing: false,
                ending: None,
                expired: false,
                acct: h.acct,
                waiting: h.waiting,
                reset: None,
                project: h.project,
            })
            .collect();
        let mut actions = core.enable(&config.projects, pauses, at);
        actions.extend(core.start_due_builds(at));
        let actions = core.with_acct_records(&BTreeSet::new(), actions);
        (core, actions)
    }

    /// The other enabled Projects sharing this Project's scope on the same Issue Tracker.
    fn sibling_names(&self, project: &str) -> BTreeSet<String> {
        let Some(own) = self.projects.get(project) else {
            return BTreeSet::new();
        };
        self.projects
            .iter()
            .filter(|(name, other)| {
                name.as_str() != project
                    && other.tracker == own.tracker
                    && other.scope.eq_ignore_ascii_case(&own.scope)
            })
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// What `project` traces, whatever the kind: its latest reading's live and stranded
    /// issues and what its running Children have claimed since.
    fn traced_by(&self, project: &str) -> BTreeSet<String> {
        let read = self
            .projects
            .get(project)
            .into_iter()
            .flat_map(|state| state.traced.iter().cloned());
        let claimed = self
            .children
            .iter()
            .filter(|c| c.ended_at.is_none() && c.project == project)
            .filter_map(|c| c.issue.clone());
        read.chain(claimed).collect()
    }

    /// Replaces the pairs involving `project` after its clean reading: an issue one of two
    /// siblings lists and the other traces. Returns the ones not matched before, each with
    /// the sibling it is matched with.
    fn rematch(
        &mut self,
        project: &str,
        siblings: &BTreeMap<String, BTreeSet<String>>,
    ) -> Vec<Matched> {
        let own_traced = self.traced_by(project);
        let mut found = BTreeSet::new();
        for (sibling, theirs_traced) in siblings {
            let (Some(own), Some(theirs)) =
                (self.projects.get(project), self.projects.get(sibling))
            else {
                continue;
            };
            let issues = own
                .listed
                .intersection(theirs_traced)
                .chain(theirs.listed.intersection(&own_traced));
            found.extend(issues.map(|issue| Matched {
                issue: issue.clone(),
                sibling: sibling.clone(),
            }));
        }
        let key = |m: &Matched| {
            let (low, high) = if project <= m.sibling.as_str() {
                (project.to_string(), m.sibling.clone())
            } else {
                (m.sibling.clone(), project.to_string())
            };
            (m.issue.clone(), low, high)
        };
        let fresh = found
            .iter()
            .filter(|m| !self.matched.contains(&key(m)))
            .cloned()
            .collect();
        self.matched
            .retain(|(_, low, high)| low != project && high != project);
        self.matched.extend(found.iter().map(key));
        fresh
    }

    /// Probes each enabled Project not yet known, once however often it is listed.
    /// A known Project only has its scope, Code Forge flag, weight, Cap and idle ceiling
    /// refreshed.
    fn enable(
        &mut self,
        projects: &[ProjectConfig],
        pauses: &BTreeMap<String, Pause>,
        at: Duration,
    ) -> Vec<Action> {
        let mut actions = Vec::new();
        for p in projects.iter().filter(|p| p.enabled) {
            if let Some(known) = self.projects.get_mut(&p.name) {
                known.has_pull_requests = p.has_pull_requests;
                known.scope = p.scope.clone();
                known.tracker = p.tracker.clone();
                known.weight = p.weight.max(1);
                known.cap = p.cap;
                known.idle_ceiling = p.idle_ceiling;
                known.model_acct = p.model_acct.clone();
                known.awake_window = p.awake_window.clone();
                actions.extend(self.sync_window(&p.name, at));
                continue;
            }
            // Readings taken before this enabling are stale.
            let asleep = !self.awake_at(&p.awake_window, at);
            // A pause already over is asked to be removed, and the Project starts as if it had
            // never been paused.
            let (pause, removing) = match pauses.get(&p.name) {
                Some(found) if found.ends <= at => {
                    actions.push(Action::RemovePause {
                        project: p.name.clone(),
                        pause: found.clone(),
                    });
                    (None, Some(found.clone()))
                }
                other => (other.cloned(), None),
            };
            let mut state = ProjectState {
                has_pull_requests: p.has_pull_requests,
                scope: p.scope.clone(),
                tracker: p.tracker.clone(),
                weight: p.weight.max(1),
                cap: p.cap,
                read_at: at,
                interval: self.base_interval,
                idle_ceiling: p.idle_ceiling,
                model_acct: p.model_acct.clone(),
                awake_window: p.awake_window.clone(),
                asleep,
                pause,
                removing,
                ..ProjectState::default()
            };
            // An asleep Project is probed when it wakes and a Paused one when it resumes, not by a
            // timer that would be ignored.
            if !asleep && state.pause.is_none() {
                actions.push(place_probe(
                    &mut *self.source,
                    self.base_interval,
                    &mut state,
                    &p.name,
                    at,
                ));
            }
            if let Some(held) = &state.pause {
                actions.push(Action::SetTimer {
                    timer: Timer::PauseEnd(p.name.clone()),
                    at: held.ends,
                });
            }
            let sweep_due = due_after(&mut *self.source, at, self.sweep_interval);
            state.next_sweep = Some(sweep_due);
            actions.push(Action::SetTimer {
                timer: Timer::Sweep(p.name.clone()),
                at: sweep_due,
            });
            // An asleep Project is checked when it wakes, like its probe.
            if !asleep {
                actions.extend(self.ask_check(&p.name));
            }
            let runtime_due = at.saturating_add(self.check_interval);
            self.runtime_due.insert(p.name.clone(), runtime_due);
            actions.push(Action::SetTimer {
                timer: Timer::RuntimeCheck(p.name.clone()),
                at: runtime_due,
            });
            self.last_box_build.remove(&p.name);
            // A Hold kept through a disable has already been recorded as begun.
            if self.box_held.insert(p.name.clone()) {
                actions.push(box_held(p.name.clone()));
            }
            self.projects.insert(p.name.clone(), state);
            if asleep {
                actions.push(Action::Publish(Box::new(events::Event::ProjectAsleep {
                    project: p.name.clone(),
                })));
            }
            actions.extend(self.arm_window(&p.name, at));
        }
        actions
    }

    /// Takes back `StopStarting`. The edge dropped every probe, sweep and timer meanwhile, so each
    /// Project is probed afresh as at a start and every stored due time gets a timer again. A
    /// due already past needs none: `start_due_builds` and `fill_all` act on it directly.
    fn resume(&mut self, at: Duration) -> Vec<Action> {
        if !self.stopping {
            return Vec::new();
        }
        self.stopping = false;
        let mut actions = Vec::new();
        // The edge dropped the window timers; one already due is answered here, before the
        // starts below can act on a state that has gone stale. A sweep the edge cut short
        // must not hold back the one a waking Project is due.
        for state in self.projects.values_mut() {
            state.sweeping = false;
        }
        let mut woken = BTreeSet::new();
        for name in self.box_order.clone() {
            let Some(due) = self.projects.get(&name).and_then(|state| state.window_due) else {
                continue;
            };
            if due <= at {
                let was_asleep = self.is_asleep(&name);
                actions.extend(self.sync_window(&name, at));
                if was_asleep && !self.is_asleep(&name) {
                    woken.insert(name);
                }
            } else {
                actions.push(Action::SetTimer {
                    timer: Timer::Window(name),
                    at: due,
                });
            }
        }
        for name in self.box_order.clone() {
            // An asleep Project is asked for nothing; `wake_checks` probes it when it wakes.
            if self.is_asleep(&name) {
                continue;
            }
            let Some(state) = self
                .projects
                .get_mut(&name)
                .filter(|_| !woken.contains(&name))
            else {
                continue;
            };
            // A Paused Project is probed when its pause ends; its sweep still goes on.
            if state.pause.is_none() {
                actions.push(place_probe(
                    &mut *self.source,
                    self.base_interval,
                    state,
                    &name,
                    at,
                ));
            }
            let sweep_due = due_after(&mut *self.source, at, self.sweep_interval);
            state.next_sweep = Some(sweep_due);
            actions.push(Action::SetTimer {
                timer: Timer::Sweep(name.clone()),
                at: sweep_due,
            });
        }
        // A due already past needs no timer: the starts below act on it.
        let pending = |due: Duration| (due > at).then_some(due);
        for (name, due) in self.box_due.clone() {
            if let Some(due) = pending(due) {
                actions.push(Action::SetTimer {
                    timer: Timer::BoxBuild(name),
                    at: due,
                });
            }
        }
        for (name, due) in self.retry_at.clone() {
            if let Some(due) = pending(due) {
                actions.push(Action::SetTimer {
                    timer: Timer::Retry(name),
                    at: due,
                });
            }
        }
        for (name, back_off) in &self.backing_off {
            if let Some(due) = pending(back_off.due).filter(|_| back_off.trial.is_none()) {
                actions.push(Action::SetTimer {
                    timer: Timer::Trial(name.clone()),
                    at: due,
                });
            }
        }
        // A check due and unanswered would otherwise never fire again.
        for (name, due) in &self.runtime_due {
            // `wake_checks` already set the timer of a Project that woke above.
            if woken.contains(name) && *due <= at {
                continue;
            }
            actions.push(Action::SetTimer {
                timer: Timer::RuntimeCheck(name.clone()),
                at: (*due).max(at),
            });
        }
        actions.extend(self.start_due_builds(at));
        actions.extend(self.fill_all(at));
        actions
    }

    /// Whether a Box build is news: a failure or timeout always, a pass only as the first since
    /// the Project was enabled or since a failure. A build asked before a disable is no first.
    fn box_build_is_news(&self, project: &str, result: BoxResult) -> bool {
        result != BoxResult::Passed
            || (!self.box_stale.contains(project)
                && self
                    .last_box_build
                    .get(project)
                    .is_none_or(|last| last.result != BoxResult::Passed))
    }

    /// What the core does when a Box build ends. It writes no `box-built` record; the caller
    /// puts that first.
    fn box_build_ended(
        &mut self,
        project: String,
        result: BoxResult,
        output: String,
        at: Duration,
    ) -> Vec<Action> {
        if !self.box_building.remove(&project) {
            return Vec::new();
        }
        // A build asked before a disable changes no Hold, but frees its place.
        if self.box_stale.remove(&project) {
            return self.start_due_builds(at);
        }
        self.box_absent.remove(&project);
        self.last_box_build.insert(
            project.clone(),
            BoxBuild {
                at,
                result,
                output: output.clone(),
            },
        );
        let due = if result == BoxResult::Passed {
            self.box_wait.remove(&project);
            at.saturating_add(self.check_interval)
        } else {
            // The ceiling bounds the wait but never shortens it below a check interval.
            let wait = self
                .box_wait
                .get(&project)
                .map_or(self.check_interval, |last| {
                    last.saturating_mul(2)
                        .min(self.backing_off_ceiling)
                        .max(self.check_interval)
                });
            self.box_wait.insert(project.clone(), wait);
            due_after(&mut *self.source, at, wait)
        };
        self.box_due.insert(project.clone(), due);
        let mut actions = vec![Action::SetTimer {
            timer: Timer::BoxBuild(project.clone()),
            at: due,
        }];
        if result != BoxResult::Passed {
            // A rebuild of a ready Box was no Hold until it failed.
            if self.box_held.insert(project.clone()) {
                actions.push(box_held(project));
            }
            actions.extend(self.start_due_builds(at));
            return actions;
        }
        if self.box_held.remove(&project) {
            actions.push(Action::Publish(Box::new(events::Event::HoldEnded {
                project,
                cause: events::HoldEndedCause::Box { output }.into(),
            })));
        }
        actions.extend(self.start_due_builds(at));
        actions.extend(self.fill_all(at));
        actions
    }

    /// Asks for each build that is due while a build place is free, one build per Project. The
    /// next place goes to the first Project in this order: one a Child found with no Box; a Box
    /// not ready whose last build did not fail, or not yet built since the start; then a Project
    /// whose last build failed; then a ready Box whose routine rebuild is due. Within each group
    /// a Project with Demand comes first, then configuration order. A build never takes a Slot or
    /// the starting turn, so nothing here looks at either.
    fn start_due_builds(&mut self, at: Duration) -> Vec<Action> {
        let mut actions = Vec::new();
        if self.stopping {
            return actions;
        }
        while self.box_building.len() < self.box_builds.max(1) {
            let next = self
                .box_order
                .iter()
                .enumerate()
                .filter(|(_, name)| {
                    !self.box_building.contains(*name)
                        && self.projects.contains_key(*name)
                        && self.runtime_passing.contains(*name)
                        && !self.is_asleep(name)
                        && self.box_due.get(*name).is_some_and(|due| at >= *due)
                })
                .min_by_key(|(index, name)| {
                    let demanded = self.projects.get(*name).is_some_and(|state| {
                        state.recover + state.security + state.research + state.work > 0
                    });
                    (self.build_group(name), !demanded, *index)
                })
                .map(|(_, name)| name.clone());
            let Some(name) = next else {
                break;
            };
            self.box_due.remove(&name);
            self.box_building.insert(name.clone());
            actions.push(Action::BuildBox { project: name });
        }
        actions
    }

    /// Where a due build stands in the queue; a lower group goes first. Ordered so that a group
    /// can be added ahead of the first.
    fn build_group(&self, project: &str) -> BuildGroup {
        if self.box_absent.contains(project) {
            return BuildGroup::BoxAbsent;
        }
        if !self.box_held.contains(project) {
            return BuildGroup::Routine;
        }
        match self.last_box_build.get(project) {
            Some(build) if build.result != BoxResult::Passed => BuildGroup::Failed,
            // Only a Project never built: a passing build ends any Hold.
            _ => BuildGroup::NotReady,
        }
    }

    pub fn handle(&mut self, event: Event) -> Vec<Action> {
        let before = self.limited_accts();
        let actions = self.handle_event(event);
        self.with_acct_records(&before, actions)
    }

    fn handle_event(&mut self, event: Event) -> Vec<Action> {
        match event {
            Event::Configured { config, at } => {
                let mut actions = Vec::new();
                if config.pool_size != self.pool_size {
                    actions.push(Action::Publish(Box::new(events::Event::PoolResized {
                        from: u64::try_from(self.pool_size).unwrap_or(u64::MAX),
                        to: u64::try_from(config.pool_size).unwrap_or(u64::MAX),
                    })));
                    self.pool_size = config.pool_size;
                }
                self.base_interval = config.base_interval;
                self.idle_ceiling = config.idle_ceiling;
                self.backing_off_ceiling = config.backing_off_ceiling;
                self.turn_bound = config.turn_bound;
                self.backing_off_threshold = config.backing_off_threshold.max(1);
                self.backing_off_first_wait = config.backing_off_first_wait;
                self.sweep_interval = config.sweep_interval;
                self.check_interval = config.check_interval;
                self.wall_origin = config.wall_origin;
                self.requests_max_age = config.requests_max_age;
                self.host_window = config.awake_window;
                self.zone = config.time_zone;
                self.box_builds = config.box_builds;
                self.box_order = config.projects.iter().map(|p| p.name.clone()).collect();
                self.owners = owners_of(&config.projects);
                self.projects
                    .retain(|name, _| config.projects.iter().any(|p| p.enabled && p.name == *name));
                self.runtime_due
                    .retain(|name, _| self.projects.contains_key(name));
                self.runtime_passing
                    .retain(|name| self.projects.contains_key(name));
                self.pause_stuck
                    .retain(|name| self.projects.contains_key(name));
                self.box_due
                    .retain(|name, _| self.projects.contains_key(name));
                self.box_absent
                    .retain(|name| self.projects.contains_key(name));
                self.box_stale = self
                    .box_building
                    .iter()
                    .filter(|name| {
                        !self.projects.contains_key(*name) || self.box_stale.contains(*name)
                    })
                    .cloned()
                    .collect();
                for (name, state) in self.projects.iter_mut() {
                    if state.failing {
                        continue;
                    }
                    let soon = due_after(&mut *self.source, at, self.base_interval);
                    if let Some(due) = state.reset_interval(self.base_interval, soon) {
                        actions.push(Action::SetTimer {
                            timer: Timer::Probe(name.clone()),
                            at: due,
                        });
                    }
                }
                // Running Children of a removed Project still hold their Slots.
                self.children
                    .retain(|c| c.ended_at.is_none() || self.projects.contains_key(&c.project));
                actions.extend(self.enable(&config.projects, &BTreeMap::new(), at));
                // enable has refreshed scopes and trackers: a pair that no longer shares
                // one has stopped being matched, whether or not either Project was removed.
                let still_siblings: BTreeSet<_> = self
                    .matched
                    .iter()
                    .filter(|(_, low, high)| self.sibling_names(low).contains(high))
                    .cloned()
                    .collect();
                self.matched = still_siblings;
                actions.extend(self.start_due_builds(at));
                self.failures.clear();
                // A failing Box's wait returns to a check interval, even one already due later;
                // a routine rebuild of a passed Box keeps its due.
                for name in self.box_wait.keys() {
                    let Some(due) = self.box_due.get_mut(name) else {
                        continue;
                    };
                    let soon = due_after(&mut *self.source, at, self.check_interval);
                    if soon < *due {
                        *due = soon;
                        actions.push(Action::SetTimer {
                            timer: Timer::BoxBuild(name.clone()),
                            at: soon,
                        });
                    }
                }
                self.box_wait.clear();
                self.retry_at.clear();
                actions.extend(
                    std::mem::take(&mut self.backing_off)
                        .into_keys()
                        .map(|project| {
                            Action::Publish(Box::new(events::Event::BackingOffEnded { project }))
                        }),
                );
                actions.extend(self.fill_all(at));
                actions
            }
            Event::Reading {
                project,
                at,
                seen,
                demand,
                in_progress,
                held,
                held_on_route,
            } => {
                // Before the stale and unknown-Project checks: a reading the core drops still
                // changes what was seen, so these are written for it all the same.
                let blockers = blocked_issues(&self.owners, &project, held);
                let last = self.latest.get(&project);
                let mut written = Vec::new();
                if last.is_none_or(|last| last.demand != demand) {
                    written.push(Action::Publish(Box::new(events::Event::DemandChanged {
                        project: project.clone(),
                        research: u64::try_from(demand.research).unwrap_or(u64::MAX),
                        work: u64::try_from(demand.work).unwrap_or(u64::MAX),
                        recover: u64::try_from(demand.recover).unwrap_or(u64::MAX),
                        security: u64::try_from(demand.security).unwrap_or(u64::MAX),
                    })));
                }
                if last.map_or(&[][..], |last| last.blockers.as_slice()) != blockers {
                    written.push(Action::Publish(Box::new(
                        events::Event::ExternalBlockersChanged {
                            project: project.clone(),
                            issues: blockers.clone(),
                        },
                    )));
                }
                self.latest.insert(
                    project.clone(),
                    LatestReading {
                        demand: demand.clone(),
                        blockers,
                        held_on_route,
                    },
                );
                let sibling_traced: BTreeMap<String, BTreeSet<String>> = self
                    .sibling_names(&project)
                    .into_iter()
                    .map(|name| {
                        let traced = self.traced_by(&name);
                        (name, traced)
                    })
                    .collect();
                let siblings_traced: BTreeSet<&String> =
                    sibling_traced.values().flatten().collect();
                // The oldest reading a Child of this Project may still be counted by.
                let oldest_read = sibling_traced
                    .keys()
                    .filter_map(|name| self.projects.get(name))
                    .map(|other| other.read_at)
                    .fold(seen, Duration::min);
                // Judged on arrival: `fill_all` below may start Children, and a
                // claim this reading newly finds may Hold the Project.
                let slowed = self.pool_full()
                    && !self.is_held(&project)
                    && !self.backing_off.contains_key(&project);
                let Some(state) = self.projects.get_mut(&project) else {
                    return written;
                };
                if seen < state.read_at {
                    return written;
                }
                let ceiling = state.ceiling(self.idle_ceiling, self.base_interval);
                if state.failing {
                    state.failing = false;
                    state.rate_limited = false;
                    state.interval = self.base_interval;
                    state.growing = false;
                }
                if demand.recover == 0
                    && demand.security == 0
                    && demand.research == 0
                    && demand.work == 0
                {
                    if state.growing {
                        state.interval = state.interval.saturating_mul(2).min(ceiling);
                    }
                    state.growing = true;
                    state.slowed = false;
                } else {
                    state.interval = if slowed { ceiling } else { self.base_interval };
                    state.slowed = slowed;
                    state.growing = false;
                }
                let next = due_after(&mut *self.source, at, state.interval);
                state.recover = demand.recover;
                state.security = demand.security;
                state.research = demand.research;
                state.work = demand.work;
                state.read_at = seen;
                state.spent.retain(|_, exit| seen <= *exit);
                state.next_probe = Some(next);
                // An ended Child no reading from here on can count is spent; a
                // sibling's latest reading may be older than this one and still
                // overlap it.
                self.children.retain(|c| {
                    c.project != project
                        || c.ended_at.is_none()
                        || c.claimed_at.or(c.ended_at).is_some_and(|t| t > oldest_read)
                });
                // A Child of this Project or a sibling between its start and its claim
                // or exit may hold an issue the lists do not yet show. Judged before this
                // reading's own `fill`, which may start one.
                let overlapped = self.children.iter().any(|c| {
                    (c.project == project || sibling_traced.contains_key(&c.project))
                        && c.started_at <= at
                        && c.claimed_at.or(c.ended_at).is_none_or(|t| t > seen)
                });
                let claims: BTreeSet<ForeignClaim> = in_progress
                    .iter()
                    .flat_map(|(kind, groups)| {
                        groups
                            .untraced
                            .iter()
                            .filter(|issue| !siblings_traced.contains(*issue))
                            .map(|issue| ForeignClaim {
                                issue: issue.clone(),
                                kind: *kind,
                            })
                    })
                    .collect();
                let traced: BTreeSet<String> = in_progress
                    .values()
                    .flat_map(|groups| groups.live.iter().chain(&groups.stranded))
                    .cloned()
                    .collect();
                let listed: BTreeSet<String> = in_progress
                    .values()
                    .flat_map(|g| g.untraced.iter().chain(&g.live).chain(&g.stranded))
                    .cloned()
                    .collect();
                let stranded: BTreeSet<(String, Kind)> = in_progress
                    .iter()
                    .flat_map(|(kind, groups)| {
                        groups.stranded.iter().map(|issue| (issue.clone(), *kind))
                    })
                    .collect();
                let mut actions = written;
                let began = if self.fresh.contains(&project) {
                    ForeignClaimHistory::AlreadyInProgress
                } else {
                    ForeignClaimHistory::Other {
                        stamped_at_unix: self.stamps.get(&project).copied().flatten(),
                    }
                };
                let published = match self.foreign.get(&project) {
                    _ if overlapped => None,
                    None if !claims.is_empty() => Some(events::Event::Held {
                        project: project.clone(),
                        cause: foreign_claim_cause(&claims, began).into(),
                    }),
                    Some(old) if claims.is_empty() => Some(events::Event::HoldEnded {
                        project: project.clone(),
                        cause: events::HoldEndedCause::ForeignClaim {
                            issues: claimed_issues(old),
                        }
                        .into(),
                    }),
                    Some(old) if *old != claims => Some(events::Event::ForeignClaimsChanged {
                        project: project.clone(),
                        issues: claimed_issues(&claims),
                    }),
                    _ => None,
                };
                if !overlapped {
                    state.stranded = stranded;
                    state.traced = traced;
                    state.listed = listed;
                    self.fresh.remove(&project);
                    if claims.is_empty() {
                        self.foreign.remove(&project);
                        self.foreign_history.remove(&project);
                    } else {
                        // Kept across changes: the Hold began once.
                        self.foreign_history.entry(project.clone()).or_insert(began);
                        self.foreign.insert(project.clone(), claims);
                    }
                }
                actions.extend(published.map(|event| Action::Publish(Box::new(event))));
                if !overlapped {
                    let newly_matched = self.rematch(&project, &sibling_traced);
                    if !newly_matched.is_empty() {
                        actions.push(Action::WriteEvent(Record::ClaimsMatched {
                            project: project.clone(),
                            matched: newly_matched,
                        }));
                    }
                }
                actions.extend(self.fill_all(at));
                actions.push(Action::SetTimer {
                    timer: Timer::Probe(project),
                    at: next,
                });
                actions
            }
            Event::ProbeFailed {
                project,
                at,
                seen,
                failure,
            } => {
                let (reset, rate_limited) = match &failure {
                    ProbeFailure::Failed { .. } => (None, false),
                    ProbeFailure::RateLimited { reset, .. } => (*reset, true),
                };
                // Decided before the Project is looked up and before the stale check: a late
                // failure, or one for a Project the core does not schedule, is still told once.
                let reports = self.reports.entry(project.clone()).or_default();
                let told = if rate_limited {
                    !std::mem::replace(&mut reports.refused, true)
                } else {
                    reports.refused = false;
                    !std::mem::replace(&mut reports.probe_failure_open, true)
                };
                let mut actions = Vec::new();
                if told {
                    actions.push(Action::Publish(Box::new(probe_failure_event(
                        &project, &failure,
                    ))));
                }
                let Some(state) = self.projects.get_mut(&project) else {
                    return actions;
                };
                if seen < state.read_at {
                    return actions;
                }
                state.interval = if state.failing {
                    state
                        .interval
                        .saturating_mul(2)
                        .min(self.backing_off_ceiling)
                } else {
                    self.base_interval
                }
                .max(self.base_interval);
                state.failing = true;
                state.rate_limited = rate_limited;
                state.growing = false;
                state.slowed = false;
                // A Child started on an older reading could miss a Foreign claim
                // that a working probe would have shown.
                state.recover = 0;
                state.security = 0;
                state.research = 0;
                state.work = 0;
                state.read_at = seen;
                // A reset not after `at` is no use as a wait: the tracker would be asked again at once.
                // A wait to a reset is lengthened too, so Projects sharing one do not all ask at the same moment.
                // A near reset is floored at the base interval, not the backed-off interval: the reset is the
                // tracker's own answer, and the floor only keeps the events bound.
                let wait = match reset.filter(|reset| *reset > at) {
                    Some(reset) => (reset - at).max(self.base_interval),
                    None => state.interval,
                };
                let next = due_after(&mut *self.source, at, wait);
                state.next_probe = Some(next);
                actions.push(Action::SetTimer {
                    timer: Timer::Probe(project),
                    at: next,
                });
                actions
            }
            Event::CredentialsMissing {
                project,
                need,
                files,
                at,
            } => {
                let mut actions = Vec::new();
                // A Held Project is not failing, so the failure path does not retry the probe
                // that found this; ask again at exactly the base interval. A probe already due,
                // as when a Child found it, is that ask.
                if let Some(state) = self.projects.get_mut(&project)
                    && state.next_probe.is_none()
                {
                    let due = at.saturating_add(self.base_interval);
                    state.next_probe = Some(due);
                    state.reask_due = Some(due);
                    actions.push(Action::SetTimer {
                        timer: Timer::Probe(project.clone()),
                        at: due,
                    });
                }
                if !self.credentials_held.contains_key(&project) {
                    let cause = events::HeldCause::Credentials { need, files };
                    self.credentials_held.insert(project.clone(), cause.clone());
                    self.holds
                        .entry(project.clone())
                        .or_default()
                        .insert(CREDENTIALS_CAUSE.to_string());
                    actions.push(Action::Publish(Box::new(events::Event::Held {
                        project,
                        cause: cause.into(),
                    })));
                }
                actions
            }
            Event::ProbeAnswered { project, at } => {
                let reports = self.reports.entry(project.clone()).or_default();
                reports.refused = false;
                let mut actions = Vec::new();
                if std::mem::take(&mut reports.probe_failure_open) {
                    actions.push(Action::Publish(Box::new(events::Event::ProbeRecovered {
                        project: project.clone(),
                    })));
                }
                if self.credentials_held.remove(&project).is_some() {
                    actions.push(Action::Publish(Box::new(events::Event::HoldEnded {
                        project: project.clone(),
                        cause: events::HoldEndedCause::Credentials.into(),
                    })));
                    actions.extend(self.end_hold(&project, CREDENTIALS_CAUSE, at));
                }
                actions
            }
            // The core already counted the Child when it emitted StartChild;
            // the edge's start time changes no count.
            Event::ChildStarted { .. } => Vec::new(),
            Event::ChildClaimed { child, at, subject } => {
                if self.starting == Some(child) {
                    self.starting = None;
                }
                if let Some(c) = self.children.iter_mut().find(|c| c.id == child) {
                    // A claim delivered late may still be stamped before the end.
                    if c.ended_at.is_none_or(|ended| at <= ended) {
                        if c.claimed_at.is_none() {
                            c.claimed_at = Some(at);
                            // Only an issue enters the list Foreign, Stranded, held and late-merge facts read.
                            c.issue = subject.issue().map(str::to_owned);
                        }
                        c.found_nothing = false;
                        if !matches!(c.kind, Kind::Recover | Kind::Security | Kind::Unknown) {
                            let runs = self.empty_exits.entry(c.project.clone()).or_default();
                            runs.exits.retain(|exit| *exit > at);
                            runs.latest_claim = runs.latest_claim.max(Some(at));
                        }
                    }
                }
                self.fill_all(at)
            }
            Event::RecoverSettled {
                child,
                issue,
                outcome,
                ..
            } => {
                // `kind` alone decides: the edge reads a settle for any Child.
                match self.children.iter().find(|c| c.id == child) {
                    Some(c) if c.kind == Kind::Recover && c.ended_at.is_none() => {
                        vec![Action::Publish(Box::new(events::Event::RecoverOutcome {
                            project: c.project.clone(),
                            issue,
                            outcome: outcome.name().into(),
                        }))]
                    }
                    _ => Vec::new(),
                }
            }
            Event::ChildFoundNothing { child, .. } => {
                if let Some(c) = self.children.iter_mut().find(|c| c.id == child) {
                    c.found_nothing = c.claimed_at.is_none();
                }
                Vec::new()
            }
            Event::ChildBoxAbsent { child, at } => {
                let Some(project) = self
                    .children
                    .iter()
                    .find(|c| c.id == child)
                    .map(|c| c.project.clone())
                    .filter(|project| self.projects.contains_key(project))
                else {
                    return Vec::new();
                };
                let mut actions = Vec::new();
                self.box_absent.insert(project.clone());
                self.box_due.insert(project.clone(), at);
                if self.box_held.insert(project.clone()) {
                    actions.push(box_held(project));
                }
                actions.extend(self.start_due_builds(at));
                actions
            }
            Event::ChildEndReported { child, end, .. } => {
                if let Some(ending) = end.ending()
                    && let Some(c) = self.children.iter_mut().find(|c| c.id == child)
                {
                    c.ending = Some(ending);
                }
                Vec::new()
            }
            Event::ChildEnded { child, at } => {
                let Some(c) = self.children.iter_mut().find(|c| c.id == child) else {
                    return Vec::new();
                };
                // A repeated or late copy must not pull a probe in long after the exit.
                let first_end = c.ended_at.is_none();
                c.ended_at.get_or_insert(at);
                let project = c.project.clone();
                let kind = c.kind;
                let expired = c.expired;
                let boxed = c.claimed_at.is_some();
                let ending = if first_end { c.counted_ending() } else { None };
                let spent_kind =
                    (first_end && std::mem::take(&mut c.found_nothing)).then_some(c.kind);
                let mut entered = self.count_ending(&project, kind, boxed, ending, at);
                if spent_kind.is_some_and(|kind| {
                    !matches!(kind, Kind::Recover | Kind::Security | Kind::Unknown)
                }) {
                    let runs = self.empty_exits.entry(project.clone()).or_default();
                    if runs.latest_claim.is_none_or(|claim| at > claim) {
                        runs.exits.push(at);
                        // Finding nothing twice in a row means the Demand was not real.
                        // An expired Child already counted as its one failure.
                        if runs.exits.len() >= 2 && !expired {
                            entered.extend(self.count_failure(&project, at));
                        }
                    }
                }
                if let Some((kind, state)) = spent_kind.zip(self.projects.get_mut(&project)) {
                    state.spent.insert(kind, at);
                }
                if self.starting == Some(child) {
                    self.starting = None;
                }
                let mut actions = if spent_kind.is_some() {
                    // Counts as an empty reading, but the probe already set
                    // stays due.
                    if let Some(state) = self.projects.get_mut(&project)
                        && !state.failing
                    {
                        let ceiling = state.ceiling(self.idle_ceiling, self.base_interval);
                        state.interval = state.interval.saturating_mul(2).min(ceiling);
                        state.growing = true;
                    }
                    Vec::new()
                } else if first_end {
                    self.reset_interval(&project, at)
                } else {
                    Vec::new()
                };
                // A disabled Project's ended Child can never be counted again.
                let projects = &self.projects;
                self.children
                    .retain(|c| c.ended_at.is_none() || projects.contains_key(&c.project));
                actions.extend(entered);
                if first_end {
                    actions.extend(self.end_trial(&project, child, at));
                }
                actions.extend(self.fill_all(at));
                actions
            }
            Event::WaitingOutALimit { child, reset, .. } => {
                if let Some(c) = self
                    .children
                    .iter_mut()
                    .find(|c| c.id == child && c.ended_at.is_none() && !c.waiting)
                {
                    c.waiting = true;
                    c.reset = reset;
                }
                Vec::new()
            }
            Event::WaitingOutALimitEnded { child, at } => {
                let Some(c) = self
                    .children
                    .iter_mut()
                    .find(|c| c.id == child && c.ended_at.is_none() && c.waiting)
                else {
                    return Vec::new();
                };
                c.waiting = false;
                c.reset = None;
                self.fill_all(at)
            }
            Event::ChildNotStarted { child, at } => {
                let Some(index) = self.children.iter().position(|c| c.id == child) else {
                    return Vec::new();
                };
                // A Child that claimed or ended did run, so a late report cannot
                // give back its Slot or Demand.
                let c = &self.children[index];
                if c.claimed_at.is_some() || c.ended_at.is_some() {
                    return Vec::new();
                }
                // It never ran, so it claimed nothing and counts against neither
                // the Pool nor the Demand its start was spent on.
                let mut c = self.children.remove(index);
                let ending = c.counted_ending();
                let (project, kind) = (c.project, c.kind);
                // A launch failure counts; a give-back sends no ending.
                let mut actions = self.count_ending(&project, kind, false, ending, at);
                if self.starting == Some(child) {
                    self.starting = None;
                }
                actions.extend(self.end_trial(&project, child, at));
                actions.extend(self.fill_all(at));
                actions
            }
            Event::TimerFired {
                timer: Timer::Probe(project),
                at,
            } => match self.projects.get_mut(&project) {
                // The core cannot cancel a timer it set, so one from an older reading
                // still fires.
                // Asleep, the due stays as it is, for waking to find.
                // Paused, likewise for the resume.
                Some(state)
                    if !state.asleep
                        && state.pause.is_none()
                        && state.next_probe.is_some_and(|due| at >= due) =>
                {
                    state.next_probe = None;
                    state.reask_due = None;
                    vec![Action::Probe { project }]
                }
                _ => Vec::new(),
            },
            Event::TimerFired {
                timer: Timer::Sweep(project),
                at,
            } => {
                let Some(state) = self.projects.get_mut(&project) else {
                    return Vec::new();
                };
                // Once starting has stopped, or while asleep, no new sweep is asked for.
                if self.stopping || state.asleep {
                    return Vec::new();
                }
                // The core cannot cancel a timer it set, so an early or stale one fires too.
                if !state.next_sweep.is_some_and(|due| at >= due) {
                    return Vec::new();
                }
                self.sweep_now(&project, at)
            }
            // Early or stale, the timer is harmless: the start gate compares `at` with the due time.
            Event::TimerFired {
                timer: Timer::Trial(_) | Timer::Retry(_),
                at,
            } => self.fill_all(at),
            // A stale timer is harmless: `start_due_builds` checks each due time.
            Event::TimerFired {
                timer: Timer::BoxBuild(_),
                at,
            } => self.start_due_builds(at),
            Event::TimerFired {
                timer: Timer::RuntimeCheck(project),
                at,
            } => {
                // The core cannot cancel a timer it set, so one from before a disable or a
                // re-enable fires too; only one at or after the current due is
                // answered, and answering moves the due on.
                let asleep = self.is_asleep(&project);
                let due = self.runtime_due.get_mut(&project);
                let Some(due) = due.filter(|due| !self.stopping && !asleep && at >= **due) else {
                    return Vec::new();
                };
                *due = at.saturating_add(self.check_interval);
                let next = *due;
                let mut actions: Vec<Action> = self.ask_check(&project).into_iter().collect();
                actions.push(Action::SetTimer {
                    timer: Timer::RuntimeCheck(project),
                    at: next,
                });
                actions
            }
            Event::TimerFired {
                timer: Timer::Window(project),
                at,
            } => {
                // The core cannot cancel a timer it set, so one from before a new
                // configuration or a re-enable still fires.
                let due = self.projects.get(&project).and_then(|s| s.window_due);
                if !due.is_some_and(|due| at >= due) {
                    return Vec::new();
                }
                let was_asleep = self.is_asleep(&project);
                let mut actions = self.sync_window(&project, at);
                if was_asleep && !self.is_asleep(&project) {
                    actions.extend(self.start_due_builds(at));
                    actions.extend(self.fill_all(at));
                }
                actions
            }
            Event::TimerFired {
                timer: Timer::Turn(child),
                at,
            } => {
                // The core cannot cancel a timer it set, so the holder's timer
                // still fires after it claimed or exited, or after a later turn began.
                if self.starting != Some(child) {
                    return Vec::new();
                }
                self.starting = None;
                let mut actions = vec![Action::WriteEvent(Record::TurnExpired { child })];
                if let Some(c) = self.children.iter_mut().find(|c| c.id == child) {
                    c.expired = true;
                    let project = c.project.clone();
                    actions.extend(self.count_failure(&project, at));
                }
                actions.extend(self.fill_all(at));
                actions
            }
            // Holding starts nothing, so unlike `HoldEnded` it has no use for `at`.
            Event::Held { project, cause, .. } => {
                self.holds.entry(project).or_default().insert(cause);
                Vec::new()
            }
            Event::StateDirectory {
                project, directory, ..
            } => {
                let stamp = match directory {
                    StateDirectory::Created { stamped_at_unix } => Some(stamped_at_unix),
                    StateDirectory::Stamped { at_unix } => Some(at_unix),
                    StateDirectory::Unstamped => None,
                };
                self.stamps.insert(project.clone(), stamp);
                if matches!(directory, StateDirectory::Created { .. }) {
                    self.fresh.insert(project);
                }
                Vec::new()
            }
            Event::Swept { project, .. } => {
                if let Some(state) = self.projects.get_mut(&project) {
                    state.sweeping = false;
                    state.sweep_failing = false;
                }
                if std::mem::take(
                    &mut self
                        .reports
                        .entry(project.clone())
                        .or_default()
                        .sweep_failed,
                ) {
                    vec![Action::Publish(Box::new(events::Event::SweepRecovered {
                        project,
                    }))]
                } else {
                    Vec::new()
                }
            }
            Event::SweepFailed {
                project, output, ..
            } => {
                if let Some(state) = self.projects.get_mut(&project) {
                    state.sweeping = false;
                    state.sweep_failing = true;
                }
                if std::mem::replace(
                    &mut self
                        .reports
                        .entry(project.clone())
                        .or_default()
                        .sweep_failed,
                    true,
                ) {
                    Vec::new()
                } else {
                    vec![Action::Publish(Box::new(events::Event::SweepFailed {
                        project,
                        output,
                    }))]
                }
            }
            Event::RuntimeChecked {
                project,
                result,
                at,
            } => {
                self.runtime_checking.remove(&project);
                if !self.projects.contains_key(&project) {
                    return Vec::new();
                }
                self.last_runtime_check.insert(project.clone(), at);
                if let RuntimeCheckResult::Failed { reason } = result {
                    self.runtime_passing.remove(&project);
                    // A Hold kept through a disable has already been recorded as begun.
                    let began = self
                        .runtime_held
                        .insert(project.clone(), reason.clone())
                        .is_none();
                    return began
                        .then(|| {
                            Action::Publish(Box::new(events::Event::Held {
                                project,
                                cause: events::HeldCause::Runtime {
                                    reason: launcher_text(&reason),
                                }
                                .into(),
                            }))
                        })
                        .into_iter()
                        .collect();
                }
                if !self.runtime_passing.insert(project.clone()) {
                    return Vec::new();
                }
                let mut actions = Vec::new();
                let mut ended = false;
                if let Some(reason) = self.runtime_held.remove(&project) {
                    ended = true;
                    actions.push(Action::Publish(Box::new(events::Event::HoldEnded {
                        project: project.clone(),
                        cause: events::HoldEndedCause::Runtime {
                            reason: launcher_text(&reason),
                        }
                        .into(),
                    })));
                }
                let released = ended && !self.is_held(&project);
                self.box_due.insert(project, at);
                actions.extend(self.start_due_builds(at));
                if released {
                    actions.extend(self.fill_all(at));
                }
                actions
            }
            Event::BoxBuilt {
                project,
                result,
                output,
                seconds,
                at,
            } => {
                // Judged before the build is stored as the last one, and kept apart from the
                // Hold records so the line still comes first on every path out.
                let recorded = self.box_build_is_news(&project, result);
                let mut actions = self.box_build_ended(project.clone(), result, output.clone(), at);
                if recorded {
                    actions.insert(
                        0,
                        Action::Publish(Box::new(events::Event::BoxBuilt {
                            project,
                            result: result.name().into(),
                            output,
                            seconds,
                        })),
                    );
                }
                actions
            }
            Event::StopStarting { .. } => {
                self.stopping = true;
                Vec::new()
            }
            Event::ResumeStarting { at } => self.resume(at),
            Event::Request {
                request,
                child,
                age,
                at,
            } => self.take_up(request, child, age, at),
            Event::RequestUnreadable { request, .. } => vec![refused_unreadable(request)],
            Event::PauseLooked { project, pause, at } => self.look_at_pause(&project, pause, at),
            Event::PauseRemoved {
                project,
                removal,
                at,
            } => self.pause_removed(&project, removal, at),
            Event::TimerFired {
                timer: Timer::PauseEnd(project),
                at,
            } => {
                // The core cannot cancel a timer it set, so one from a replaced end or a
                // resumed pause still fires.
                let Some(state) = self.projects.get_mut(&project) else {
                    return Vec::new();
                };
                match &state.pause {
                    Some(held) if state.removing.is_none() && at >= held.ends => {
                        state.removing = Some(held.clone());
                        vec![Action::RemovePause {
                            project,
                            pause: held.clone(),
                        }]
                    }
                    _ => Vec::new(),
                }
            }
            Event::HoldEnded { project, cause, at } => self.end_hold(&project, &cause, at),
        }
    }

    /// Drops one cause from a Project's `holds`, and starts what it kept waiting once none is
    /// left.
    fn end_hold(&mut self, project: &str, cause: &str, at: Duration) -> Vec<Action> {
        let Some(causes) = self.holds.get_mut(project) else {
            return Vec::new();
        };
        let removed = causes.remove(cause);
        if causes.is_empty() {
            self.holds.remove(project);
        }
        if removed && !self.is_held(project) && self.projects.contains_key(project) {
            self.fill_all(at)
        } else {
            Vec::new()
        }
    }

    /// A probe failure was published for the Project and no answer has come since. It
    /// answers for a Project the core no longer schedules too, since the status file
    /// shows a disabled Project's.
    pub fn probe_failed(&self, project: &str) -> bool {
        self.reports
            .get(project)
            .is_some_and(|r| r.probe_failure_open)
    }

    pub fn status(&self, project: &str) -> Option<ProjectStatus> {
        let state = self.projects.get(project);
        let running = self.running(project);
        if state.is_none() && running == 0 {
            return None;
        }
        Some(ProjectStatus {
            pause: state.and_then(|s| s.pause.clone()),
            running,
            held: {
                let mut causes = self.holds.get(project).cloned().unwrap_or_default();
                if self.box_held.contains(project) {
                    causes.insert(BOX_CAUSE.into());
                }
                if self.runtime_held.contains_key(project) {
                    causes.insert(RUNTIME_CAUSE.into());
                }
                if self.foreign.contains_key(project) {
                    causes.insert(FOREIGN_CLAIM_CAUSE.into());
                }
                if self.acct_limited(project) {
                    causes.insert(MODEL_ACCOUNT_CAUSE.into());
                }
                causes.into_iter().collect()
            },
            waiting: self
                .children
                .iter()
                .filter(|c| c.project == project && c.ended_at.is_none() && c.waiting)
                .map(|c| WaitingChild {
                    child: c.id,
                    reset: c.reset.clone(),
                })
                .collect(),
            asleep: self.is_asleep(project),
            weight: state.map(|s| s.weight),
            cap: state.and_then(|s| s.cap),
            foreign_claims: self
                .foreign
                .get(project)
                .map_or_else(Vec::new, |claims| claims.iter().cloned().collect()),
            foreign_claim_hold: self.foreign_history.get(project).copied(),
            stranded_claims: state.map_or_else(Vec::new, |s| {
                s.stranded
                    .iter()
                    .map(|(issue, kind)| StrandedClaim {
                        issue: issue.clone(),
                        kind: *kind,
                        recover: s.has_pull_requests,
                    })
                    .collect()
            }),
            next_probe: state.and_then(|s| s.next_probe),
            probe_interval: state.map(|s| s.interval),
            probe_failing: state.is_some_and(|s| s.failing),
            sweep_failing: state.is_some_and(|s| s.sweep_failing),
            empty_exits: self.empty_exits.get(project).map_or(0, |runs| {
                u32::try_from(runs.exits.len()).unwrap_or(u32::MAX)
            }),
            failures: self.failures.get(project).copied().unwrap_or(0),
            backing_off: self.backing_off.contains_key(project),
            next_trial: self
                .backing_off
                .get(project)
                .filter(|b| b.trial.is_none())
                .map(|b| b.due),
            last_box_build: state.and_then(|_| self.last_box_build.get(project).cloned()),
            next_box_build: state
                .filter(|_| !self.box_building.contains(project))
                .and_then(|_| self.box_due.get(project).copied()),
            last_runtime_check: self.last_runtime_check.get(project).copied(),
            runtime_hold: self.runtime_held.get(project).cloned(),
            credentials_hold: self.credentials_held.get(project).cloned(),
            demand: self.latest.get(project).map(|s| s.demand.clone()),
            external_blockers: self
                .latest
                .get(project)
                .map_or_else(Vec::new, |s| s.blockers.clone()),
            held_on_route: self.latest.get(project).map_or(0, |s| s.held_on_route),
        })
    }

    /// The Child, if any, that has started and not yet claimed or exited.
    pub fn starting_turn(&self) -> Option<ChildId> {
        self.starting
    }

    fn running(&self, project: &str) -> usize {
        self.children
            .iter()
            .filter(|c| c.project == project && c.ended_at.is_none())
            .count()
    }

    /// The latest reading's count of `kind` less the Children of that kind it
    /// could not have seen as claimed: those claimed after the reading's `seen`
    /// time, not its `at`. Such a Child still counts once it
    /// has ended, because the reading counted the issue it took.
    fn remaining(&self, project: &str, kind: Kind) -> usize {
        // A disabled Project has no state and so no Demand.
        let Some(state) = self.projects.get(project) else {
            return 0;
        };
        let unseen = self
            .children
            .iter()
            .filter(|c| c.project == project && c.kind == kind)
            .filter(|c| {
                c.claimed_at
                    .or(c.ended_at)
                    .is_none_or(|t| t > state.read_at)
            })
            .count();
        let count = match kind {
            Kind::Recover => state.recover,
            Kind::Security => state.security,
            Kind::Research => state.research,
            Kind::Work => state.work,
            Kind::Unknown => 0,
        };
        count.saturating_sub(unseen)
    }

    fn pool_full(&self) -> bool {
        self.children
            .iter()
            .filter(|c| c.ended_at.is_none())
            .count()
            >= self.pool_size
    }

    /// A freed Slot may suit any Project with Demand, not only the one whose
    /// Child ended: each start goes to the Project that may start a Child with
    /// the fewest running Children per Weight, then the oldest last start.
    fn fill_all(&mut self, at: Duration) -> Vec<Action> {
        let mut actions = Vec::new();
        let mut unfillable = false;
        // A lowered Pool can hold Children in Slots past its new size, so
        // count them all rather than only looking for a free Slot below it.
        while !self.stopping && self.starting.is_none() && !self.pool_full() {
            let Some((project, kind)) = self.next_start(at) else {
                unfillable = true;
                break;
            };
            actions.extend(self.start_child(&project, kind, at));
        }
        // Set only when not stopping, no Child is in its starting turn and a Slot is
        // free, yet no Project may start a Child: probe the slowed ones now, not at
        // their ceiling. No timer; the reading it returns times the next probe.
        if unfillable {
            for (name, state) in self.projects.iter_mut() {
                if state.slowed
                    && !state.asleep
                    && state.pause.is_none()
                    && state.next_probe.is_some()
                    && state.next_probe != state.reask_due
                {
                    state.next_probe = None;
                    actions.push(Action::Probe {
                        project: name.clone(),
                    });
                }
            }
        }
        actions
    }

    /// The Project and kind that take the next free Slot, if any Project may.
    fn next_start(&self, at: Duration) -> Option<(String, Kind)> {
        // Shares are cross-multiplied so no float decides a tie. Equal shares go
        // to the oldest last start, a Project never started being oldest of all;
        // name order (the map's) only makes the rest deterministic. The product
        // is u128 so a large declared Weight cannot overflow it.
        self.projects
            .iter()
            .filter_map(|(name, state)| Some((name, state, self.may_start(name, at)?)))
            .min_by(|(a, sa, _), (b, sb, _)| {
                (self.running(a) as u128 * sb.weight as u128)
                    .cmp(&(self.running(b) as u128 * sa.weight as u128))
                    .then(self.last_starts.get(*a).cmp(&self.last_starts.get(*b)))
            })
            .map(|(name, _, kind)| (name.clone(), kind))
    }

    /// The kind a Project may start now, if it may start a Child at all: it is
    /// enabled (it has state), awake, not Held, past the gap a counted failure leaves, and has
    /// remaining Demand for a kind. Demand is only ever above zero after a reading, so that covers a Project
    /// whose latest probe gave one: a failed probe clears Demand.
    /// While Backing off it starts only a Trial Child: once the wait is due, none
    /// is running, and never recover.
    fn may_start(&self, project: &str, at: Duration) -> Option<Kind> {
        let capped = self
            .projects
            .get(project)
            .and_then(|p| p.cap)
            .is_some_and(|cap| self.running(project) >= cap);
        if capped
            || self.is_asleep(project)
            || self.is_paused(project)
            || self.is_held(project)
            || self.retry_at.get(project).is_some_and(|due| at < *due)
        {
            return None;
        }
        match self.backing_off.get(project) {
            Some(back_off) if back_off.trial.is_some() || at < back_off.due => None,
            Some(_) => self.next_kind(project, true),
            None => self.next_kind(project, false),
        }
    }

    /// Recover while none runs for the Project; then security while none runs;
    /// then research while none runs, so a long work queue never starves any
    /// of them; then work; then research again and recover again while their
    /// Demand remains. There is no security again: a Project has at most one
    /// security Child at a time. `None` when no kind has Demand left.
    /// A Trial Child never recovers and never runs security: it is there to
    /// show whether new work succeeds.
    /// A Project whose Code Forge has no pull requests never recovers: the
    /// operator relabels its Stranded claims.
    fn next_kind(&self, project: &str, trial: bool) -> Option<Kind> {
        let running = |kind| {
            self.children
                .iter()
                .any(|c| c.project == project && c.kind == kind && c.ended_at.is_none())
        };
        let spent = |kind| {
            self.projects
                .get(project)
                .is_some_and(|state| state.spent.contains_key(&kind))
        };
        let has_pull_requests = self
            .projects
            .get(project)
            .is_some_and(|state| state.has_pull_requests);
        let may_recover = !trial
            && has_pull_requests
            && !spent(Kind::Recover)
            && self.remaining(project, Kind::Recover) > 0;
        if may_recover && !running(Kind::Recover) {
            Some(Kind::Recover)
        } else if !trial
            && !spent(Kind::Security)
            && !running(Kind::Security)
            && self.remaining(project, Kind::Security) > 0
        {
            Some(Kind::Security)
        } else if !spent(Kind::Research)
            && !running(Kind::Research)
            && self.remaining(project, Kind::Research) > 0
        {
            Some(Kind::Research)
        } else if !spent(Kind::Work) && self.remaining(project, Kind::Work) > 0 {
            Some(Kind::Work)
        } else if !spent(Kind::Research) && self.remaining(project, Kind::Research) > 0 {
            Some(Kind::Research)
        } else if may_recover {
            Some(Kind::Recover)
        } else {
            None
        }
    }

    /// Answers a Request at take-up. One older than the longest age is refused as stale before
    /// anything else; one made in the future (no `age`) is not stale. A check-now is accepted
    /// whether its probe is already running or starts now, since either way the reading that
    /// follows is the answer to it. An abort is accepted only for a `child` still running here,
    /// and refused as no such Child otherwise.
    fn take_up(
        &mut self,
        request: Request,
        child: Option<ChildId>,
        age: Option<Duration>,
        at: Duration,
    ) -> Vec<Action> {
        if age.is_some_and(|age| age > self.requests_max_age) {
            return vec![refused(request, Refusal::Stale)];
        }
        if request.kind == RequestKind::Abort {
            let running = child.filter(|id| {
                self.children
                    .iter()
                    .any(|c| c.id == *id && c.ended_at.is_none())
            });
            return match running {
                Some(child) => vec![accepted(request), Action::AbortChild { child }],
                None => vec![refused(request, Refusal::NoSuchChild)],
            };
        }
        let base = self.base_interval;
        let Some(state) = self.projects.get_mut(&request.target) else {
            let reason = if self.box_order.contains(&request.target) {
                Refusal::Disabled
            } else {
                Refusal::NoSuchProject
            };
            return vec![refused(request, reason)];
        };
        let try_again = request.kind == RequestKind::TryAgain;
        let reason = if state.pause.is_some() {
            Some(Refusal::Paused)
        } else if state.asleep {
            Some(Refusal::Asleep)
        } else if try_again {
            (!self.backing_off.contains_key(&request.target)).then_some(Refusal::NotBackingOff)
        } else if state.rate_limited {
            Some(Refusal::RateLimited)
        } else {
            None
        };
        if let Some(reason) = reason {
            return vec![refused(request, reason)];
        }
        if try_again {
            return self.bring_trial_forward(request, at);
        }
        // A failing Project's interval is the failure back-off's; only a reading that works ends it.
        if !state.failing {
            state.interval = base;
            state.growing = false;
        }
        let probe = state
            .next_probe
            .take_if(|due| Some(*due) != state.reask_due)
            .map(|_| Action::Probe {
                project: request.target.clone(),
            });
        let mut actions = vec![accepted(request)];
        actions.extend(probe);
        actions
    }

    /// Ends the Backing-off wait now. Backing off, the wait's length and the retry gap are
    /// untouched, and the start gate still holds the Trial for a Slot, the Cap or a hold. A wait
    /// already ended or a Trial running gets an acceptance only.
    fn bring_trial_forward(&mut self, request: Request, at: Duration) -> Vec<Action> {
        let project = request.target.clone();
        let mut actions = vec![accepted(request.clone())];
        let Some(back_off) = self
            .backing_off
            .get_mut(&project)
            .filter(|b| b.trial.is_none() && b.due > at)
        else {
            return actions;
        };
        back_off.due = at;
        actions.push(Action::Publish(Box::new(
            events::Event::TrialBroughtForward {
                project,
                request: request.id,
            },
        )));
        actions.extend(self.fill_all(at));
        actions
    }

    /// Not a success, so it leaves a failing Project's interval alone.
    fn reset_interval(&mut self, project: &str, at: Duration) -> Vec<Action> {
        let source = &mut *self.source;
        let base = self.base_interval;
        let due = self
            .projects
            .get_mut(project)
            .filter(|state| !state.failing)
            .and_then(|state| {
                let soon = due_after(source, at, base);
                state.reset_interval(base, soon)
            });
        due.map(|at| Action::SetTimer {
            timer: Timer::Probe(project.to_string()),
            at,
        })
        .into_iter()
        .collect()
    }

    /// Folds a Child's ending into its Project's failure count; the actions when the count
    /// newly reaches the threshold, when a failure doubles the wait (a re-armed Trial timer),
    /// or when a `Complete` ends Backing off. A recover Child's settle counts neither way: it
    /// settles what an earlier Child left, so its outcome says nothing of the Project's health.
    /// A security Child whose Box started (`boxed`) counts neither way whatever its ending: its
    /// sweep of a source says nothing of the Project's work. One that failed before its Box
    /// started counts as any Child does.
    fn count_ending(
        &mut self,
        project: &str,
        kind: Kind,
        boxed: bool,
        ending: Option<Ending>,
        at: Duration,
    ) -> Vec<Action> {
        let Some(ending) =
            ending.filter(|_| kind != Kind::Unknown && !(kind == Kind::Security && boxed))
        else {
            return Vec::new();
        };
        match ending {
            Ending::Complete | Ending::SettledFailing | Ending::SettledSpent
                if kind == Kind::Recover =>
            {
                Vec::new()
            }
            Ending::Complete => {
                self.failures.remove(project);
                self.retry_at.remove(project);
                self.backing_off
                    .remove(project)
                    .map(|_| {
                        Action::Publish(Box::new(events::Event::BackingOffEnded {
                            project: project.to_string(),
                        }))
                    })
                    .into_iter()
                    .collect()
            }
            Ending::SettledFailing | Ending::Failed => self.count_failure(project, at),
            Ending::SettledSpent | Ending::Excused => Vec::new(),
        }
    }

    /// A counted failure also holds the Project's next start back one base interval, so
    /// a Project's failing Children start no closer than one base interval apart.
    fn count_failure(&mut self, project: &str, at: Duration) -> Vec<Action> {
        let due = due_after(&mut *self.source, at, self.base_interval);
        self.retry_at.insert(project.to_string(), due);
        let mut actions = vec![Action::SetTimer {
            timer: Timer::Retry(project.to_string()),
            at: due,
        }];
        actions.extend(self.count_toward_backing_off(project, at));
        actions
    }

    fn count_toward_backing_off(&mut self, project: &str, at: Duration) -> Vec<Action> {
        let count = self.failures.entry(project.to_string()).or_default();
        *count = count.saturating_add(1);
        if *count < self.backing_off_threshold {
            return Vec::new();
        }
        if let Some(back_off) = self.backing_off.get_mut(project) {
            back_off.wait = back_off
                .wait
                .saturating_mul(2)
                .min(self.backing_off_ceiling)
                .max(back_off.wait);
            if back_off.trial.is_some() {
                // The Trial Child's end starts the wait, from the doubled length.
                return Vec::new();
            }
            back_off.due = due_after(&mut *self.source, at, back_off.wait);
            return vec![Action::SetTimer {
                timer: Timer::Trial(project.to_string()),
                at: back_off.due,
            }];
        }
        let wait = self.backing_off_first_wait;
        let due = due_after(&mut *self.source, at, wait);
        self.backing_off.insert(
            project.to_string(),
            BackOff {
                wait,
                due,
                trial: None,
            },
        );
        vec![
            Action::Publish(Box::new(events::Event::BackingOff {
                project: project.to_string(),
            })),
            Action::SetTimer {
                timer: Timer::Trial(project.to_string()),
                at: due,
            },
        ]
    }

    /// A Trial Child that ended without leaving Backing off starts the next wait. Run it
    /// after every failure that end counts, so a doubled wait is the one used.
    fn end_trial(&mut self, project: &str, child: ChildId, at: Duration) -> Vec<Action> {
        let Some(back_off) = self
            .backing_off
            .get_mut(project)
            .filter(|b| b.trial == Some(child))
        else {
            return Vec::new();
        };
        back_off.trial = None;
        back_off.due = due_after(&mut *self.source, at, back_off.wait);
        vec![Action::SetTimer {
            timer: Timer::Trial(project.to_string()),
            at: back_off.due,
        }]
    }

    /// The Model accounts with a Child waiting out a limit.
    fn limited_accts(&self) -> BTreeSet<Option<String>> {
        self.children
            .iter()
            .filter(|c| c.ended_at.is_none() && c.waiting)
            .map(|c| c.acct.clone())
            .collect()
    }

    /// `actions` led by one Record per account that became limited or released since `before`.
    /// Leading, so a release is written before the Children it lets start.
    fn with_acct_records(
        &self,
        before: &BTreeSet<Option<String>>,
        actions: Vec<Action>,
    ) -> Vec<Action> {
        let after = self.limited_accts();
        let released = before
            .difference(&after)
            .cloned()
            .map(|acct| events::Event::ModelAccountReleased { acct });
        let limited = after
            .difference(before)
            .cloned()
            .map(|acct| events::Event::ModelAccountLimited { acct });
        released
            .chain(limited)
            .map(|event| Action::Publish(Box::new(event)))
            .chain(actions)
            .collect()
    }

    /// Whether a running Child of the Project's Model account is waiting out a limit.
    fn acct_limited(&self, project: &str) -> bool {
        let Some(state) = self.projects.get(project) else {
            return false;
        };
        self.children
            .iter()
            .any(|c| c.ended_at.is_none() && c.waiting && c.acct == state.model_acct)
    }

    /// When the Project's awake state next changes: the earlier of the host's window and its own
    /// changing. A change of one window may leave the other closed, so the state is read
    /// again at that time.
    fn next_window_change(&self, own: &[Span], at: Duration) -> Option<Duration> {
        let unix = self.unix(at);
        let host = awake::next_change(&self.host_window, &self.zone, unix);
        let own = awake::next_change(own, &self.zone, unix);
        let change = host.into_iter().chain(own).min()?;
        Some(
            Duration::from_secs(u64::try_from(change).unwrap_or(0))
                .saturating_sub(self.wall_origin),
        )
    }

    /// Sets a timer for the Project's next window change, unless one is already set for it.
    fn arm_window(&mut self, project: &str, at: Duration) -> Option<Action> {
        let state = self.projects.get(project)?;
        let next = self.next_window_change(&state.awake_window, at);
        let state = self.projects.get_mut(project)?;
        if state.window_due == next {
            return None;
        }
        state.window_due = next;
        Some(Action::SetTimer {
            timer: Timer::Window(project.to_string()),
            at: next?,
        })
    }

    /// Reads the Project's awake state at `at`: one event when it changed, then a timer for its
    /// next change.
    fn sync_window(&mut self, project: &str, at: Duration) -> Vec<Action> {
        let Some(state) = self.projects.get(project) else {
            return Vec::new();
        };
        let asleep = !self.awake_at(&state.awake_window, at);
        let changed = asleep != state.asleep;
        if let Some(state) = self.projects.get_mut(project) {
            state.asleep = asleep;
        }
        let project = project.to_string();
        let event = match (changed, asleep) {
            (false, _) => None,
            (true, true) => Some(events::Event::ProjectAsleep {
                project: project.clone(),
            }),
            (true, false) => Some(events::Event::ProjectAwake {
                project: project.clone(),
            }),
        };
        let mut actions: Vec<Action> = event
            .into_iter()
            .map(|event| Action::Publish(Box::new(event)))
            .collect();
        actions.extend(self.arm_window(&project, at));
        if changed && !asleep {
            actions.extend(self.wake_checks(&project, at));
        }
        actions
    }

    /// Whether the host's window and `own` are both open at `at`: a Project is awake only
    /// inside both.
    fn awake_at(&self, own: &[Span], at: Duration) -> bool {
        let unix = self.unix(at);
        awake::awake(&self.host_window, &self.zone, unix) && awake::awake(own, &self.zone, unix)
    }

    fn unix(&self, at: Duration) -> i64 {
        i64::try_from(self.wall_origin.saturating_add(at).as_secs()).unwrap_or(i64::MAX)
    }

    /// A Project just woken is probed as after a start and has its sweep fall due: what
    /// timers fired while it slept were ignored, so nothing has looked at its Forge since.
    fn wake_checks(&mut self, project: &str, at: Duration) -> Vec<Action> {
        if self.stopping {
            return Vec::new();
        }
        let Some(state) = self.projects.get_mut(project) else {
            return Vec::new();
        };
        let mut actions = Vec::new();
        // A Paused Project is probed when its pause ends; its sweep still goes on.
        if state.pause.is_none() {
            actions.push(place_probe(
                &mut *self.source,
                self.base_interval,
                state,
                project,
                at,
            ));
        }
        actions.extend(self.sweep_now(project, at));
        // Its check was skipped at enabling, or has not passed since.
        if !self.runtime_passing.contains(project) {
            actions.extend(self.ask_check(project));
        }
        // A check that fell due while asleep was ignored and left no timer behind.
        if self.runtime_due.get(project).is_some_and(|due| *due <= at) {
            actions.push(Action::SetTimer {
                timer: Timer::RuntimeCheck(project.to_string()),
                at,
            });
        }
        actions
    }

    /// Asks for a Runtime check unless one is still running.
    fn ask_check(&mut self, project: &str) -> Option<Action> {
        self.runtime_checking
            .insert(project.to_string())
            .then(|| Action::CheckRuntime {
                project: project.to_string(),
            })
    }

    /// Asks for a sweep unless one is still running, and sets the next one's timer.
    fn sweep_now(&mut self, project: &str, at: Duration) -> Vec<Action> {
        let Some(state) = self.projects.get_mut(project) else {
            return Vec::new();
        };
        let due = due_after(&mut *self.source, at, self.sweep_interval);
        state.next_sweep = Some(due);
        let timer = Action::SetTimer {
            timer: Timer::Sweep(project.to_string()),
            at: due,
        };
        if state.sweeping {
            return vec![timer];
        }
        state.sweeping = true;
        vec![
            Action::Sweep {
                project: project.to_string(),
            },
            timer,
        ]
    }

    /// Ends a Project's pause. It is probed as when it wakes, which is what an asleep or stopped
    /// core would do for it later, and may start Children again. Its sweeps never stopped and
    /// Backing off was kept, so nothing else needs redoing.
    fn lift_pause(&mut self, project: &str, at: Duration) -> Vec<Action> {
        let Some(state) = self.projects.get_mut(project) else {
            return Vec::new();
        };
        if state.pause.take().is_none() {
            return Vec::new();
        }
        let mut actions = Vec::new();
        if !self.stopping && !state.asleep {
            actions.push(place_probe(
                &mut *self.source,
                self.base_interval,
                state,
                project,
                at,
            ));
        }
        actions.extend(self.fill_all(at));
        actions
    }

    /// Takes up what a look found of a Project's pause file. A pause in force other than the held
    /// one is published; an ended one is asked to be removed, and is never published as a pause.
    fn look_at_pause(&mut self, project: &str, found: Option<Pause>, at: Duration) -> Vec<Action> {
        let Some(state) = self.projects.get_mut(project) else {
            return Vec::new();
        };
        if state.removing.is_some() {
            return Vec::new();
        }
        let Some(found) = found else {
            self.pause_stuck.remove(project);
            return self.resume_paused(project, at);
        };
        if found.ends <= at {
            state.removing = Some(found.clone());
            return vec![Action::RemovePause {
                project: project.to_string(),
                pause: found,
            }];
        }
        if state.pause.as_ref() == Some(&found) {
            return Vec::new();
        }
        let timer = Action::SetTimer {
            timer: Timer::PauseEnd(project.to_string()),
            at: found.ends,
        };
        let paused = Action::Publish(Box::new(events::Event::Paused {
            project: project.to_string(),
            made: found.made.clone(),
            origin: found.origin.clone().map(Into::into),
            ends: found.ends_stamp.clone(),
        }));
        state.pause = Some(found);
        vec![paused, timer]
    }

    /// Takes up what came of removing an ended pause.
    fn pause_removed(&mut self, project: &str, removal: Removal, at: Duration) -> Vec<Action> {
        let Some(removed) = self
            .projects
            .get_mut(project)
            .and_then(|state| state.removing.take())
        else {
            return Vec::new();
        };
        match removal {
            Removal::Removed => {
                self.pause_stuck.remove(project);
                let mut actions = vec![Action::Publish(Box::new(events::Event::PauseExpired {
                    project: project.to_string(),
                    ends: removed.ends_stamp,
                }))];
                actions.extend(self.lift_pause(project, at));
                actions
            }
            Removal::Left(None) => {
                self.pause_stuck.remove(project);
                self.resume_paused(project, at)
            }
            Removal::Left(Some(other)) => self.look_at_pause(project, Some(other), at),
            Removal::Failed(error) => {
                let mut actions = Vec::new();
                if self.pause_stuck.insert(project.to_string()) {
                    actions.push(Action::PauseStuck {
                        project: project.to_string(),
                        error,
                    });
                }
                actions.extend(self.lift_pause(project, at));
                actions
            }
        }
    }

    /// Publishes that a held pause is gone, and lifts it. Nothing is published when none is held.
    fn resume_paused(&mut self, project: &str, at: Duration) -> Vec<Action> {
        if !self.is_paused(project) {
            return Vec::new();
        }
        let mut actions = vec![Action::Publish(Box::new(events::Event::Resumed {
            project: project.to_string(),
        }))];
        actions.extend(self.lift_pause(project, at));
        actions
    }

    fn is_paused(&self, project: &str) -> bool {
        self.projects
            .get(project)
            .is_some_and(|state| state.pause.is_some())
    }

    fn is_asleep(&self, project: &str) -> bool {
        self.projects.get(project).is_some_and(|state| state.asleep)
    }

    fn is_held(&self, project: &str) -> bool {
        self.acct_limited(project)
            || self.holds.contains_key(project)
            || self.foreign.contains_key(project)
            || self.box_held.contains(project)
            || self.runtime_held.contains_key(project)
    }

    fn start_child(&mut self, project: &str, kind: Kind, at: Duration) -> Vec<Action> {
        let slot = (0..self.pool_size)
            .find(|s| {
                !self
                    .children
                    .iter()
                    .any(|c| c.ended_at.is_none() && c.slot == *s)
            })
            .expect("a free Slot exists while running Children number fewer than the Pool");
        let child = ChildId(self.next_child);
        self.next_child += 1;
        self.starting = Some(child);
        self.last_starts.insert(project.to_string(), at);
        if let Some(back_off) = self.backing_off.get_mut(project) {
            back_off.trial = Some(child);
        }
        self.children.push(Child {
            id: child,
            project: project.to_string(),
            kind,
            slot,
            started_at: at,
            claimed_at: None,
            issue: None,
            ended_at: None,
            found_nothing: false,
            ending: None,
            expired: false,
            acct: self
                .projects
                .get(project)
                .and_then(|p| p.model_acct.clone()),
            waiting: false,
            reset: None,
        });
        let mut actions = vec![
            Action::StartChild {
                child,
                project: project.to_string(),
                kind,
                slot,
            },
            Action::WriteEvent(Record::ChildStarted {
                child,
                project: project.to_string(),
                kind,
                slot,
            }),
            Action::SetTimer {
                timer: Timer::Turn(child),
                at: at.saturating_add(self.turn_bound),
            },
        ];
        // Explicit so the rule survives Demand no longer coming only from the latest reading.
        actions.extend(self.reset_interval(project, at));
        actions
    }
}
