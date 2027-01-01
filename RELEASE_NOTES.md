# Release notes

Katabatic runs spindrift work for several Projects on one host, filling a
single shared Pool of Slots. These notes are for operators who want to know
what each version changed without reading every commit. For the full
commit-level record, see [`CHANGELOG.md`](CHANGELOG.md).

A bullet tagged **⚠ Breaking** is a change that may need something changed on
your end, depending on how you use Katabatic. It won't affect everyone.

## 0.5.0 — 2027-01-01

The Dashboard is now an app that runs in your browser, drawing every page
from a JSON API instead of having the server render it.

No breaking changes.

- **The Dashboard is an app.** The Ledger, Projects, Events and Child pages
  are all drawn in the browser from an API under `/api/v0`. Following a
  link, filtering Events, or going Back and Forward no longer reloads the
  page. Events pages are fetched as soon as you point at a link, and a thin
  bar shows only when a change takes longer than a moment. Picking a Look or
  theme applies at once, and the browser remembers it, so new tabs open in
  it too. The actions (Abort, Check for work now, Pause, Resume, Try again)
  work as before.
- **Lighter polling.** An open page asks only whether anything changed, and
  an unchanged answer comes back with no body, which helps over slow links
  and SSH tunnels. The API is described at `/api/v0/openapi.json`, but it's
  for the Dashboard's own use and may change in any release, so don't build
  on it yet.
- **Pages pick up an upgrade on their own.** When Katabatic is upgraded
  under an open tab, the page notices, keeps its last figures on show, and
  reloads at a safe moment: your next click, when the tab is hidden, or
  after five idle seconds. It never reloads while you're typing or have the
  Look menu open.
- **More of a Child on the Ledger.** A busy Slot card now opens its Child
  right on the Ledger, logs and all, instead of going to a separate page,
  and the Ledger keeps its scroll position as the Child opens. A Child's
  page links its issue, PR and CI run. Recover Children that waited on CI
  now show the PR they waited on, including ones recorded before you
  upgrade (unless their events have already aged out).
- **Scroll for older Events.** The Events page loads older events as you
  scroll, the way History does, and both drop their Older link. Each says
  so when nothing older is left.
- **Tidier times.** A run's length reads the same everywhere (45s, 12m,
  1h 05m), and a running Child's elapsed time no longer shows fractions of
  a second. The header drops "Status written N ago", since Katabatic writes
  its status only when something happens, so a quiet, healthy Katabatic
  looked stale.

## 0.4.2 — 2026-12-29

Run Katabatic on a Mac, Hold Projects for credentials less often, and see on
the Dashboard what each Child is busy with.

No breaking changes.

- **Run on macOS.** Katabatic now builds and runs on a Mac, with each enabled
  Project on `podman`, `docker` or `rancher` (Rancher Desktop), since `bwrap`
  runs only on Linux. A `bwrap` Runtime there fails the build and names the
  setting to change. Building a Box image needs a Linux Nix builder, such as
  nix-darwin's `linux-builder`, and the Consumer flake must list its Darwin
  system. A `<NAME>_CMD` secret command on a Mac gets your account's own
  `TMPDIR`, so tools like `rbw` find the agent you already run. The new
  [host prerequisites](docs/host-prerequisites.md) page lists what each
  system needs.
- **Fewer credential Holds.** A Driver's env files and merges (pi's
  `PI_SETTINGS_CONTENT`, for example) are now optional: passed when a Secrets
  file supplies them, never a reason to Hold. A Driver key tied to a model
  prefix is required only when one of the Project's model tiers uses that
  prefix, so a pi Project whose tiers all use `anthropic/` needs only
  `ANTHROPIC_API_KEY`. The other keys still reach the Child if you supply
  them, and a failing `_CMD` line for an optional name doesn't Hold either.
- **The Dashboard says what a Child is doing.** Slot and Running cards name
  the pass in words, like "initial pass", "fix pass 2" or "resolving
  conflicts", instead of the raw phase. A Child building its Box image says
  so instead of a bare "claiming", and one waiting on CI says "waiting on CI"
  with a link to the CI run (or to the PR until a run is known). Image builds
  and CI waits also show up in the Events feed and on the Child's page.
- **Easier on SSH tunnels.** The Dashboard keeps a connection open for the
  next page request, so viewing it through an SSH tunnel no longer opens a
  new channel for every request.

## 0.4.1 — 2026-12-28

Supply a credential from a vault: a Secrets file line may name a command that
prints it.

No breaking changes.

