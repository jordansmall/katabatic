# Release notes

Katabatic runs spindrift work for several Projects on one host, filling a
single shared Pool of Slots. These notes are for operators who want to know
what each version changed without reading every commit. For the full
commit-level record, see [`CHANGELOG.md`](CHANGELOG.md).

A bullet tagged **⚠ Breaking** is a change that may need something changed on
your end, depending on how you use Katabatic. It won't affect everyone.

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