- **Supply a credential by command.** A Secrets file line
  `<NAME>_CMD=<command>` supplies the credential `NAME` by running the command
  at every start, with nothing cached, so a rotated credential reaches the next
  Child. The launcher is given `NAME`, never `NAME_CMD`. It runs only for a name
  the Project declares, and a Project's own file wins over the host-wide one.
  The command runs through `sh -c` with no input, `/` as its working directory,
  the base variables only (not `extraVars`) and a search path holding
  Katabatic's own programs, then those the host-wide option
  `secretCommandPrograms` declares: with `[ pkgs.rbw ]`, `rbw get gh-token`
  runs by bare name, and without it a command names its vault tool by absolute
  path. A launcher's search path is unchanged. The command has 10 seconds. A
  command that fails, prints nothing or runs out of time Holds the Project,
  with the problem `command-failed`, `command-empty` or `command-timed-out`
  and the line number, never the output. The Hold ends by itself at a later
  start once the vault is unlocked. A slow command delays only its own
  Project. `SECRET_CMD` and a Connector row's `_CMD` are still not supported.

## 0.4.0 — 2026-12-27

Steer a running Katabatic: pause a Project, abort a Child, check for work or
retry now, from the command line or the Dashboard.

No breaking changes.

- **Pause and resume a Project.** `katabatic pause <project> [<length>]`
  holds a Project back for a length like `2h` or `1d`, and
  `katabatic resume <project>` ends it early. With no length the pause runs
  for the longest allowed, `pause.longest` (24 hours unless you set it), and
  it ends on its own when time is up. Both work whether or not Katabatic is
  running. `katabatic status` and the Dashboard show each pause and when it
  ends, and every pause, resume and expiry is recorded as an event.
- **Ask the running Katabatic to act.** `katabatic check-now <project>`
  looks for work right away instead of waiting for the next probe,
  `katabatic try-again <project>` cuts a Backing-off wait short and lets its
  Trial start, and `katabatic abort <child>` stops one running Child. Each
  waits for Katabatic's answer and exits non-zero if it's refused, isn't
  answered, or Katabatic isn't running. A Request older than
  `requests.maxAge` (30 seconds by default) is refused as stale, and every
  Request accepted or refused shows up in the events.
- **The same actions on the Dashboard, if you turn them on.** With
  `dashboard.actions.enable`, Running cards get an Abort button and each
  Project gets small glyph buttons for Check for work now, Pause or Resume,
  and Try again while it's backing off (each named on hover and focus), with
  the answer shown in place. Actions are off by default. On
  a non-loopback address the Dashboard won't start with them on unless you
  also set `dashboard.actions.behindAuthenticatingProxy`, since the Dashboard
  has no login of its own.
- **Smarter probing while the Pool is full.** When every Slot is busy, a
  Project that finds Demand waits a full idle ceiling before probing again,
  since it couldn't start a Child anyway. As soon as a Slot frees up that no
  one can fill, those slowed Projects are probed at once.
- **A calmer Dashboard.** Refreshes now update cards and rows in place, so
  focus and text selection survive and changes fade in and out (only if your
  system allows motion). A header link pauses live updates and keeps the
  pause across reloads and bookmarks. History loads older rows as you scroll,
  research Children show their verdict, GitHub Children link to their issue,
  and the Projects page spells out each setting with the flake text that sets
  it, ready to copy. History and Events rows stack and wrap on narrow screens.
- **Easier to use with a keyboard or screen reader.** Chart bars take focus
  to show their figures (Escape hides them), an open log scrolls from the
  keyboard, focus lands where you'd expect after opening or refreshing
  something, and pages have proper headings and landmarks. Every Look's text
  now meets AA contrast.

## 0.3.0 — 2026-12-25

A live web Dashboard, history in a database, Awake windows, shared usage
limits, Weight and Cap, and more Runtimes.

**⚠ Breaking changes** this release: event history moves from the daily
Events files into a SQLite database.

- **⚠ Breaking: history moves from the Events files into a database.**
  Katabatic no longer writes the daily files under `<state root>/events/`.
  Every event now goes into `<state root>/katabatic.db`, read through two
  views: `events_v1`, one row per event, and `children_v1`, one row per Child
  with how it ran and ended. Point scripts that read the files at those views
  instead, for example with `sqlite3 -readonly`, which the Home Manager module
  now installs. Old files are left where they are, neither imported nor
  removed, and `katabatic disk` keeps counting them until you delete them (its
  `--json` form is now schema 2). Going back to an earlier build writes files
  again and leaves a gap in the database.
- **A live, read-only Dashboard.** `katabatic-dashboard` is its own program
  (and, with the Home Manager module, its own service). Its front page, the
  Ledger, shows which Slots are busy, a card per running Child with a peek at
  its log, Slot use over the last 24 hours, and a history of finished
  Children you can filter by Project or to failures only, and page back
  through. While the tab is visible it refreshes every five seconds and shows
  times in your browser's time zone. It listens on `127.0.0.1:8098` by
  default (`dashboard.listenAddress`); a non-loopback address serves every
  Project's logs to anyone who can reach it, with no login. When you Apply a
  new build, the Dashboard switches to it on its own.
- **Open any Child where it sits.** Click a running or finished Child to see
  its Child log and each Pass log as tabs, followed live as they grow. A Pass
  log reads as tidy rows (what the agent said, which tools it ran) with a
  switch back to the raw text, and a finished Child shows whether its pull
  request merged, was left open or merged later. The Projects page has a card
  per Project with its Holds spelled out, `/events` is a filterable feed of
  one sentence per event, and the header offers a dozen colour looks, with the
  default set by `dashboard.look`. Events gain `pr-merged`, a Child that exits
  cleanly without claiming anything now ends as `nothing-claimed` instead of
  `failed`, and a routine Box rebuild that passes no longer writes an event.
- **Pause on a schedule or a usage limit.** Set `awakeWindow` (spans of the
  week) and `timeZone` for the host, and optionally narrow it per Project.
  Outside its window a Project is asleep: nothing is started, probed, swept or
  built for it, but running Children finish. When a Child starts waiting out
  a model usage limit, every Project on the same `modelAccount` (by default
  they all share the host's one) is Held until the wait ends. The status and
  the Dashboard show both.
- **Weight, Cap and fuller Slots.** A Project's `weight` sets its share of
  free Slots (Weight 2 is owed twice as many), `cap` limits how many Children
  it runs at once, and its own `probe.idleCeiling` lets it probe less often
  than the host when idle. `katabatic status` shows each Project's Weight and
  Cap. A Project can now run more than one research or recover Child at once,
  but only in Slots its work doesn't need. Two Projects on the same Issue
  Tracker and scope count each other's claims, so neither is Held for issues
  the other picked up, and a Project whose Code Forge has no pull requests
  never gets a recover Child.
- **More Runtimes, and a check before building.** The podman, docker and
  rancher programs and their helpers can be set under `runtimes.<name>`, and
  any of them can be an absolute path to a program already on the host
  instead of a package. `rancher` has no default, so point it at the
  `nerdctl` matching your Rancher Desktop install. Before building a
  Project's Box, Katabatic now runs spindrift's Runtime check and Holds the
  Project if the host can't run it.
- **Look before you Apply, and keep the State root tidy.**
  `katabatic compare [<old-build>] <new-build>` lists what a build changes for
  the host and each Project without touching anything. `katabatic disk`
  shows how much space each Project, the database and any leftovers take, and
  `katabatic stats <project>` prints spindrift's stats for one Project. Old
  logs, events and finished Children can be removed automatically with
  `logRemoval`, `eventsRemoval` and `childrenRemoval` (all off by default).
  The starter template (`nix flake init -t github:jordansmall/katabatic`)
  and plain systemd and launchd units help you get going without Home
  Manager, and the module sets up a launchd agent on macOS, though no Project
  can be built on Darwin yet.

## 0.2.0 — 2026-12-22

Apply a new build without stopping work, and the scheduling settings 0.1.1
only accepted now take effect.

**⚠ Breaking changes** this release: starting Katabatic now takes `run` and an
Applied build, and the scheduling core's constructor gained an argument.

- **⚠ Breaking: start Katabatic with `run`, from an Applied build.** The bare
  `bin/katabatic --state-root <dir>` now exits with a usage error. Apply your
  build once with `bin/katabatic apply <result> --state-root <dir>`, then
  start it with `bin/katabatic run --state-root <dir>`. You can drop
  `--state-root` altogether: it defaults to `$XDG_STATE_HOME/katabatic`, or
  `~/.local/state/katabatic` without it.
- **⚠ Breaking: `Core::new` takes the handed-over Children.** This only
  matters if you build on Katabatic's Rust library: pass an empty list as the
  new fourth argument when there are none.
- **Apply a build while Children keep running.** `katabatic apply <build>`
  checks that the new build can read what the running one left, moves the
  Applied link, and waits (5 minutes by default, `appliedBuild.applyWait`)
  until the running Katabatic has replaced itself with it. Running Children
  are handed across to the new build rather than stopped. To go back, apply
  the earlier build. Older builds that still have Children running are kept
  safe from garbage collection until those Children end. A new Home Manager
  module (`services.katabatic.enable`) runs the Applied build as a user
  service, and stopping it drains rather than aborts.
- **See what's going on with `katabatic status`.** It shows whether Katabatic
  is running, each Slot and who holds the starting turn, and per Project its
  Holds, Backing off, probe interval, last late-merge sweep, External
  blockers, Stranded claims and any leftover or older-build Children. Add
  `--json` for a stable form to script against. Every event now also lands
  in a daily file under `<state root>/events/`, and a probe or refusal that
  keeps failing is reported once instead of on every try.
- **Scheduling settings now do something.** A Project whose Children keep
  failing goes into Backing off and gets a single Trial Child after a wait,
  an idle Project is probed less and less often up to `probe.idleCeiling`,
  and each Project gets a late-merge sweep every 10 minutes. Free Slots are
  shared by how many Children each Project already has, not by name order.
  Repeated waits get a little random spread so Projects don't all retry at
  once, and a rate-limited probe waits out the limit.
- **Boxes are built first, and claims are looked after.** Katabatic builds
  each Project's Box before starting any Children for it, rebuilds it every
  `checkInterval`, and retries a failed build with a growing wait. Stranded
  claims get a recover Child before new research or work starts. A Project
  whose issues are claimed by someone outside Katabatic is Held, and
  Children left behind by a Katabatic that died are stopped at the next
  start.
- **More control in the Configuration flake.** Each Project can name its own
  Runtime, Driver and Secrets file, `extraVars` passes non-secret variables
  to every launcher, and a Project can be disabled so its Consumer flake
  isn't even read. The build now fails early, with the way out, on setups
  Katabatic can't run: two enabled Projects drawing from one queue, a
  Consumer flake's spindrift outside the supported series, and a local
  Issue Tracker or Code Forge, among others. Consumer settings that are the
  host's to decide are listed in the description rather than silently
  dropped.

## 0.1.1 — 2026-12-21

First release: build a Configuration flake and let Katabatic run its
Projects' Children in one shared Pool.

No breaking changes.

- **One flake describes the host.** You declare the Pool size, the Runtime
  (`bwrap` for now), a git name and email, and each Project's Consumer flake
  in your own flake with `katabatic.lib.mkConfiguration`. Building it gives
  you the `katabatic` program, each Project's launcher, and a description of
  the whole setup. A misspelled option, an unusable Project name or a
  Consumer flake that won't build fails the evaluation and says what to fix.
- **Consumers can't change the host's programs.** Katabatic builds `bwrap`,
  `pasta` and the rest from its own pinned packages, so a Consumer's overlays
  never reach them, and the Runtime is always the Configuration's choice.
  Box recipes are kept but not built, so one broken Box doesn't fail the
  whole build.
- **Katabatic fills the Pool from Demand.** `bin/katabatic --state-root <dir>`
  asks each Project how much research and work is waiting, then starts
  Children into free Slots while there is some. Only one Child at a time is
  starting up, so two never race for the same issue, and a slow starter
  gives up its turn after `child.turnBound` (2 minutes by default). Research
  runs one Child at a time per Project. For now free Slots go to Projects in
  name order, and the Backing off, idle probe ceiling and late-merge sweep
  settings are accepted but not acted on yet.
- **Launchers start clean.** Each launcher runs in its Project's own state
  directory with an environment built from scratch, so nothing leaks in from
  the shell that started Katabatic. Git sees only the name and email you
  declared, not your home directory's git config.
- **Credentials come from a Secrets file.** Point `secretsFile` at a plain
  `NAME=value` file outside the Nix store. It's read as data, never run as
  shell, and re-read at every start, and each Project gets only the
  credentials its Consumer flake needs. If one is missing, or the file is
  absent, readable by others or malformed, the Project is Held: nothing new
  starts for it, a `held` line names what's missing (never a value), and the
  hold lifts by itself once you fix it.
- **Every event is one line on stdout.** Demand readings, failed probes with
  the launcher's own error, Child starts with the path to the Child log,
  claims, and Child ends with their outcome, PR and note all show up as
  single greppable lines.
- **Stopping is drain, then abort.** The first SIGTERM or SIGINT stops new
  starts and asks running Children to finish up. A second asks them to
  abort, and Katabatic waits at most `child.abortWait` (2 minutes by default)
  for each before giving up on it.
