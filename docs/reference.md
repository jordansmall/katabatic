# As-built reference

What Katabatic does today, as built. Terms in capitals are defined in
[`CONTEXT.md`](../CONTEXT.md).

## Starting a launcher

Every launcher Katabatic starts for a Project goes through one module,
`src/launch.rs`. A start is given the Project's facts (its name, launcher,
Runtime program and helper programs), the host-wide settings and a time
limit, all as plain values. It reports by sending a message, never by
returning the outcome to its caller.

### The state directory

- A launcher runs with `projects/<name>/` under the State root as its working
  directory. That directory is not a checkout and holds no `harness.env`.
- Katabatic creates the directory the first time a start for the Project
  needs it, and only then writes `katabatic-stamp.json` in it, recording
  `created_by` and `created_at_unix`. A directory that already exists is
  never stamped or rewritten, so a stamped directory is one whose whole
  history Katabatic holds.
- Katabatic's own files in a state directory start with `katabatic-`;
  spindrift's live under `.spindrift/`.
- Katabatic never deletes a state directory, a disabled or removed Project's
  included, and does not touch any directory under `projects/` that matches
  no Project. It does remove old logs from the state directory of a Project in
  the description when `logRemoval` is enabled (see
  [Removing old files](#removing-old-files)).
- Each start that gets past the credential check and creates or finds its
  state directory sends a `StateDirectory` report before the launcher is
  spawned: `Created` with the stamp time it wrote, when it created the
  directory; `Stamped` with the stamp's `created_at_unix`, when the directory
  already existed with a stamp; or `Unstamped`, when it existed with no stamp
  or one that does not parse. A probe hands it to the core as
  `Event::StateDirectory` before its reading, even when its launcher fails to
  start; a Child's start ignores it, and a Box build forwards it to the core
  as a probe does (see [A Box build](#a-box-build)).
- A Project name must be a single path component (not empty, `.` or `..`,
  and without `/` or NUL), and the launcher must be an absolute path. Anything else
  is refused before anything is created.

### The environment

A launcher inherits nothing from Katabatic's own process environment. It gets
exactly:

| Variable              | Value                                                              |
| --------------------- | ------------------------------------------------------------------ |
| `PATH`                | the Project's own Runtime's program directory, then each of its helper programs' directories, then Katabatic's own program directories, in that order; a Box build adds the Nix program's directory last (see [A Box build](#a-box-build)) |
| `HOME`                | the home directory of the account Katabatic runs as, from the account database |
| `USER`                | that account's login name                                          |
| `XDG_RUNTIME_DIR`     | `/run/user/<uid>` on Linux; not set on macOS, which has no `/run/user` |
| `TMPDIR`              | `/tmp`                                                             |
| `LANG`                | `C.UTF-8`                                                          |
| `GIT_CONFIG_GLOBAL`   | the build's git configuration (`host.gitConfig`), holding only the `git.name` and `git.email` options |
| `GIT_CONFIG_NOSYSTEM` | `1`                                                                |

The two git variables replace git's own configuration files: git reads
neither the home directory's `.gitconfig`, `$XDG_CONFIG_HOME/git/config` nor
the system configuration. spindrift's launcher asks git for the commit name
and email when the Consumer flake sets none, so it gets the Configuration's,
and an address rewrite in the home directory's configuration does not apply.
`HOME` is still the real one; ssh keys and package registry credentials in it
are not affected.

The host-wide extra non-secret variables are added on top. An extra variable
that would replace one of the names above, whose name is empty or contains
`=` or NUL, or whose value contains NUL, is refused before anything is
created. There are no per-Project variables. The Project's credentials (see
[Credentials](#credentials)) are added after the extra variables. Two
starts with the same inputs and the same Secrets files get the same
environment.

A run may also carry its own non-secret variables (`Run.env`), set after the
credentials so that a credential's name cannot displace one, under the same
name and NUL rules and also refused for `SPINDRIFT_REPORT_FD`.

When a run carries a report pipe (`Run.report_pipe`, the write end of a pipe
made with `launch::report_pipe()`), the launcher is also given that pipe as
descriptor 3 and `SPINDRIFT_REPORT_FD=3`, which is how spindrift is told where
to write its records. Katabatic closes its own copy of the write end once the
launcher is started, or at once when nothing is started (a Held start), so the
reader sees end-of-file when the launcher and its descendants are gone.

The launcher is started by its absolute path; nothing is looked up on the
host by name, and starting it evaluates no Nix and builds nothing.

### Programs the launcher runs by name

Line numbers in this section are at spindrift `dda6afe`, the pinned source
when it was written.

The launcher's effective `PATH` holds, in order, the programs of spindrift's
own wrapper (`git`, coreutils and `sqlite3`, its `runtimeInputs`,
`lib/mkHarness.nix:1767-1771`), then the `PATH` from the table above, which
only Katabatic's program sets. The Project's own Runtime's program and helper
programs come first in that `PATH`; by default these are `bwrap`, `pasta` and
`sh` on bwrap, `podman` alone on podman and `docker` alone on docker. A
Runtime with no Project on it adds nothing, and rancher's program has no
default (see [The Configuration flake](#the-configuration-flake)).
Inside a
Box, `PATH` is set by bwrap to the Box's own agent environment
(`--setenv PATH <agentEnv>/bin`, `bwrap.go:634`), so what a Child runs inside
its Box (its toolchain's `nix develop`, `bash`, its own `git`) never comes
from this search path. Only `pasta` inherits the launcher's `PATH`, to exec
`sh` and `bwrap` (`bwrap.go:1242`).

Every program the launcher runs by bare name on the host for a Demand probe
or a Child on the bwrap Runtime, and who holds it (paths are under
`cmd/launcher/`, `bwrap.go` and `generation.go` under
`internal/runner/bwrap/`):

| Program   | Run for                                                                                                                                   | Held by                                     |
| --------- | ----------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------- |
| `bwrap`   | the Runtime check, every Box start (`bwrap.go:697,709`), the Connector sandbox (`bwrap.go:2312`)                                          | the Runtime program, Katabatic's by default |
| `pasta`   | the Runtime check (`bwrap_validate.go:70,77`), a Box start's network (`bwrap.go:711`)                                                     | a helper program, Katabatic's by default    |
| `sh`      | `pasta`'s step before `bwrap` (`bwrap.go:702,707`)                                                                                        | a helper program, Katabatic's by default    |
| `git`     | a Child's host-side forge, bundle and ledger work (`internal/gitexec/gitexec.go:23`, `internal/forge/`, `inputdoc.go:42`)                 | spindrift's wrapper                         |
| `sqlite3` | the Nix store database snapshot (`generation.go:399,541`)                                                                                 | spindrift's wrapper                         |
| `true`    | the overlay probe of the Runtime check (`bwrap_validate.go:127`)                                                                          | spindrift's wrapper (coreutils)             |
| `nix`     | re-rooting a Box generation whose GC roots were reclaimed (`generation.go:222`)                                                           | not held                                    |

`nix` is left out on purpose: a failure only prints a warning
(`generation.go:225-227`) and the start goes on, and adding `nix` would bring
a large toolset onto the search path. The `nixProgram` option below is not
this `nix`: its directory reaches the search path of a Box build only (see
[A Box build](#a-box-build)), never of a probe, a sweep or a Child.

On the `podman`, `docker` and `rancher` Runtimes, spindrift's oci adapter runs
the Runtime's own client by bare name for every probe and Child
(`cli: runner.BinaryFor(cfg.Runtime)`, `internal/runner/oci/oci.go:117`). The
name is the Runtime's, except that `rancher`'s is `nerdctl`
(`internal/runner/vocabulary.go:12-13`). Katabatic links each Project's
Runtime program under that name, alone in its directory (see
[The environment](#the-environment)):

| Program    | Run for                                                                                                                                                                                      | Held by                                                          |
| ---------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------- |
| `podman`   | the Runtime check (`validate.go:28-29`), its start probe (`oci/prerequisites.go:40-49`), every Box start and stop (`oci.go:1142,1273`), and `podman machine inspect` (`oci/podmanmachine.go:25,30`) | the Runtime program, Katabatic's by default                      |
| `docker`   | the same, without the machine query                                                                                                                                                          | the Runtime program, Katabatic's docker client by default        |
| `nerdctl`  | the same, without the machine query                                                                                                                                                          | the Runtime program, the operator's location; there is no default |
| `git`      | as under bwrap (`internal/gitexec/gitexec.go:23`)                                                                                                                                            | spindrift's wrapper                                              |
| `nix`      | a Box build only (`oci.go:259`, `nix build <drv>^* --no-link`)                                                                                                                               | not held on the search path; a Box build adds the `nixProgram` directory |

`sh` is not held. A `<NAME>_CMD` secret command runs Katabatic's own shell by
its absolute path, not one found on this search path (see
[Credentials](#credentials)), and the `sh` at `oci.go:432` runs inside the
builder container, which is off (see
[What building does](#what-building-does)). A probe, sweep or Child start runs
no `nix` on these Runtimes either, for the reason given above.

The helper programs of these three Runtimes are empty by default. nixpkgs'
`podman` sets its own `PATH` and hard-codes the helpers it runs
(`pkgs/by-name/po/podman/package.nix:128-129`), and spindrift runs nothing
else by bare name on them, so Katabatic has none to add. Rootless `podman`
needs `newuidmap` and `newgidmap`, which are setuid helpers the distribution
installs; an operator adds each by its location in
`runtimes.podman.helperPrograms`.

On the bwrap Runtime, a probe, sweep or Child start never reaches
`launcher build`'s `nix` and
`nix-store` (`bwrap.go:1813,1817,1837,2184`; Children run with `--no-build`,
see `child::start` in `src/child.rs`), continuous dispatch (off,
`--continuous-dispatch=0`), `gh` (quickstart only) or `podman` (another
Runtime), so their search path holds none of them.

### Credentials

Credentials reach a launcher only from Secrets files, and a Box build's start
(see [A Box build](#a-box-build)) reads none. Every other start is given up to
two: the host-wide one (`Host.secrets_file`), offered to every Project, and the
Project's own (`Project.secrets_file`). Both are optional. A Project declares
two kinds of credential name. Its credential rules (`Project.credentials`) are
required: a rule lists alternative names, and any one of them meets it. Its
optional names (`Project.optional`) are never required: they are a Driver's
env files and merges, and the names of each Driver rule whose model prefix no
tier uses, which spindrift passes when it is given them and does without
otherwise. Every alternative a file supplies is passed, not only the
first, so the launcher can use whichever it prefers. A name a file holds that
the Project declares neither way is dropped without error. When both files
hold a declared name, the Project's own value wins, required or optional. A
name in both a rule and the optional names is required.
A declared name outside `[A-Za-z_][A-Za-z0-9_]*`, or one of the base
variables above, is refused before anything is created, optional or not. So
is a rule with no alternatives.

A Secrets file is `NAME=value` lines read as data, and `NAME_CMD=command`
lines that supply a value by command (see
[A secret command](#a-secret-command)). Nothing is sourced as shell.

- The value is everything after the first `=`, taken literally: no quoting,
  trimming or expansion. Lines split on `\n` only, so a CRLF file leaves a
  trailing carriage return in each value.
- An empty line, or a line starting with `#`, is skipped.
- A line with no `=`, a name outside `[A-Za-z_][A-Za-z0-9_]*`, a NUL, or
  bytes that are not valid UTF-8 make the whole file malformed. The problem
  names a line number, never the line.
- Katabatic opens the file itself, with a non-blocking open so a FIFO at the
  path cannot hang a start, and checks the opened file rather than the path.
  It must be a regular file, and a file whose mode has the "other" read bit
  is refused.

The files are read afresh at every start and nothing is cached. A launcher
that is already running keeps the values it started with; a changed file
reaches only the next start. The read happens when the core asks for the
start, on a thread of that start's own, and the start then runs with what was
read. A slow read holds up only that start: other Projects' starts, the
core's timers and its requests carry on.

#### A secret command

A line whose name ends in `_CMD` and whose stem is itself a valid name
supplies the credential named by the stem: `VAULT_TOKEN_CMD=...` supplies
`VAULT_TOKEN`. The launcher is given `VAULT_TOKEN`, never `VAULT_TOKEN_CMD`.
Only the last `_CMD` is cut, so `X_CMD_CMD` supplies `X_CMD`, and a bare `_CMD`
is a plain name.

- It runs only for a name the Project declares, required or optional. An
  undeclared `_CMD` line is never run, nor is one the Project's own file
  shadows: the Project's own file wins per name over the host-wide one,
  whichever form either uses.
- One file that holds both `NAME` and `NAME_CMD` is malformed at the later
  line.
- It runs at every start that reads a file (a Demand probe, a sweep or a
  Child), afresh, with nothing cached. A Box build and the Runtime check read
  no Secrets file and so run none. It runs on the start's own thread, so a slow
  command delays only that Project. A probe, a sweep and a Child start for the
  same Project may each run the command, sometimes at the same time, so a vault
  that prompts can prompt more than once.
- Katabatic runs `sh -c <command>` with its own shell: dash, by the absolute
  path the Nix build bakes in, or `/bin/sh` in a plain cargo build. Standard
  input is `/dev/null`, standard error is discarded and the working directory
  is `/`. The command has its own process group, killed at the limit.
- Its environment is the base variables a launcher gets (`PATH`, `HOME`,
  `USER`, `XDG_RUNTIME_DIR` on Linux only, `TMPDIR`, `LANG`,
  `GIT_CONFIG_GLOBAL`, `GIT_CONFIG_NOSYSTEM`), not the host's extra variables, and `PATH` holds
  Katabatic's own program directory, then the directories of the host's
  `secretCommandPrograms`. With `secretCommandPrograms = [ pkgs.rbw ];`,
  `GH_TOKEN_CMD=rbw get gh-token` runs by bare name; without it the command
  names the vault tool by its absolute path.
- Its `TMPDIR` differs from a launcher's on macOS. On Linux it is `/tmp`, as
  for a launcher. On macOS it is the account's own temporary directory as the
  system reports it (the one under `/var/folders` that
  `getconf DARWIN_USER_TEMP_DIR` prints, the same as in the operator's shell),
  or `/tmp` if the system reports none. macOS has no runtime directory, so rbw
  keeps its agent socket at `$TMPDIR/rbw-<uid>/socket`; under `/tmp` it would
  miss the operator's unlocked agent, start a locked one and fail asking for
  the master password, giving `command-failed`. The rbw example above therefore
  works on macOS as written, with no `TMPDIR` set on the line. Launchers keep
  `/tmp` on both systems because the per-user directory is too long for
  spindrift's socket names. `TMPDIR` stays a name the launcher reserves for
  itself on both systems, so neither a Secrets file nor `extraVars` can supply
  it.
- The limit is fixed at 10 seconds and covers both the command's exit and its
  standard output closing.
- The value is its standard output with trailing `\r` and `\n` trimmed, as
  spindrift trims it, so existing commands carry over.
- A command that exits non-zero, cannot start or prints bytes that are not
  valid UTF-8 gives `command-failed`, one that prints nothing `command-empty`
  and one out of time `command-timed-out`.
  Each Holds the Project for that start (see [The Hold](#the-hold)), naming the
  file and the line, never the output or the value. A name whose command failed
  is not also reported missing. For an optional name none of these Holds: the
  launcher is simply not given the name.

`SECRET_CMD` templates and the Connector row `_CMD` forms are not supported.

#### The Hold

After validation, every start but a Box build's checks its credentials. If a configured file
is absent, unreadable, readable by other or malformed, a secret command in it
failed, printed nothing or ran out of time, or a rule has no alternative
supplied by a usable file, the Project is Held for that start. An optional
name never Holds it: one no file supplies is left out, and so is one whose
command failed, printed nothing or ran out of time. A malformed file still
Holds the Project, and no command in it runs, optional ones included.
Katabatic sends `Report::Held { project, missing, files }` on the reports
channel, where `missing` is each unmet rule, as its alternatives together,
and `files` is each unusable file's path with its problem, and its line for a
malformed file or a failed command. Nothing is
started and no state directory is created, and `start` returns `Ok`.

Every configured file is checked even when the Project declares no names, so
a bad file Holds the Project before it needs anything from it. The Hold ends
at the next start once the cause is fixed, with no other step. It affects only
that start: other Projects and already running launchers are untouched. A
report or error carries names, paths and line numbers, never a value.

### Ending a run

A launcher runs in its own process group with no standard input. Its output is
discarded unless the Run names a `katabatic-` file (`Run.output`), which then
receives its stdout and stderr. When it exits, the module reports `Exited`
with its exit code or signal. A run still going at its time limit has its
whole process group killed and is reported as `TimedOut` instead. A time limit
too large to represent (such as `Duration::MAX`) never times out.

The launcher is this process's child, and its waiter reaps it by pid with
`waitpid`, holding no handle to it. `Signaller::release` makes the waiter stand
down without reaping and without a report, so another supervisor can wait for
the same pid with `launch::resume`, which reports as `start` does. `release`
returns `false` when the launcher was already reaped or the time limit already
took it, and then the report is sent. `resume` counts the time limit from the
instant the launcher began, not from the call; a `TimedOut` report still
carries the whole limit.

## Errands

`src/errand.rs` runs a Project's Errands: short launcher invocations that
fill no Slot. An Errand implements `Errand`: its `args`, its `LOG` name, how
a replacement treats it (`REPLACEMENT`: `EndsEarly` or `WaitsFor`), and
`read`, which turns each launcher report into `Read::Answer` (the result,
which ends it), `Read::Before` (sent while it still runs) or `Read::Nothing`.
Asking for Demand (`demand::AskForDemand`) and the late-merge sweep
(`sweep::LateMergeSweep`) are Errands that declare `EndsEarly`; the Box build
(`box_build::BuildBox`) and the Runtime check (`runtime_check::CheckRuntime`)
are Errands that declare `WaitsFor`.

`Errands::start` takes the Errand, the Host, the Project, a time limit, the
Project's credentials and a `Sender` for its messages. It runs the launcher
through the launch module in the Project's state directory, with the
launcher environment (see [The environment](#the-environment)) and no per-run
variables, under that time limit, and keeps its stdout and
stderr in `katabatic-<LOG>-<nanos>-<seq>.log` there (the name
`state_root::log_name` gives every kept log, a Child's too).
It returns once the launcher has started (`Started::Started`).
`Errands::start_uncredentialed` is the same with no credentials: no Secrets
file is read and none is sent, so a missing one never Holds the Errand; the
Box build and the Runtime check start this way. At most one Errand of each kind
runs per Project: while one runs, `start` returns `Started::AlreadyOut`,
starts no launcher and sends nothing, and an Errand of another kind for the
same Project still runs beside it. The Project is free again before the
Answer is sent, so a caller that starts again on receiving it is never
refused. A start refused with an error frees it too, and still sends each
`Read::Before` the launch module had already reported.

An Errand is out from `Started::Started` until its caller says it has heard
the Answer (`Errands::heard`); `Errands::out` counts them. The program does
not replace itself, resume or exit while any Errand is out, so no launcher
outlives the program that started it; it asks only that count, not one per
kind. A replacement waits for the `WaitsFor` Errands. `Errands::end_early`
ends every running Errand that declares `EndsEarly`, launcher and process
group, as its time limit would; each is still reaped and still answers.

## The Demand probe

`src/demand.rs` asks a Project's launcher for its Demand, as the Errand
`AskForDemand` (see Errands), with a `Sender<Reading>`. It runs
the Project's launcher as `demand --include-stranded --answer-cache` through
the launch module: in the Project's state directory, with the environment
every credentialed Errand gets. `--answer-cache` keeps spindrift's conditional-request cache at
`.spindrift/demand-answer-cache.json` in the state directory, shared by every
probe of the Project. A lost or damaged cache costs one full read, never a
failed probe. A Child is never given the flag: it reads fresh before it claims.
The time limit is passed as a value; `DEFAULT_TIME_LIMIT` is 2 minutes.
Once the launcher has started (`Started::Started`), the
answer arrives later as one `Reading` per probe on the readings channel:

- `Counts { work, research, recover, in_progress, held, held_on_route, security }`
  carries each kind's `ready` count and the lists beside it, unchanged in
  meaning from spindrift's record:
  - `in_progress` has one `schedule::InProgress` for research and one for
    work, each a list of issue ids: `untraced` (spindrift's `unmarked`, no
    Local trace), `live` (`marked_locked`, a Local trace and a live
    launcher) and `stranded` (`marked_free`, a Local trace and no launcher:
    the Stranded claims).
  - `held` lists the work issues waiting on an External blocker, each a
    `Held { issue, blocker, state, error }`: the blocker's reference,
    `BlockerState::Open` or `BlockerState::Unreadable`, and `error`, the lookup
    error spindrift reported, sent only for an unreadable blocker.
  - `held_on_route` counts the work issues waiting on a blocker on the
    Project's own route.
  - `security` has one entry per enabled Security source: due, not due, or
    unreadable. Security Demand is the number due. An unreadable source is not
    Demand and does not fail the probe, and an answer with no security
    section (an older spindrift) means none, as does a null one. An entry
    that cannot be read is skipped, so one bad source never loses the Demand
    of the other sources or kinds. No timer is set from a not-due instant.

  An issue waiting on a blocker is not counted in `ready`: spindrift leaves
  it out and the reader adds nothing back. A count of zero is an answer. A
  record without the lists decodes with them empty and the count zero; a
  `state` other than `open` or `unreadable` makes it `Undecodable`. The
  reading carries no mark for a starting turn: the probe sees neither a
  sibling's Child nor one whose starting turn expired.
- `RateLimited { reset, output }` is a launcher that exited 4 with a record
  whose error class is `rate_limited`. `reset` is read from spindrift's
  `YYYY-MM-DDTHH:MM:SSZ` and is `None` when absent or unreadable. The class
  without exit 4 is an ordinary failed ask. The program treats it as a failed
  probe whose next probe waits for `reset` (see A failing probe, under
  Probing in the scheduling core).
- `CouldNotAsk { cause, output }` is a probe that got no answer, never an
  empty count. The cause is `Exited` (a non-zero exit, or a signal, with the
  class and message of the error in the launcher's last version 1 record when
  it left one),
  `TimedOut` (the time limit passed and the process group was killed),
  `Held` (the Project is Held, so nothing started) or `Undecodable` (exit 0
  but no version 1 record with counts). The program treats every cause but
  `Held` as a failed probe, which the core retries more slowly each time. A
  Held Project is asked again after one base interval, with no backoff.

The launcher's stdout and stderr go to one file in the state directory,
`katabatic-demand-<nanos>-<seq>.log`, readable by its owner only. The answer
is decoded from the last line of it that parses as a record, so noise beside
the record is harmless. Only
record version 1 is read, as pinned against spindrift `0702e73d5`. The file is
removed after a `Counts` reading. Every other reading with a file names it in
`output` and leaves it in place; a repeated failure or refusal writes no event,
so its file is named by none. `Held` has no file because nothing started.

A probe is single-flight per Project, as every Errand is (see
[Errands](#errands)): a request refused for a running probe is answered by
that probe's one reading.

A probe fills no Slot and takes no starting turn. While its credentials are
still being read, a second `Probe` for the Project is dropped, as it is while
one runs, and makes no second read.

### Rate-limit refusals by Issue Tracker

Read from spindrift's code at rev `dda6afe9`, not run. Paths are
relative to the spindrift repo. The Demand verb exits 4 with error class
`rate_limited` when the error its reads return matches `forge.ErrRateLimit`
under `errors.Is`, and puts the reset in the record's `error.reset` when the
error is a `*forge.RateLimitError` with a non-zero `Reset`
(`cmd/launcher/demand.go:114-129`, `classifyDemand`). Any other read failure,
authentication included, exits with the tracker class and no reset.

- The three remote Issue Trackers (`github`, `forgejo`, `jira`) all read
  through a Connector that `connectorcall.Classify` wraps
  (`cmd/launcher/internal/connectortracker/connectortracker.go:869`). A call
  classed `RateLimited` becomes a `*forge.RateLimitError` that carries the
  call's `Reset` (`cmd/launcher/internal/connectorcall/connectorcall.go:65-70`).
  The wrapping survives the Demand verb's reads: the paths traced use `%w`,
  and `noteRouted` returns its error unchanged
  (`cmd/launcher/internal/connectorrecord/connectorrecord.go:96-113`).
- The host, not the Connector, decides what is a rate limit. On a 403 or 429,
  `X-RateLimit-Remaining: 0`, a `Retry-After` header or a "secondary rate
  limit" body is one, and a bare 429 is one. The host overrides the guest's
  class and sets the `Reset` from `Retry-After` (seconds or an HTTP date),
  else from `X-RateLimit-Reset` once `X-RateLimit-Remaining` is 0, capped at
  one hour from now (`cmd/launcher/internal/connectorhost/network.go:389-453`,
  `cmd/launcher/internal/connectorhost/connectorhost.go:412-417`). This is the
  same for every Connector, so the three share it. A response naming no reset
  gives none; a reset already past is passed on as read.
- `github`: the Connector also reclasses a 403 with those signals itself
  (`connectors/github/reads.go:49-54`), and a 429 maps to `RateLimited`
  (`sdk/connector/errors.go:27-28`). Result: exit 4, with a reset when a
  header gives one.
- `forgejo`: no rate-limit code of its own; it reads through the SDK's
  `SendJSON`, which maps a 429 to `RateLimited` (`sdk/connector/json.go:57`,
  `sdk/connector/errors.go:27-28`), and the host reads the headers as above.
  Result: exit 4, with a reset when a header gives one.
- `jira`: the same as `forgejo`, through `SendJSON`
  (`connectors/jira/reads.go:62`). Result: exit 4, with a reset when a header
  gives one.
- `local`: reads a directory in the process, so it has no remote limit and
  never refuses.

Two gaps. Neither costs safety, since any failure is a failed probe that
starts nothing, but each loses the refusal or its reset:

- A listing read once per label keeps the other labels' results when some
  labels fail, and returns an error only when all fail, and then only the last
  one (`cmd/launcher/internal/forge/issuetracker.go:196-218`). A rate limit
  that hits some labels but not all is logged to stderr and gives a smaller
  count, not a refusal. One that hits every label is a refusal only if the
  last label's failure was the limit.
- A 403 with none of the signals above is not read as a rate limit: a plain
  failure with the tracker class, an exit other than 4 and no reset.

## The late-merge sweep

`src/sweep.rs` asks a Project's launcher to record the pull requests that
merged after their Child exited, as the Errand `LateMergeSweep` (see
Errands), with a `Sender<Swept>`. It runs the Project's launcher
as `late-merges` through the launch module: in the Project's state directory,
with the environment a probe gets (a Child also gets
`SPINDRIFT_SKIP_LATE_MERGE_SWEEP=1`, which the verb never reads). The time
limit is passed as a value; `DEFAULT_TIME_LIMIT` is 5 minutes. When to sweep
is the scheduling core's decision (see Sweeping under The scheduling core); the
module runs one sweep when asked. How far back the sweep
looks is spindrift's: the module sets no bound.

Once the launcher has started (`Started::Started`), one
`Swept` per sweep arrives later on the channel:

- `Swept { project, skipped_logs, late_merges }` is a launcher that exited 0. spindrift
  throttles the sweep to one per 15 minutes across processes sharing the
  directory, and a throttled run also exits 0 having done nothing, so this
  means the verb succeeded, not that it swept.
- `Failed { project, cause, output, skipped_logs, late_merges }` is a failed sweep. The
  cause is `Exited` (a non-zero exit, or a signal), `TimedOut` (the time limit
  passed and the process group was killed) or `MissingCredentials` (the
  Project's credentials could not be read, so nothing started). A failed
  sweep is never a Hold: the Project is reported as failing to sweep, and its
  Children and probes are unaffected.

`skipped_logs` carries, in order, the message of each
`    ?? skipping unreadable log: <message>` line the verb wrote, as read
at spindrift `dda6afe9`. The message names the Pass log spindrift could
not read, so the operator knows which record was left behind. It is carried
on a success and on a failure alike. Control characters in a message are
replaced with U+FFFD.

`late_merges` carries the issue of each entry of the
`reconcile: recorded N late merge(s): kind:issue@time, ...` line the verb
wrote, in order, on a success and on a failure alike. The issue is the text
between the entry's first `:` and its last `@`, with control characters
replaced by U+FFFD; an entry of any other shape is left out.

The launcher's stdout and stderr go to one file in the state directory,
`katabatic-late-merge-sweep-<nanos>-<seq>.log`, readable by its owner only.
The file is removed after a `Swept`. A `Failed` with a file names it in
`output` and leaves it in place, so every failed sweep's file is kept;
`MissingCredentials` has no file. Only the first failed sweep of a failing run
is named by an event (`sweep-failed`).

A sweep fills no Slot and takes no starting turn. It is single-flight per
Project, as every Errand is (see [Errands](#errands)).

A Child does not run spindrift's end-of-run sweep. Its launcher is started
with `SPINDRIFT_SKIP_LATE_MERGE_SWEEP=1`, which spindrift honours from
v0.40.0, the release that also added `late-merges`. A launcher older than
that ignores the variable, so its Child runs the end-of-run sweep. That sweep
only warns when it fails, but it takes the 15-minute throttle, so a sweep
Katabatic asks for within that window does nothing. Such a launcher also has
no `late-merges` verb, so its sweeps are reported as failed.

The program asks for a sweep when the scheduling core does and turns each result
the module sends into the core's `Swept` (a success) or `SweepFailed` event; a start that returns an error
is a failed sweep at once, and `Started::AlreadyOut` asks nothing more. The
program does not exit while a sweep it started still runs (at most the sweep time
limit), so the launcher is never left behind. It writes the sweep events and the
status's `lastSweep` from each result (see the Events database and The status
file). A failed sweep's cause is not reported.

## A Child

`src/child.rs` runs one Child: one launcher run for one Project and one kind,
research, work, recover or security. `child::start` is given the Host,
the Project, a Slot, the kind, a time limit, an abort wait and the Project's
credentials, and reports by sending
`Message`s, never by returning the outcome. It returns a `Stop` handle, inert
when nothing was started (the Project is Held).

- The launcher is run, through the launch module, as
  `<verb> --max-jobs 1 --max-parallel 1 --continuous-dispatch=0 --no-build`,
  where the verb is `research` for research, `dispatch` for work, `recover`
  for recover and `security` for security, with `SPINDRIFT_SKIP_LATE_MERGE_SWEEP=1`, and with a report pipe
  on descriptor 3 named in `SPINDRIFT_REPORT_FD`. A recover Child also gets
  `--include-stranded` after those flags, because the Demand probe counts
  Stranded claims in its recover count and the Child must take what the probe
  counted.
- Its stdout and stderr go to the Child log, `katabatic-child-<nanos>-<seq>.log`
  in the state directory. `Started` carries its absolute path. The output is
  not copied or teed anywhere.
- `Started` is sent once the launcher is running. `Held` is sent instead when
  the Project is Held, and then nothing runs.
- `Claimed` is sent when the first Box record is read: the kind, the subject
  (an issue or a Security source), the phase, the claim time, the record id
  and the Pass log. Later Boxes of the claimed subject, and records that
  decide nothing (model, CI wait, image build), arrive as `Event`. A recover
  Child is claimed instead at its `recover`-phase record, which names no record
  id or Pass log; a Box of another phase before it is no claim, so a recover
  Child that exits before that record is an exit without a claim.
- `Ended` is sent once the launcher has exited or timed out and the pipe has
  closed, so a descendant that left the launcher's process group and still
  holds descriptor 3 delays it until it closes the descriptor. It carries the
  issue or the Security source (if claimed), the start and claim times, the exit, the record id, the
  pull request URL, the Child log, every Pass log, the reason (below) and the
  settle. A Child that exits without a claim ends with `Ended` carrying no
  issue, claim or settle.
- The reason is why a Child that exited with a code and made no claim ended:
  nothing claimed (exit 0), nothing to do (2), none dispatchable (3),
  configuration invalid (6), stopped on request (7), Box absent (8). Every
  other code, unknown ones included, reads as failed, so 4 and 5 read as
  failed too. A Child killed by a signal is reported as a signal, never as a
  code, and a timed-out Child as timed out; neither has a reason.
- The settle is present only when a settled record for the claimed issue
  arrived. A claimed Child that exited, or was killed, without one is reported
  as claimed with no settle. The settle carries the outcome (complete, failed,
  ambiguous or recoverable), which comes only from that record, never from the
  exit code, and is empty for a state the reader does not know. A released
  issue's state is `dispatchable`, so its state outcome is empty. It also
  carries the recover outcome (landed, released or parked), read from the
  settled record's `outcome` field (the pinned spindrift writes it only for a
  recover settle); it is empty for a value the reader does not
  know or when the field is absent. It carries the note class: budget
  exhausted (the note starts `budget-exhausted:`), gave up on a model limit
  (`limit-exhausted:`), or none. Last, it carries the note's text (`why`,
  absent when empty) and the record's `reason` as the launcher wrote it
  (`settle_reason`). When several settled records arrive, the last one's
  fields are kept, with the first one's `reason`.
- `Merged` is sent, ahead of `Ended`, when the first settled record for a
  claimed issue gives the reason `merged`. It carries the issue and the pull
  request URL. A later settled record sends no second one.
- A `limit_wait` record (spindrift's report of a Child about to sleep out a
  limit, with `reset_at` omitted for a transient backoff) is decoded by
  `src/report.rs` into `Record::LimitWait { reset_at }`. The Child sends
  `WaitBegan { project, slot, reset_at }` when it reads one, claimed or not,
  unless a wait is already open: a second `limit_wait` begins no second wait.
  `reset_at` is the RFC 3339 string as reported, `None` when omitted; it is
  for display, and nothing acts on it.
- `WaitEnded { project, slot }` is sent when a wait is open and the Child reads
  any Box-started record, before whatever that record itself sends (`Claimed`,
  the later-Box `Event`, or nothing for a Box of another issue), or at the
  Child's exit, just before `Ended`. For a claimed issue that record is the
  later-Box `Event`, never a second claim. Both messages are sent as the record
  is read. A Child that waits twice sends two pairs.
- Every Driver sends that Box-started (`box`) record each time the Child runs
  its Box again after a wait: `announce` is the first call in the retry
  closure that both `Dispatch.Run` and `Dispatch.Fix` pass to the
  `dispatchWithRetry` loop all Drivers share
  (`cmd/launcher/internal/dispatch/box.go:243-244` and `274-275`), and
  `report.LimitWait` is called only in `dispatch/retry.go`, just before the
  sleep. Spindrift's own reference says a run killed mid-wait sends that `box`
  before it stops. Confirmed by reading the pinned spindrift source, not by
  running a launcher.
- The edge passes `WaitBegan` and `WaitEnded` to the scheduling core whether or
  not the Child has claimed, so a wait before the claim still limits its Model
  account; only a claimed Child's wait is written as an event.
- A Pass log the launcher reports relative to the state directory, its working
  directory, is joined to the state directory and republished; an absolute path
  is kept as it is, and `..` is not confined.
- `src/report.rs` reads the pipe. It accepts every version marker of the
  pinned spindrift's breaking series, which today is only `v=1`; a
  bump is a minor release before 1.0, so a new series means a new pin. A line
  it cannot decode is sent as an `Undecodable` event carrying the line (lossy
  UTF-8 with control characters escaped, newline dropped, clipped to 4096
  bytes) and skipped, and reading goes
  on. Undecodable is: not UTF-8, not JSON, a marker or event name missing, a
  marker outside the series, a known record missing a field the reader needs,
  a blank line, or a line over 4096 bytes, newline included (spindrift's
  `report.MaxLine`), which is never held whole. Unknown record types and
  unknown fields are ignored without a note, as are records for other subjects
  than the claimed one and for chores that are not a Security source (a chore
  whose `key_kind` is not `security`).
- When the reader of the report pipe is gone, a launcher does not stop.
  Spindrift's reporter swallows write failures so that a broken pipe never
  fails a dispatch (`cmd/launcher/internal/report/report.go`, `emit`), and it
  writes its report descriptor with a raw `syscall.Write`, so Go's
  SIGPIPE-on-EPIPE rule, which covers only descriptors 1 and 2 (`os/file_unix.go`,
  `epipecheck`; `os/signal/doc.go`, "SIGPIPE"), never fires. Spindrift does
  not call `signal.Notify` or `signal.Ignore` for SIGPIPE outside tests. The
  launcher keeps running its dispatch; its writes fail with EPIPE and are
  dropped, and records written after the loss are never resent. Its exit code
  still arrives, since Katabatic waits on the process, not the pipe. This was
  confirmed by reading the pinned spindrift source and the Go runtime source,
  not by running a real launcher.

- `Stop::request` asks the Child to stop, by signalling the launcher. The
  first request sends SIGTERM, a drain: the Child finishes its issue. The
  second sends SIGINT, an abort: the Child reaps its Boxes and releases its
  issue itself. Later requests do nothing, since the pinned spindrift launcher
  counts SIGTERM and SIGINT together and reads no third. The two signals
  differ because deliveries of one signal can coalesce. Only the launcher's
  pid is signalled, never its process group, and only while it is unreaped.
  `Stop::abort` sends whichever of the two the Child has not yet had, so a
  Child already draining gets only the abort.
- `Ended` carries `stopped_on_request`: true when the launcher ended, by exit
  or by a signal, after the abort request reached it still running. A request
  that finds the launcher already exited or reaped still advances `requests`,
  so a later one sends nothing; it only does not count toward
  `stopped_on_request`. A drain alone ends normally. It is not read from exit code 7, which a
  drained launcher shares.
- If the launcher is still running `abort_wait` after the abort request
  (`Child.abort_wait`, default `ABORT_WAIT`, 2 minutes), `DidNotStop` is sent
  with the Project, the Slot and the wait. Nothing is killed. `Ended` still
  follows when the launcher exits or reaches its time limit, never before
  `DidNotStop`.

### Releasing a Child and taking it up

`Stop::release` takes a running Child away from its supervisor, and
`child::take_up` supervises it from what that gave back. Nothing is detached
and nothing is written to disk: the launcher stays this process's child
throughout, and what crosses a Handoff is outside this module.

- `release` returns `Option<Released>`, and blocks while the supervisor
  finishes the record it is handling. It returns `None` for a Stop that holds
  no launcher (a Held Child), for a Child that has ended, and for one already
  released, by this Stop or a clone of it.
- `Released` carries the launcher's pid; the read end of the report pipe, left
  open (`report_pipe`); the bytes read from it and not yet handled as a record
  (`unread`), with `skipping` set when they begin inside a line over
  `report::MAX_LINE` whose rest is being dropped; the start time; the claim, if
  any; the settled record, if one was read; the Child log; the Pass logs so
  far; the count of stop requests; when the abort reached the launcher, if it
  did (`aborted`); and the exit (`exit`), set only when the launcher was reaped
  before the release.
- After a release the old Stop is inert and its supervisor sends nothing more:
  no `Ended`, no `DidNotStop`. The launcher is left unreaped unless `exit` is
  set; a `Released` dropped without being taken up leaves it a zombie.
- `take_up` refuses a pid outside `1..=i32::MAX` with an `InvalidInput` error,
  since such a pid would make `waitpid` and `kill` address a process group.
- `take_up(project, child, released, messages)` returns a new `Stop`. It sends
  no `Started`, since the first supervisor's recipient has heard it. Later
  records arrive as the same messages, and nothing is read twice or lost.
- Stop requests count on from `requests`: a drain before the release is
  followed by an abort, and a Child already aborted signals nothing for a later
  request. For an abort that came before the release, the taken-up Child sends
  `DidNotStop` on the new channel if the launcher is still unreaped once
  `abort_wait` has passed since the abort was sent: the bound counts on from
  then, not from the take-up. When the old supervisor had already sent
  `DidNotStop`, the new channel gets one too, at once. The bound is counted on
  the wall clock, so a clock step across the release moves it.
- The exit is collected by pid, or taken from `exit` when the launcher was
  already reaped. `Ended` is sent once, after the pipe has closed. The time
  limit counts from the original `start`.

An open wait is carried across a release: `Released` and the Child record that
crosses a Handoff (`Crossing.waiting`, read as false when absent) carry it, so
a taken-up Child still sends `WaitEnded`, and a handed Child's
`Handed.waiting` is passed from it.

## A Box build

`src/box_build.rs` makes a Project's Box ready by running its launcher's
`build` verb, outside any Slot, as the Errand `BuildBox` (see
[Errands](#errands)). `BuildBox::new` takes the directory of the Nix program.
The program starts it with a time limit and a `Sender<Building>`, which
carries what the launch found or made of the state directory (the build may be
the start that creates it) and then the `BoxBuilt`. When to build is the scheduling core's decision (see
The Box Hold); the module builds once when asked. `DEFAULT_TIME_LIMIT` is 2
hours, passed in as a value.

The program carries out the core's `BuildBox` actions with it. The Nix
program's directory is that of the description's `nixProgram`, the time limit
is `boxBuild.timeLimit`, and the core is given `boxBuild.concurrency` and the
check interval from the description. Each build's end is fed back to the core
as `BoxBuilt`. The core writes a `box-built` record only when the build is
news (see The Box Hold), and the program writes it as one `box-built` line,
with the Project, the `result` (`passed`, `failed` or `timed-out`), the
`output` file and the whole `seconds` the build ran. A build that cannot be
started is reported on stderr and counts as failed: it is fed back and
written the same way, with an empty `output` and `seconds` 0. The
state directory report of the launch is forwarded to the core as a probe's is,
so a build that creates the directory tells the core it is fresh. The program
does not leave while a build runs.

- The launcher is run, through the launch module, as `build` alone, in the
  Project's state directory. No image attribute name and no freshness check
  are passed, so spindrift's defaults apply.
- The start is uncredentialed (`Errands::start_uncredentialed`): no Secrets
  file is read, host-wide or the Project's own, and no credential is sent, so
  a missing or unusable Secrets file never Holds a Box build. Validation and
  the base environment are those of any start.
- The Nix program's directory is appended to `PATH` after the Runtime
  program's, the helper programs' and Katabatic's own directories. No other
  launcher run gets it.
- The launcher's stdout and stderr go to
  `katabatic-box-build-<nanos>-<seq>.log` in the state directory, kept on every
  result, a pass included. Old ones are removed only when `logRemoval` is
  enabled (see [Removing old files](#removing-old-files)).
- One `BoxBuilt { project, output, result, elapsed }` arrives later on the
  channel, with `result` `Passed` (exit 0), `Failed { code, signal }` (any
  other end) or `TimedOut { time_limit }`. At the time limit the whole process
  group is killed. A caller treats a timed-out build as failed.

Answers read from spindrift's code at rev `dda6afe9`, not run.
Paths are under `cmd/launcher/`; `bwrap.go` and `generation.go` are under
`internal/runner/bwrap/`.

- **Programs run by name.** With the host pre-build skipped (below), the verb
  runs `nix` alone (`nix build <drv>^* --no-link`, `bwrap.go:2184`). It also
  runs `sqlite3` for the store database snapshot, only with nix-in-box on
  (`generation.go:399`, past the gate at `bwrap.go:1912`), and the host
  pre-build's `git`, `nix` and `nix-store` (`bwrap.go:1737,1813,1817`), off
  unless the Consumer sets it. spindrift's wrapper puts `git`, coreutils and
  `sqlite3` on its own `PATH` (`lib/mkHarness.nix:1767-1774`), so the Nix
  program's directory is all a launcher's search path lacks.
- **No credential to read the configuration.** Knob loading has no error
  path, and a Secret comes from the environment and may be empty
  (`internal/inputdoc/loadknobs_gen.go:13`, `resolve.go:278`), so the verb
  starts without any.
- **No Katabatic GC root.** spindrift roots the store paths a Box of a bwrap
  generation needs with out-links under
  `<state dir>/.spindrift/nix-gcroots/<generation>/` (`generation.go:62,185`,
  registered at `bwrap.go:1909`), so Katabatic keeps no root of its own on a
  Box. A root is registered only for a non-empty generation label. The label
  comes from the image tag (`ClosureGeneration`, `generation.go:246`) and is
  empty only for a tag that is not a usable path component; spindrift then
  warns and falls back to the flat path, which has no roots. Registration is
  best-effort: when the out-link `nix build` fails, spindrift only warns
  (`generation.go:222`), so such a Box stays unrooted until a later build
  re-roots it.
- **The host pre-build never runs.** spindrift's bwrap build skips it with a
  warning when its working directory is not a checkout (`bwrap.go:1737-1745`),
  and a state directory is not one. Nothing is done about it beyond recording
  that.

## A Runtime check

`src/runtime_check.rs` asks a Project's launcher whether the host can run its
Boxes, by running `doctor --runtime-only`, outside any Slot, as
the Errand `CheckRuntime` (see [Errands](#errands)). `CheckRuntime` takes
whether the Project requires cgroup v2 delegation. The program starts it with a time limit and a
`Sender<Checking>`, which carries what the launch found or made of the state
directory and then the `RuntimeChecked`.
`DEFAULT_TIME_LIMIT` is 2 minutes, passed in as a value; the program passes
`runtimeCheck.timeLimit`. When to ask is the scheduling core's decision (see
The Runtime Hold); the module checks once when asked.

- The launcher is run, through the launch module, as `doctor --runtime-only`,
  with `--require-cgroup-delegation` added only when the Project requires
  cgroup v2 delegation, in the Project's state directory.
- The start is uncredentialed (`Errands::start_uncredentialed`), as a Box
  build's is: the base environment, no credential, no Secrets file read, so a
  missing or unusable Secrets file never Holds a check. Unlike a Box build,
  no Nix program's directory is added to `PATH`.
- The launcher's stdout and stderr go to
  `katabatic-runtime-check-<nanos>-<seq>.log` in the state directory, kept on
  every result, a pass included. `logRemoval` removes it when old, as it does
  a Box build's log.
- The state directory report of the launch is sent on the same channel as
  `Checking::StateDirectory`, before the answer, as a Box build's
  `Building::StateDirectory` is.
- One `RuntimeChecked { project, output, result }` arrives later on the
  channel, with `result`:
  - `Passed`: the launcher's `v: 1` document says `pass` and it exited 0.
  - `Failed { rows }`: the document says it did not pass. `rows` has each
    row whose outcome is `fail`, with its `name`, `output` and `remedy`
    unchanged from the launcher's.
  - `TimedOut { time_limit }`: it ended at the limit and the whole process
    group was killed.
  - `NoResult`: the launcher ended without a readable `v: 1` document, or
    with a pass document but a nonzero exit. The document is the last line of
    the output file that is one, since stdout and stderr share the file.
  - In `TimedOut` and `NoResult` the output file is the only reason.

Katabatic reads no distribution setting and never ships, prints or installs a
security profile. What each row proves is spindrift's, and Katabatic passes on
the rows that failed.

**No credential to read the configuration.** Confirmed from spindrift's
reference and source at rev `a1ac341`, not from Katabatic's tests,
which run the stand-in. In `cmd/launcher/main.go`, once the launcher's input
document is resolved, the `--runtime-only` branch returns
`doctorRuntimeOnlyReport(...)` ahead of the secret fallback and the Connector
runtime, both of which resolve credentials, which this form must not.
spindrift's reference says the form builds no Issue Tracker or Code Forge
client and no Connector runtime, runs no tracker, forge, label, route, git
identity, credential or Secret row, and resolves no credential, so it never runs
`SECRET_CMD`, a `<KNOB>_CMD` or a `--*-cmd` flag, and an `--input` document
with no credential is enough. So the check starts without any credential.

## The stand-in launcher

`examples/stand_in.rs` is a test fixture, never part of a build an operator
Applies. It writes a JSON record of its working directory, arguments,
environment, open descriptors and process id to the file named by
`STAND_IN_RECORD`, and, when `STAND_IN_TREE` names a directory, every file
and directory under it. `STAND_IN_EXIT` sets its exit code, and
`STAND_IN_HANG=1` makes it hang after writing the record. `STAND_IN_KILL`,
a signal number, makes it send that signal to itself instead of exiting,
after any report lines are written. `STAND_IN_STDOUT`
is printed to its stdout and `STAND_IN_STDERR` to its stderr, after the
record. `STAND_IN_STARTS` names a file it appends its process id to, one line
per start, and `STAND_IN_WAIT_FOR` a path it waits to exist before exiting.
`STAND_IN_DESCENDANT` names a file; the stand-in starts a sleeping copy of
itself right after the record is written and writes that copy's process id to
the file. `STAND_IN_STDOUT_WAIT_FOR` names a path it waits to exist before
printing `STAND_IN_STDOUT`; after 60 seconds it gives up and exits 1.
`STAND_IN_STDOUT_THEN` is printed in place of `STAND_IN_STDOUT` when the file
named by `STAND_IN_STDOUT_SWITCH` exists once any `STAND_IN_STDOUT_WAIT_FOR`
wait is over; a switched run with no `STAND_IN_STDOUT_THEN` prints nothing.
`STAND_IN_REPORT_FILE` names a file whose bytes it writes verbatim to the
report descriptor, and `STAND_IN_REPORT` is text written the same way; both
come after the output and before the wait. `STAND_IN_AT_GATE` names a file it
creates once the report is written, just before the `STAND_IN_WAIT_FOR` gate,
so a test knows how far it has got. `STAND_IN_STDOUT_AFTER` is printed once
that gate opens, and `STAND_IN_REPORT_AFTER` is written after it.
`STAND_IN_HOLD_MS=<milliseconds>` sleeps that long once the gate has opened,
before those two, so a launcher keeps holding its Slot while the program acts
on the others.
`STAND_IN_SIGNALS` names a file it creates at once; it blocks SIGTERM and
SIGINT and appends a `TERM` or `INT` line for each one received, and alone it
ignores both and keeps running.
`STAND_IN_EXIT_ON_SIGNAL`, a count `n`, makes the nth signal write
`STAND_IN_REPORT_ON_STOP` to the report descriptor and exit with
`STAND_IN_EXIT`. `STAND_IN_LINGER=<seconds>` makes that exit leave a copy of
itself asleep that long, holding the report pipe open after the launcher is
gone. The stand-in starts that copy, and the `STAND_IN_DESCENDANT` one (for 60
seconds), with `STAND_IN_LINGER_ONLY=<seconds>`, which makes a stand-in sleep
that long and do nothing else; tests never set it. Its record has `report_fd_is_pipe`, whether the descriptor
`SPINDRIFT_REPORT_FD` names is a pipe.
Tests hand it these variables as host-wide extra variables.

A launcher Katabatic starts inherits none of them, so the stand-in can also
read a script, `<argv[0]>.script.json`, taking argv[0] as given so each symlink
to the stand-in has its own. `env` is applied to every run, and `runs.<verb>`,
keyed by the first argument, is a list of variable sets: the nth start of that
verb across processes takes the nth, and the last once past the end. `log`
names a file that gets one line per event, in order across processes:
`start <verb> <pid>` after the record is written, `report <pid>` just before
each report write, `signal <TERM|INT> <pid>` and `exit <pid>` just before it exits.

The Child tests decode spindrift's producer-written fixture
`dashboard/testdata/report-pipe/records.jsonl` from the pinned spindrift
source, found through `KATABATIC_SPINDRIFT_SRC`, which the `ci` and default
dev shells set. The Runtime check test likewise decodes
`contracts/doctor-runtime-only/records.jsonl`, and the whole-program test of a
start that follows a claim reads `cmd/launcher/internal/waves/engine.go` to
check that the pin passes over an issue a live run holds.

`cargo test` builds it. A narrower run needs it built first:
`cargo build --examples && cargo test --test launch` (or `--test demand`).

Building the program, by cargo or by Nix, compiles the Dashboard's app, so it
needs `tsc`, `esbuild` and `gzip` on `PATH` and `KATABATIC_PREACT` naming the
unpacked Preact package. The flake's development shells and its package
provide them; elsewhere the build fails naming the missing tool or
`KATABATIC_PREACT`.

The unpacked Preact is defined in `nix/configuration/preact.nix`, where
upgrading is a version and a hash. The flake also offers it as its `preact`
package, whose `version` the Preact advisories workflow reads, and
`preact-version-is-what-builds` checks that this package is the Preact the
build uses.

Each Published surface has a directory of committed fixtures under
`tests/fixtures/`; `tests/fixtures/events-database/` holds `events_v1.txt`,
`children_v1.txt` and `children_v2.txt`, text dumps of what the Events
database's `events_v1`, `children_v1` and `children_v2` views return for a
history with one event of every shape, and
`tests/fixtures/status/` holds the status file, `status.json`, produced the
same way; `tests/fixtures/status-command/` holds the `status.json` that
`katabatic status --json` prints, produced by the real writer and the real
command, and `tests/fixtures/disk/` holds the `disk.json` that
`katabatic disk --json` prints, produced by the real command against a
State root built for the purpose, and `tests/fixtures/comparison/` holds the
`changed.json`, `identical.json`, `set-of-projects.json` and
`no-earlier-build.json` that `katabatic compare --json` prints over
the builder's descriptions in `tests/fixtures/comparison-builds/`, which the
`comparison-builds-in-step` flake check keeps in step with what the builder
writes. A test in `tests/surfaces.rs` drives the
real writer into a scratch directory and compares every file with the fixture
directory, both ways. A difference fails the test and prints the file to
replace the fixture with, or says to delete a fixture the writer no longer
produces. Katabatic's own version is masked as `VERSION` and each event's
`id` as `ID` before comparing. A later surface adds a fixture directory and
one such test.

The rest of `tests/fixtures/` is not a Published surface, and no surface test
compares output against it. `tests/fixtures/dashboard-api/` holds the
Dashboard API's answers, which the Dashboard's tests write and the app's
decoder tests read; `tests/fixtures/dashboard/` holds two `status.json` files,
one with an unknown field and one with an unknown marker.
`tests/fixtures/description.json` and
`tests/fixtures/description-locations.json` are build descriptions, kept in
step with the builder by a flake check, and `tests/fixtures/durations.json`
holds the compact durations the app's wording test expects.

## The scheduling core

`src/schedule.rs` decides when to probe a Project and when to start a Child.
It is a pure state machine: `Core::new(config, at, source, handed)` and
`Core::handle(event)` return a list of actions. It never waits, starts a
process, reads a clock or draws a random number (see Lengthened waits);
every event carries its own time, a `Duration` since an origin the edge
chooses. `Core::status(project)` reports a Project's running Children, the
causes it is Held for (`held`, sorted; empty when it is not Held), when its
next probe is due, the probe interval in force (`probe_interval`) and whether
its latest probe failed (`probe_failing`), whether its latest sweep failed
(`sweep_failing`), and how many found-nothing exits
came in a row with no claim by the Project's Children between
(`empty_exits`; recover and security Children are left out, as is a Child of a
kind this build does not know: their exits are not counted
and their claims do not reset it, and neither does a claim the core ignores as
stamped after its Child's end. A claim drops only the exits stamped at or
before it, and an exit stamped before a claim already seen is not counted).
It reports `last_box_build` and `next_box_build` (see The Box Hold), and
`last_runtime_check` (when the latest Runtime check ended, whatever its result;
`None` before one ends) and `runtime_hold` (the failing check's words while the
Project is Held for its Runtime; see The Runtime Hold).
It also reports `failures`, the Project's count of consecutive failed Children,
`backing_off` and `next_trial`, when the next Trial Child may start (empty
while one runs or when it is not Backing off; see Backing off).
`Core::starting_turn()` reports which Child, if
any, holds the starting turn.

### Events and actions

- Events in: `Configured`, `Reading` (a Project's Demand and, per kind, its
  in-progress issues), `ProbeFailed`, `ProbeAnswered`, `CredentialsMissing`,
  `StateDirectory`, `BoxBuilt`, `ChildStarted`, `ChildClaimed`,
  `ChildNotStarted`, `ChildFoundNothing`, `ChildBoxAbsent`,
  `ChildEndReported`, `ChildEnded`, `RecoverSettled`, `WaitingOutALimit`,
  `WaitingOutALimitEnded`, `TimerFired`, `Held`, `HoldEnded`, `Swept`,
  `SweepFailed`, `RuntimeChecked`, `Request`, `RequestUnreadable`,
  `PauseLooked`, `PauseRemoved`, `StopStarting` and `ResumeStarting` (see A
  Handoff).
- Actions out: `Probe`, `Sweep`, `BuildBox`, `CheckRuntime`, `SetTimer` (for a
  probe, a sweep, a turn, a Trial Child, the gap after a counted failure, a Box
  build, a Runtime check, a window change or a pause's end), `StartChild` (with
  its Slot), `AbortChild`, `RemovePause`, `PauseStuck`, `WriteEvent` and
  `Publish`.
- `WriteEvent` carries a `Record`, which the program finishes with facts the
  core does not hold: `ChildStarted`, emitted right after each `StartChild`,
  and `TurnExpired`. The third `Record`, `ClaimsMatched`, writes no event (see
  Foreign claims).
- `Publish` carries a whole event of the events library, which the program
  writes as it stands: `PoolResized`, when a new configuration changes the Pool
  size; `RecoverOutcome` (a recover Child's settle, answering `RecoverSettled`,
  which the edge sends just before `ChildEnded`, or on its own while the
  program is stopping; any other kind's settle writes nothing); `BackingOff`,
  `BackingOffEnded` and `TrialBroughtForward` (see Backing off); `Held`,
  `HoldEnded` and `ForeignClaimsChanged`, each `Held` and `HoldEnded` with
  its cause (see Held Projects); `ModelAccountLimited` and
  `ModelAccountReleased`; `ProjectAsleep` and `ProjectAwake` (see Asleep
  Projects); `Paused`, `Resumed` and `PauseExpired` (see Paused Projects);
  `BoxBuilt` (a Box build's end, only when it is news; see The Box Hold);
  `DemandChanged` and `ExternalBlockersChanged`, when a reading differs from
  the Project's last; `ProbeFailed`, `ProbeRateLimited` and `ProbeRecovered`;
  `SweepFailed` and `SweepRecovered`; and `RequestAccepted` and
  `RequestRefused`.
- The Pool size and the turn bound (`Config.turn_bound`) are required in the
  configuration; there is no default in the core.

### Starting Children

- A Child counts against the Pool from the moment the core emits its
  `StartChild` until it exits, not from when the edge reports it started. The
  edge reports a Child it could not start at all as `ChildNotStarted`: the
  core forgets that Child, frees its Slot, counts it against no Demand and
  ends its turn at once, so the next start follows at once. Until that report
  the Child holds its Slot. A launch failure counts as a failure, so that
  Project's own next start waits out the gap (see Backing off). A
  `ChildNotStarted` for a Child that already claimed or exited is ignored.
- Remaining Demand is kept per kind: recover, security, research and work. For each kind
  it is the latest reading's count of that kind less the Children of that kind
  the reading could not have seen: those that neither claimed nor ended at or
  before it. A Child that claimed after the reading still counts once it has
  ended, because the reading counted the issue it took. A Child of one kind
  never reduces another kind's remaining Demand.
- A reading older than the Project's latest one is ignored: it starts nothing
  and sets no timer.
- The Pool is filled only while remaining Demand exists and fewer Children are
  running, across the whole Pool, than its size. It is never filled for its own
  sake. It fills one Child at a time, as each starting turn ends (see below).
  A Child's exit frees its Slot and fills it the same way, and so does a
  claim. A Project may start a Child when it is enabled, awake (see Asleep
  Projects), not Paused (see Paused Projects), not Held, its latest probe gave
  a reading, it is under its Cap (see below), and Demand remains for a kind it
  may start now (see below). A free Slot, with the starting turn
  free, goes to the Project that may start a Child and has the lowest running
  Children divided by its Weight, not only to the Project of the Child that
  ended. A Project's Weight is `ProjectConfig.weight`, 1 unless given and 0 taken as
  1, so with all at 1 that is the fewest running Children.
  Ties go to the oldest last start, a Project never started being oldest of
  all, then to name order; a Project disabled and enabled again keeps its
  last start. Weight is a share, not a reservation: nothing is reserved for a
  Project that gains Demand and no running Child is stopped, so a heavier one
  catches up only as Slots come free. A Project with no Demand takes no share,
  so the others use the whole Pool. The
  choice ignores issue priority, kind and External blockers. Whole-program
  runs in `tests/program.rs` show two Projects with deep queues sharing a Pool
  of two with their starts alternating, and a second recover Child starting
  after the work Children while the first still runs.
- A Project's Cap is `ProjectConfig.cap`, none unless given. A Project with
  as many running Children as its Cap starts none, however free the Pool is. A
  Child counts against its Cap from the moment the core emits its `StartChild`
  until it exits, before its claim included. A Cap of 0 is taken literally and
  starts nothing. A new configuration (`Configured`) replaces the Cap in force;
  a lowered one stops no Child, and the Project starts none until its running
  Children are below it. A Project at its Cap takes no share, so the others
  use the Slots it leaves.
- In the Project being filled, the next Child is recover when recover Demand
  remains, the Project may recover and no recover Child of the Project is
  running, otherwise research when research Demand remains and no research
  Child of the Project is running, otherwise work when work Demand remains,
  otherwise research again when research Demand remains, otherwise recover
  again when recover Demand remains and the Project may recover, otherwise
  none. Security comes between recover and research: it is next when security
  Demand remains and no security Child of the Project is running, and there
  is no security again, so a Project has at most one security Child at a time
  (with a Cap of 1 it drains recover, security and research before any work).
  Recover, security and research keep their head start, so a long work
  queue never starves them, and further recover and research Children take
  only the Slots the kinds before them do not need: a Project with only
  recover or only research Demand runs as many Children as that Demand, its
  Cap and the free Slots allow. Choosing which Project gets a free Slot stays
  blind to kind. A Project may recover unless it is Backing off or
  its Code Forge has no pull requests. A recover Child takes the starting
  turn like any other and counts as a running Child for the Pool and for
  its Project's share, as does a security Child, which names no source: its
  launcher (verb `security`) sweeps the first due one. A Backing off Project
  starts no security Child, so it is never the Trial Child. There is no setting for the split between kinds, nor
  one that turns recover on or off: recover Demand only arrives in readings,
  and a Project whose Code Forge cannot relay bundles never reports any.
- A Child that exits with no claim, having found nothing to do (exit code 2)
  or issues open but none dispatchable (exit code 3), spends its kind for the
  Project. The edge says so with `ChildFoundNothing`, sent just before
  `ChildEnded`; any other exit, or a claim, sends it nothing. No Child of a
  spent kind starts until a probe begun after the exit (its reading's `seen`
  strictly after it) is read, whatever Demand it shows. A reading begun at or
  before the exit never lifts it, however much Demand it shows. The Project's
  other kinds carry on, and a new configuration does not lift it. A
  `ChildFoundNothing` for a Child that already claimed or ended is ignored,
  and a claim that follows one cancels it. A security Child spends security
  the same way.
- A Child is dropped from the core's records once no reading of its Project
  can count it, or at its end when its Project is disabled.

### The starting turn

- Across the whole Pool, only one Child at a time holds the starting turn: from
  the core emitting its `StartChild` until its claim, its exit without one, or
  the bound on the turn expiring. No other Child starts while it is held, in
  any Project, so two Children never race for one issue. A security Child's
  claim is its first Box-start record, which names the source: a security
  launcher writes no claim record. The next start is
  decided the moment the turn ends; no timer spaces starts apart, except the
  gap after a counted failure (see Backing off).
- A start that follows a claim is not delayed to let the Issue Tracker catch
  up. Its launcher may list the issue just claimed, because the tracker's
  label-filtered listing can lag the label swap. The pinned spindrift launcher
  passes over an issue a live run in its checkout holds, before it counts its
  one job (jordansmall/spindrift#8707), so the Child takes the next issue. When
  every listed issue is held it exits 2 and counts as finding nothing.
- Each start emits a `SetTimer` for `Timer::Turn(child)` one `turn_bound` on.
  If it fires while that Child still holds the turn, the turn passes on,
  `WriteEvent(TurnExpired)` is written once for that Child and the next start
  follows. The Child is not stopped and keeps its Slot. A turn timer firing
  after its Child claimed, exited or failed to start does nothing. A new
  `turn_bound` from a `Configured` event times only later starts; the timer of
  a turn already held keeps the bound it was set with.
- A Child whose turn expired and which later claims or exits does not end
  another Child's turn. Its late claim falls outside any starting turn;
  whether a probe's in-progress guard should widen for it is the Claims spec's
  question.
- Disabling the Project of the Child holding the turn leaves the turn held
  until that Child claims, exits or its bound expires.
- A probe never takes the turn and never waits for it.
- A Child's credential read (see Credentials) happens inside its turn: the turn
  and the Slot are taken when the core emits `StartChild`, and the turn timer
  runs during the read. A read longer than `turn_bound` expires the turn like
  any expiry, counted as a failure. The Child's `child-started` event, and a
  `turn-expired` that came while it read, are written once its launcher is
  started.

### Probing

- Every enabled Project is probed when the core starts, at a drawn point within
  one base interval (see Lengthened waits). A Project listed twice in a
  configuration is probed once, at start and on a new configuration.
- Each enabled Project has its own probe interval, which starts at the base. A
  reading sets a `SetTimer` for the Project's next probe one interval on. The
  fired timer emits a `Probe`.
- A reading with no Demand of any kind times the next probe one interval on;
  each further empty reading in a row doubles the interval, up to the ceiling.
  With a base of 60 seconds and a ceiling of 600, the gaps run 60, 120, 240,
  480, 600, 600.
- The ceiling is the longer of the host's `idle_ceiling` and the Project's own
  `idle_ceiling` (`ProjectConfig`, optional), and never less than the base
  interval; a shorter own value never shrinks the host's. The program passes
  the Project's `probe.idleCeiling`, and `None` when it sets none.
- A reading with Demand times the next probe one base interval on and returns
  the interval to the base, unless it is slowed (next bullet).
- A reading with Demand that arrives while the Pool is full, counting each
  Child from its start to its exit as Starting Children does, is slowed: it
  sets the interval to the ceiling and times the next probe one ceiling on,
  since no reading could start a Child then. A Project that is Held or Backing
  off when the reading arrives is not slowed. A slowed reading's Demand is
  still what a freed Slot is filled from, and a Foreign claim it finds still
  Holds the Project at once. The next reading with Demand while a Slot is
  free, or a reset (below), returns the interval to the base. An empty reading
  after a slowed one times the next probe one ceiling on, as any empty reading
  times one interval on.
- A slowed Project does not wait out its ceiling once a Slot frees. After each
  attempt to fill the Pool, if a Slot is free (the Pool is not full, no Child
  is in its starting turn, the core is not stopping) and no Project may start a
  Child, each enabled, awake Project that is not Paused, whose latest reading
  was slowed and that has no probe in flight is probed at once: a `Probe`, no
  `SetTimer`. Its
  reading times the next probe as above: one base interval on if the Pool is
  not full, one ceiling on if it has filled again. A probe due as a
  credentials re-ask (see Held Projects) is left where it is. The slowed mark is cleared
  by any reading that is not itself slowed (an empty one too), a failed probe
  and a reset. A Project not slowed is not probed early.
- A Child of the Project exiting, other than a found-nothing exit (next
  bullet), returns its interval to the base, and so does a Child being started
  for it, unless the Project's probe is failing (see A failing probe). A
  repeated `ChildEnded` for a Child already ended resets nothing.
  `ChildNotStarted` is not an exit and resets nothing.
- A found-nothing exit (see Starting Children) counts as an empty reading,
  doubling the interval up to the ceiling and setting it growing, so the next
  empty reading doubles again, instead of returning it to the base. Unlike an
  empty reading, it doubles even when it is the first empty reading after
  Demand. A Child started in the same step (say another kind's Child for the
  remaining Demand) returns the interval to the base, as any start does. It
  leaves a probe already set due where it was, pulls none in, and leaves the
  interval alone while the probe is failing.
- A reset at time `t` also pulls in a next probe due later than `t` plus one
  lengthened base interval: it is set again for `t` plus that, with a new
  `SetTimer`.
  The older timer still fires at its old time, and starts a probe only if one
  is due by then, as any timer does. A probe already due sooner, or in flight,
  is left alone, and the next reading uses the base.
- Only a Project's own events change its interval, apart from a new
  configuration. A Child or reading in another Project resets nothing, so a
  closed blocker is noticed by the waiting Project's own next probe.
- The status's `probe_interval` is the interval in force: the gap the latest
  reading timed (the ceiling after a slowed reading), or the base since a
  reset. A probe already set may stay due on an older, shorter gap. It is
  `None` for a disabled Project.
- While a probe is in flight the status shows no next probe, and a timer firing
  then does nothing.
- A probe timer firing before the Project's next probe is due (one an older
  reading set) does nothing. The edge must stamp a timer event with an `at`
  no earlier than the time the timer was set for; one stamped earlier is taken
  for an older reading's and does nothing, so no new timer is set.

### A check now

A Request of kind `check-now`, made by the command or on the Dashboard, asks for a Project's probe at once (see The
check-now command). A `stale` Request is refused by the core before anything else (see Requests). The core
answers it with `request-accepted` or `request-refused`, by the first of these that holds:

- A Project the build does not declare is refused as `no-such-project`, a
  disabled one as `disabled`, a Paused one as `paused` (see Paused Projects),
  an asleep one as `asleep` (see Asleep Projects), and one whose last probe was
  refused for the Issue Tracker's rate limit as `rate-limited`, since a probe
  could only be refused again.
- Otherwise it is accepted. The Project's interval returns to the base and a
  probe starts at once, in place of the one that was due. A probe already
  running answers it: no second probe starts. A probe due as a credentials
  re-ask (see Held Projects) is not brought forward: the Request is accepted
  and that probe stays due. The older timer still fires at
  its old time, and starts a probe only if one is due by then, as any timer
  does.
- What the probe finds is scheduled by the ordinary rules: no Child starts into
  a full Pool or past a Cap, and a slowed reading is still slowed. A Project
  that is Held for another cause or Backing off may be checked.
- A Project whose probes are failing, other than for the rate limit, is
  probed at once, but its failure wait is not shortened: the interval stays
  the failure's until a reading with counts ends it (see A failing probe).

### A try again

A Request of kind `try-again`, made by the command or on the Dashboard, asks a Backing-off Project to start its Trial
Child now (see Backing off and The try-again command). The core answers it
with `request-accepted` or `request-refused`, by the first of these that
holds:

- A Project the build does not declare is refused as `no-such-project`, a
  disabled one as `disabled`, a Paused one as `paused` (see Paused Projects),
  an asleep one as `asleep` (see Asleep Projects), and one that is not Backing
  off as `not-backing-off`. A rate-limited probe does not refuse it.
- Otherwise it is accepted. The Backing-off wait ends now, and the core
  writes `trial-brought-forward` right after `request-accepted`. The Trial
  Child then starts by the ordinary rules: it takes a Slot and the starting
  turn as any Child does, and waits for them when the Pool is full or the
  Project is at its Cap. A Held Project starts none until it is released, and
  the retry gap after a counted failure still holds (see Backing off).
- A Trial Child already running, or a wait that has already ended (the Trial
  waiting only for a Slot, the Cap, a hold or the retry gap), answers it: the
  Request is accepted and nothing changes, and no `trial-brought-forward` is
  written.
- Trying again does not end Backing off: only a Child completing its issue
  does. A failing Trial Child lengthens the next wait as usual, so asking again
  and again cannot start a stream of failing Children.

### An abort

A Request of kind `abort`, made by the command or on the Dashboard, asks that one
running Child be aborted (see The abort
command). Its `target` is the Child's identity (`child_id`), never its Slot, so
an abort asked a moment ago cannot reach a different Child that has since taken
the same Slot. The core answers it with `request-accepted` or `request-refused`:

- A Child that has ended, never ran, or is not held by this Katabatic (such as a
  leftover from an earlier Katabatic) is refused as `no-such-child`.
- Otherwise it is accepted, and the program stops that Child as a stop of the
  whole host would abort it. A Child with no earlier stop request is sent both
  of a launcher's stop requests in order, SIGTERM then SIGINT; one already
  draining is sent only the SIGINT.
- The Child then reaps its
  Boxes and spindrift returns its issue to Dispatchable, where it may be taken
  again. The Child ends with `stopped_on_request`, is Excused, and never counts
  towards Backing off. If it is still running after `child.abortWait`,
  `DidNotStop` follows as for any abort; nothing is killed.

### A failing probe

- A probe that got no answer (`CouldNotAsk`, but for `Held`) or was refused for
  the rate limit (`RateLimited`) reaches the core as `ProbeFailed { project,
  at, seen, failure }`, the `failure` a `ProbeFailure::Failed` or a
  `ProbeFailure::RateLimited` with its `reset`. `seen` is as in `Reading`: a
  failure older than the Project's latest reading changes no interval and sets
  no timer.
- The core publishes `probe-failed` for the first failure of a failing period
  and `probe-rate-limited` for the first refusal in a row, a dropped one
  included, and `probe-recovered` when `ProbeAnswered` ends the period. The
  edge sends `ProbeAnswered` just ahead of each `Reading`.
- While the latest reading failed, the Project has no Demand of any kind, so
  no Child of any kind is started for it. A Child started on an older reading
  could miss a Foreign claim that a working probe would have shown; a failing
  probe starts nothing, so none is missed. Running Children are left alone.
- The Project is not Held for it: `held` stays empty and `probe_failing` is
  true. A Hold the Project already has is unchanged.
- The first failure times the next probe one base interval on. Each further
  failure in a row doubles the interval, up to the Backing off ceiling
  (`backing_off_ceiling`, from the host's `backingOff.ceiling`, default 1
  hour). With a base of 60 seconds and a ceiling of 3600, the gaps run 60,
  120, 240, 480, 960, 1920, 3600, 3600.
- Only a reading with counts returns the interval to the base and ends the
  failure. A Child of the Project starting or exiting meanwhile does not.
- A rate-limit refusal sets the next probe at its `reset`, whatever the
  interval and even past the ceiling, but never less than one base interval
  after the refusal: a reset closer than that waits the base interval. The wait
  is lengthened from the refusal (see Lengthened waits), so never before the
  reset; the interval still doubles. A refusal with no reset, or a reset not
  after the refusal's `at`, waits the failure interval as any failed probe
  does.
- The program puts the wall-clock reset onto the core's clock
  (`on_core_clock`) before it sends `ProbeFailed`.
- A failed probe does not count toward Backing off (see Backing off).
- A probe that found credentials missing and a probe that would not spawn are
  not failed probes to the core. The first reaches it as `CredentialsMissing`
  (see Held Projects). For the second the program asks again after one base
  interval (`reprobe_later`), with no backoff.

### Sweeping

- Each enabled Project's first sweep falls due one sweep interval
  (`Config.sweep_interval`, from the host's `lateMergeSweep.interval`, default
  10 minutes) after the core first knows the Project, lengthened (see
  Lengthened waits); unlike the first probe, it is not spread. Each next one
  falls due one interval after the last was asked for, start to start, not from
  its result.
- A sweep takes no starting turn and fills no Slot. It is asked for (`Sweep`)
  whether or not the Project has Demand, while it is Held and while it is
  Backing off.
- While a sweep's result has not come back, a sweep falling due asks for no
  second one; the next due is still set.
- A failed sweep (`SweepFailed`) only sets `sweep_failing`, until a sweep
  succeeds (`Swept`). The Project is not Held, its starts and failure count are
  unchanged, and the next sweep falls due on the interval.
- From `StopStarting` until `ResumeStarting`, no sweep is asked for. A sweep timer firing
  before the next sweep is due does nothing, as does a stale one.
- A new configuration's interval applies from the next due; it does not move
  one already set. A Project disabled meanwhile drops its result.
- While a Project is asleep (see Asleep Projects) no sweep is asked for, and a
  sweep timer firing then does nothing. On waking, a sweep is asked for at once
  (unless one is still running) and the next is set one interval on.
- What the sweep on waking finds of a merge made while the Project slept was
  confirmed by reading spindrift's source at revision `dda6afe9`
  (`cmd/launcher/internal/settle/latemerge.go`), not by a test. The verb reads Records claimed within
  14 days (`LateMergeWindow`) before the earlier of now and the last successful
  sweep's stamp, so a Record claimed up to 14 days before the last sweep before
  the sleep is still read, however long the sleep. A merge made while asleep is
  therefore found, unless its Record was claimed more than 14 days before that
  last successful sweep, or, with no readable stamp (a Project never swept), more
  than 14 days before waking. The stamp is left alone by a sweep that stops on a
  rate limit or fails, which widens the next window rather than narrowing it. A
  Child's own end-of-run sweep is skipped (see The late-merge sweep), so it adds
  no sweep while asleep. spindrift also throttles the verb to one run per 15
  minutes; a wake within that gap of the last claim does nothing, and the next
  sweep one interval on finds the merge.
- `tests/program.rs` runs the whole program with a short sweep interval and
  shows the stand-in's `late-merges` verb run for the Project. At exit the
  program waits for a sweep still running (see The late-merge sweep).

### Backing off

- The core keeps a count of consecutive failed Children per Project
  (`failures` in the status). The edge reports the plain facts of each
  Child's end as `ChildEndReported { child, end, at }` just before
  `ChildEnded`, or before `ChildNotStarted` for a Child it could not start.
  `ChildEnd` is the core's own type, not the launcher's report format:
  `settled` (whether a settled record arrived, whether it says `complete`,
  and its note class), `stopped_on_request`, `exit` (`Exited` with its code
  and, for a Child that claimed nothing, what the code says as an
  `Unclaimed`; `Killed`; `TimedOut`; `NotStarted`; or `Unwatched` for a
  Child left over from before a restart) and `claimed`. The edge classifies
  no end: the core works out each Child's ending from those facts and folds
  it in at that `ChildEnded` or `ChildNotStarted`. Endings are counted in the
  order they arrive.
- What counts, by the ending the core works out:

  | Ending | Count |
  | --- | --- |
  | `Complete`: settled `complete` | cleared to 0, and Backing off ends |
  | `SettledFailing`: settled `failed`, `ambiguous` or `recoverable` with no note class, or a state the reader does not know | +1 |
  | `Failed`: no settle, and a claim exited unsettled, a failed exit (any code the table does not name, and 0 with a claim, 4, 5), an invalid configuration, a signal, a timeout, or a Child that could not be started | +1 |
  | `SettledSpent`: settled with a budget exhausted or a model-limit give-up | unchanged |
  | `Excused`: asked to stop, its Box absent, exited 0 with no claim (lost or already in flight), or left over from before a restart | unchanged |
  | a found-nothing exit | +1 for the second in a row (see `empty_exits`), none for the first |
  | a starting turn expiring | +1 once per Child; its own failing ending is then left out |

- A recover Child's `Complete`, `SettledFailing` and `SettledSpent` change
  nothing: it settles what an earlier Child left, so its outcome says nothing of
  the Project's health. Its `Failed` ending and its turn expiring count as any
  Child's do.
- A security Child's exit with nothing to do never feeds the failure count.
  Once its Box has started its ending counts neither way: a failed sweep is no
  counted failure, and a completed one neither clears the count nor ends
  Backing off. A failure before its Box starts (an unknown exit code, a signal,
  an error starting it, an expired starting turn, a failure exit with no
  Box-start record) counts as for any Child. A Child of a kind this build does
  not know, handed across a Handoff, holds its Slot but is never read as work
  and its ending counts neither way.
- After a counted failure the Project starts no Child, a Trial Child included,
  until one base interval after that failure, lengthened (see Lengthened
  waits). The core sets `Timer::Retry(project)` for that time, and the Project
  fills Slots when it fires. A `Complete` that clears the count, and a new
  configuration, clear the gap.
- When the count reaches `backing_off_threshold` (the host's
  `backingOff.threshold`, a count, default 3; 0 is taken as 1), the Project is
  Backing off (`backing_off` in the status) and the core writes one
  `BackingOff { project }` record, not again while it stays so.
- A Project that is Backing off starts no Child of any kind, except a Trial
  Child (below). Running Children are left alone. Probes continue, so a
  reading still shows its Demand, but none is acted on until the Project
  leaves Backing off or a Trial Child starts.
- The wait: the first wait is `backingOff.firstWait` (default 300 seconds, 5
  minutes), counted from the failure that put the Project into Backing off.
  Each further failure counted while it is Backing off doubles the wait, up to
  the Backing off ceiling (`backingOff.ceiling`, default 3600 seconds, 1 hour).
  The wait is never shorter than the first wait, even when the first wait is
  above the ceiling. A failure from a Child that was already running restarts
  the wait from that failure, at the doubled length. The core sets a
  `SetTimer` for `Timer::Trial(project)` at the end of the wait, lengthened
  (see Lengthened waits), and the
  status's `next_trial` shows when the next Trial Child may start (the status
  file's `backingOff.nextTrial`).
- The Trial Child: when the wait is over, the core starts exactly one Child
  for the Project, research or work by the usual kind order, and never
  recover or security. It takes a Slot by the ordinary sharing rule, with no priority.
  Nothing else is started for the Project until it ends, and `next_trial` is
  empty while it runs. How it ends sets the next wait:
  - it fails (`Failed` or `SettledFailing`, or it could not be started): the
    wait doubles, and counts from the Child's end;
  - it counts neither way (`Excused`, `SettledSpent`, or a found-nothing
    exit that is not a second in a row): the same wait, from its end;
  - its starting turn expired: the one failure is counted then, doubling the
    wait once, and its own ending adds nothing.
  When the Trial Child completes, the Project leaves Backing off (below).
- Held wins: a Held Project starts no Trial Child. The wait keeps running; once
  the Project is released a Trial Child starts at once if the wait is over,
  with no further wait. A try-again Request does not change this (see A try
  again).
- Leaving: a non-recover `Complete` ending from any Child, a Trial Child or
  one that was already running, clears the count and ends Backing off at once;
  the core writes one `BackingOffEnded { project }` record, whenever a Project
  stops Backing off, and the Project fills Slots by the ordinary rule. Excused
  or spent endings neither end it nor count.
- A new configuration ends every Backing off, including that of Projects it
  did not change, and returns every Project's failure count to zero. The core
  writes one `BackingOffEnded` record for each Project that was Backing off,
  and the freed Projects fill Slots at once. It changes the threshold, the first
  wait and the ceiling for later counts. The found-nothing run (`empty_exits`) is
  left alone. Every start of Katabatic does the same, since nothing is kept.
- Whole-program runs in `tests/program.rs`, with the stand-in as the probe and
  launcher, show a failing Project Backing off, getting one Trial Child, and
  sharing the Pool again once that Child completes, with a `backing-off` and a
  `backing-off-ended` event for the Backing off.
- The core maps a Child's end to an ending (`ChildEnd::ending` in
  `src/schedule.rs`), the same for every kind, then applies the recover and
  security rules from its own record of the kind:
  - A settled Child: `complete` is `Complete`; otherwise `Excused` if it
    stopped on request, `SettledSpent` if the settle names a note class, else
    `SettledFailing`.
  - An unsettled Child: `Excused` if it stopped on request, exited 7 (stopped
    on request) or 8 (Box absent) with no claim, exited 0 with no claim, or
    ended unwatched; no ending for 2 or 3 with no claim (found nothing), left
    to the found-nothing rule; otherwise `Failed`.
  - A Child that could not be started is reported with the exit `NotStarted`,
    which reads as `Failed`. For a Child given back because its Project became
    Held the program sends `ChildNotStarted` alone, with no end: it is not a
    failure.

### A new configuration

- Raising the Pool size opens Slots at once: each enabled Project is filled
  while it has remaining Demand.
- Lowering it starts nothing until the running Children number fewer than the
  new size, and stops none. No scheduling rule ever stops a Child.
- A Project newly enabled is probed, at a drawn point within one new base
  interval, as at start (see Lengthened waits). A reading taken before the
  configuration that enabled it is ignored. Every other Project's probe
  interval returns to the new base, and a next probe due later than one new
  base interval on, lengthened, is pulled in to it (see Probing). A Project
  whose probe is failing stays failing and keeps its interval and next probe,
  including a rate-limit wait, until a reading with counts.

### Disabled Projects

The operator disables a Project with `projects.<name>.enabled = false`; see
[Disabled and failing Projects](#disabled-and-failing-projects).

- A disabled Project is never probed and never started for. The core holds no
  scheduling state for it, so a timer for it does nothing and a reading for it
  starts nothing and sets no timer.
- A Project disabled by a new configuration keeps the Children it already
  has running; their exits start nothing for it. Its status reports those
  Children with no next probe, and is `None` once none run.

### Held Projects

- `Held { project, cause, at }` makes a Project Held for a cause;
  `HoldEnded { project, cause, at }` ends that cause. Causes are a set: a
  cause reported twice is one cause, and one `HoldEnded` releases it.
- While any cause remains, nothing of any kind is started for the Project,
  whatever its Demand or the free Slots.
- Probes continue, and Children already running keep running; their exits
  are handled as usual.
- When the last cause ends, the Demand the Project has is acted on at once,
  with no trial step first.
- Other Projects are unaffected and are started for as usual.
- The core raises five causes itself, with no `Held` event: `foreign-claim`,
  `box`, `runtime`, `model-account` (see the sections below) and
  `credentials`. The program sends neither `Held` nor `HoldEnded`.
- `CredentialsMissing { project, need, files, at }`, sent when a probe or a
  Child about to start could not read the Project's credentials, Holds the
  Project for `credentials` and publishes one `held` event with `need` and
  `files`. Unless a probe is already due, the core sets the next probe exactly
  one base interval on, not lengthened (the credentials re-ask). The next
  `ProbeAnswered` ends the Hold and publishes `hold-ended`. The status carries
  the cause as `credentials_hold`.
- The status lists each cause in `held` (`foreign-claim`, `box`, `runtime`,
  `model-account`, `credentials`), and none once all have ended.
- A Project outside its Awake window is asleep, not Held: it is missing
  nothing, and its status says `asleep` apart from `held` (see Asleep
  Projects).
- No command releases a Project from Held; only the end of each cause does.
- Holds are not persisted: they start empty at every start of Katabatic. A
  hold an edge reported is kept while its Project is disabled and applies
  again once it is enabled; a `Held` for a Project not yet enabled holds it
  once it is. While such a Project has no running Children, `status` returns
  `None`, so its causes are not listed until it is enabled. The Box, Runtime
  and credentials Holds are kept through a disable the same way (see The Box
  Hold).

#### The Box Hold

- At every start, and for each Project a new configuration enables, the core
  Holds the Project for its Box (cause `box`, `BOX_CAUSE`). Its Box build is
  due only once the Project's latest Runtime check has passed (see The Runtime
  Hold). Nothing about readiness is persisted: every start, the one after each
  Apply included, Holds every enabled Project again.
- At most `box_builds` builds run at once (0 is taken as 1), one per Project,
  and a free place goes to the first due Project, whose latest Runtime check
  passed, in this order: a Project
  whose Child found its Box absent (below); then a Box not ready whose last
  build did not fail, or not built since this start; then a
  Project whose last build failed, once its retry wait is over; then a ready
  Box whose routine rebuild is due. Within each group a Project with Demand
  goes first, then configuration order, not the order the builds fell due. A
  build takes no Slot and not the starting turn.
- A build that passes ends the Hold, and the Demand the Project has is acted
  on at once, as when any Hold ends.
- A build that fails or times out keeps the Hold and falls due after a wait,
  by a `Timer::BoxBuild` the core sets. The wait is one check interval after
  the first failure and doubles with each consecutive failed or timed-out
  build, up to the Backing off ceiling (never below one check interval), then
  is lengthened (see Lengthened waits). A build that passes returns the wait
  to one check interval, and its routine rebuild falls due a flat check
  interval on, undrawn. A new configuration returns it to one check interval:
  a failing Project's next build, if due later, is pulled in to one check
  interval on, lengthened. Katabatic's start returns it too, since nothing is
  persisted. Such a build counts toward no failure count, Backing off or probe
  interval.
- A ready Box is built again each check interval after its last build ended,
  so an image lost from the runtime or store paths collected are noticed
  before a Child finds them missing. The Project is not Held while a routine
  rebuild runs. One that passes changes nothing and writes no core event, so
  no `box-built` line and nothing on stdout; its log is still written, and
  log removal still clears it. One that
  fails Holds the Project for its Box and writes `held` once, and is
  retried as any failed build is.
- A Child that ends with its Box absent (spindrift's `box-absent-exit` code,
  reason `box-absent`) has claimed nothing. The edge sends `ChildBoxAbsent` just before `ChildEnded`,
  and the core Holds the Project for its Box at once (writing `held` if it
  was not Held for it) with its build due at once, in the first group. The starting
  turn ends at the exit, as for any exit without a claim, and the end counts
  as neither a failure nor a completion. While a build of the Project runs,
  no second one is asked for: that build's result decides the Hold. The
  Project leaves the first group when any build of it ends, or when a
  configuration disables or removes it, so a failed rebuild is retried as any
  failed build is.
- A Project a new configuration disables is not built and loses its last
  build, but keeps its Box Hold, as any Hold is kept. Enabled again, it is
  built afresh and writes no second `held`. A build still running for it
  keeps its place and releases nothing: its end changes no Hold, and the
  Project is not built again until it ends.
- The core writes a `box-built` record for a build only when it is news: the
  Project's first build since Katabatic started or since the Project was
  enabled, every build that failed or timed out, and the first build that
  passes after a failure. Any other passing build, a routine rebuild among
  them, writes none. A passing build asked before a disable is not a first
  build. The record carries the `result`, the `output` and the `seconds` the
  build ran.
- The core publishes one event when the Hold begins (`held` with `cause`
  `box`) and one when it ends (`hold-ended` with `cause` `box`, carrying the
  passed build's `output`). A failed build ends no Hold and writes
  no `hold-ended`; its `box-built` line shows it (see A Box build). These
  lines are internal until the Published surfaces spec shapes them.
- `Core::status` reports `last_box_build` (the latest build's `at`, `result`
  and `output`, whatever its result; `None` before one ends) and
  `next_box_build` (when the next build falls due, after a pass as well as a
  failure; `None` only while one runs).

#### The Runtime Hold

- Each enabled Project is asked for a Runtime check (`Action::CheckRuntime`)
  at every start of Katabatic and each time it is enabled, and again one check
  interval after and every check interval after, by a `Timer::RuntimeCheck` the
  core sets; the wait is flat, undrawn. An asleep Project is asked when it
  wakes. No second check is asked for a Project while one runs. A check takes
  no Slot and not the starting turn. No check is asked from
  `Event::StopStarting` until `Event::ResumeStarting` (see A Handoff); a
  Project a new configuration enables during the stop is asked once at
  `Event::ResumeStarting` instead, and one check interval after that, unless
  its latest check passed, one still runs, or it is disabled again by then; an
  asleep one is asked when it wakes. Production sends no new configuration
  after startup; the rule is the core's own. A new configuration keeps a check
  already set, so a changed check interval applies from the check after it.
- A Box build is due only once the Project's latest check has passed: at start,
  the check comes first and the build after it passes, and a pass following a
  failure makes the build due at once.
- A check that fails (`RuntimeChecked` with `RuntimeCheckResult::Failed`)
  Holds the Project for its Runtime (cause `runtime`, `RUNTIME_CAUSE`) with the
  check's words as the reason, which the core does not read. The next check
  that passes ends the Hold, and the Demand the Project has is acted on at
  once, as when any Hold ends. A failed check leaves the failure count, the
  probe interval and the Box build wait unchanged.
- The core publishes one event when the Hold begins (`held` with `cause`
  `runtime`) and one when it ends (`hold-ended` with `cause` `runtime`,
  carrying the reason of the latest failed check),
  none for a check that changes no Hold. The Hold is kept while the Project is
  disabled, as any Hold is.
- The program carries out `CheckRuntime` as an Errand with
  `runtimeCheck.timeLimit`, and tells the core how it ended. Delegation of
  cgroup v2 is required of a Project whose description says
  `requiresCgroupDelegation`. A Project that does not require it never has
  delegation checked. A check that finds it missing fails, and the Project is
  Held for its Runtime with that row's output, as for any Runtime Hold. The
  reason of a failed check is:
  - for `Failed { rows }`, each row's `output` and then its `remedy` on the
    next line (an empty part is skipped), the rows joined by newlines; when
    that gives no words, `the check failed with no failing row; its output is
    in <path>`, the path absolute;
  - for `TimedOut`, `the check timed out after <N>s; its output is in <path>`,
    the path absolute;
  - for `NoResult`, `the check gave no result; its output is in <path>`;
  - for a check that could not be started, `the check could not be started`,
    with `katabatic: cannot check the Runtime of <project>: <error>` on
    stderr.
- Both events carry the `reason`, escaped to one line as a probe's
  message is. The status file's `held` lists the Hold with its `reason`.
- The program does not stop or replace itself while a check runs, because its
  launcher would outlive the program.

#### The Model account Hold

- Each Project has one Model account: its `ProjectConfig.model_acct` (the
  Project's `modelAccount` setting), absent meaning the
  host's, which every Project naming none shares. The name is a label.
- A Model account is limited while at least one running Child of a Project on
  it is Waiting out a limit (`Event::WaitingOutALimit { child, at, reset }`).
  Every Project on it is then Held for `model-account`
  (`MODEL_ACCOUNT_CAUSE`): nothing of any kind starts, recover and Trial Child
  included. Probes and sweeps continue, running Children finish, and a Backing
  off wait keeps running.
- A Child's account is the one its Project had when it started, kept in its
  record across a Handoff: a Child handed to a new core keeps it even if the
  new description moves or removes its Project, and is Waiting out a limit
  from the start, so that account does not look released because Katabatic
  was replaced.
- The account is released at once, with no trial step, when the last waiting
  Child stops waiting (`Event::WaitingOutALimitEnded`: it runs its Box again)
  or exits.
- A waiting Child keeps its Slot and issue, and counts against the Pool, its
  Project's share and its Cap.
- The core never ends a wait and never reads the reset; it is carried for the
  status only.
- A waiting Child handed to a new core limits its account from the start, and
  `Core::new` publishes the limited event.
- The core publishes one `model-account-limited` event when an account becomes
  limited and one `model-account-released` when it is released, however many
  Children wait, ahead of any start it unblocks.
- After a Handoff the new Katabatic records `model-account-limited` again for a
  limit still in force, so the event log can show two limited events for one
  ongoing limit.
- A second report that a Child began waiting out a limit, for a Child already
  waiting, is ignored, including any new reset time it carries.
- The status lists `model-account` in `held` for every Project on the account;
  each waiting Child, with its reset, is the `waiting` of its `children[]` entry.

#### Foreign claims

- A `Reading` carries `in_progress`, one `InProgress` per issue-backed kind
  (a missing kind has none): `untraced` (no Local trace), `live` (a Local
  trace and a live launcher) and `stranded` (a Local trace and no launcher),
  each a plain list of issue ids. The program's edge passes each probe's
  lists unchanged.
- Each `ProjectConfig` names its Issue Tracker's `tracker` name and `scope`.
  A sibling of a Project is another enabled Project on the same tracker and
  scope, the scope compared without letter case. The program passes the
  tracker and scope the build's description names.
- A sibling has traced an issue when its latest clean reading lists it `live`
  or `stranded`, whatever that reading's age, or when one of its running
  Children has claimed it: `ChildClaimed` carries the claimed `subject`, whose issue the core keeps
  (a subject that is no issue traces nothing), and a
  `Handed` Child carries the `issue` it claimed before the handover. A
  disabled Project has no reading, so an issue only it has traced can be a
  Foreign claim for an enabled sibling.
- A Foreign claim is an untraced issue of any kind that no sibling has
  traced. Projects on different trackers or scopes never subtract. The core
  Holds the Project for the cause `foreign-claim` itself, with no `Held`
  event: a reading with at least one Foreign claim makes it, a reading with
  none ends it. A sibling's later reading or claim changes the Hold only at
  the Project's own next clean reading. It counts with other causes, so the
  Project stays Held until all have ended.
- A reading older than the latest one changes nothing here. The `live` and
  `stranded` groups are used only to subtract from a sibling's Foreign claims.
- A reading's in-progress lists are discarded when a Child of the same Project
  or of a sibling was open at some moment between the reading's `seen` and its
  answer time, because that Child may have claimed an issue the probe then
  listed as untraced. A Child is open from its start until it claims or
  exits; one that claimed or exited at or before `seen` does not count, and
  one started at the answer instant does. A Child whose starting turn expired
  without a claim stays open until it claims or exits. The core judges this
  from its own record of Children, and keeps an ended Child until no
  sibling's latest reading is older than its claim or exit.
- A discarded reading leaves the Foreign claims and the Foreign claim Hold as
  they were and writes no record. Its counts are still used, so this never
  delays a start. There is no wait for two clean readings: the next reading
  that is not discarded Holds or releases as its lists say.
- An issue in a Project's lists, in any group, that a sibling has traced is
  matched by both. The core keeps the pairs currently matched; each clean
  reading recomputes its own Project's pairs from both sides' latest clean
  lists and traces, whichever side lists the issue. It writes at most one
  `ClaimsMatched` record, naming the reading Project and each newly matched
  issue with the sibling. A match is not written again while it stays
  matched, and is written again once it stops and starts being matched.
  Neither Project is Held for it, and whichever claimed it finishes it. The
  program writes no event for it yet: the Published surfaces spec shapes it.
  Nothing is persisted, so a new core writes each match again.
- `tests/claims_generated.rs` drives seeded sequences of readings and Child
  starts, claims and ends across shared and separate scopes, and checks that
  no Child starts for a Project whose latest clean reading named a Foreign
  claim and that no discarded reading changes a Hold.
- No command releases or ignores a Foreign claim. Nothing is persisted; a new
  core has none.
- The status lists the Foreign claims in `foreign_claims` (issue and kind,
  sorted), empty when there are none.
- The Hold carries the state directory's history, fixed when it begins and
  shown in the status as `foreign_claim_hold` while it lasts. A Hold that
  begins at the first clean reading after the core was told the directory was
  `Created` is `AlreadyInProgress`: the issues were already in progress when
  Katabatic began managing the Project. Every other Hold is `Other`, something
  other than Katabatic working the queue, with the stamp's time when the core
  knows one. Nothing is persisted, so after a restart a Hold on the same
  directory is `Other` with its stamp's time.
- Each reading writes at most one event, none when the set is unchanged: a
  `held` event with `cause` `foreign-claim` when the first appears, carrying
  `issues` and the `history`, `already-in-progress` or `not-katabatic`, with
  `stampedAt` when stamped; a `foreign-claims-changed` event when the set
  changes while Held, and a `hold-ended` event with `cause` `foreign-claim`
  and `issues` (the issues that ended) when none remain.
- Whole-program runs in `tests/program.rs`, with the stand-in as the probe,
  show a Foreign claim Holding only its own Project while a Project on another
  Issue Tracker scope keeps starting Children, one `held` and one `hold-ended`
  for the Hold, and a Child starting once the probe stops reporting the issue.
  An issue reported in a traced group (`marked_locked`, as a launcher run by
  hand from the Project's own state directory leaves) does not Hold. A Hold on
  a fresh state root has the history `already-in-progress`.

#### Stranded claims

- A Stranded claim is an issue in the `stranded` group of a Project's latest
  clean reading, of any kind: a Local trace and no launcher. The status lists
  them in `stranded_claims` (issue, kind and `recover`), sorted by issue as
  text, then by kind, so "10" comes before "5"; empty when there are none.
  Disabling a Project drops its Stranded claims.
- A Stranded claim never Holds its Project, and no event or record is written
  when one is found or gone.
- Every clean reading replaces the Project's Stranded claims. A reading whose
  lists were discarded (above), or one older than the latest, leaves them as
  they were.
- `recover` says whether a recover Child will take the claim up. Each
  Project's description says whether its Code Forge has pull requests
  (`hasPullRequests`, read as `has_pull_requests`). The build works it out from
  spindrift's `outboxRelayCapable` for the Project's Code Forge; a Connector
  forge gets what spindrift gives it. A Project without pull requests never has
  a recover Child started, whatever recover Demand it reads, and `recover` is
  false: the claim is left to the operator to relabel. A new configuration
  refreshes it for a Project already known.
- A whole-program run in `tests/program.rs`, with the stand-in as the probe,
  shows a Stranded claim with recover Demand of one taking a recover Child:
  the Demand verb and the Child are both given `--include-stranded`, and the
  Child's `recover-outcome` event names the Project, the issue and `released`.
  The probe drops the recover Demand after its first reading but still
  reports the claim; only one recover Child starts, and no Hold is written.

### Asleep Projects

- `Config.awake_window` and `Config.time_zone` are the host's window and zone,
  `ProjectConfig.awake_window` a Project's own, and `Config.wall_origin` the Unix
  time the core's `at` counts from, which the core cannot read for itself. A
  Project is awake only inside both windows; an empty window is always awake, so
  a Project with neither is never asleep. Neither a
  Project's window nor the host's can widen the other.
- `src/awake.rs` evaluates a window: `awake(spans, zone, at)` and
  `next_change(spans, zone, at)`, the first Unix time after `at` at which that
  differs (`None` for an empty window, or one that does not change within the
  next 9 days, as when it covers the whole week). It uses the standard library
  only, with no time zone crate.
- A span is read against the zone's local wall clock at each instant, so it
  keeps its clock times through a change of daylight-saving time and lasts an
  hour shorter or longer in elapsed time that day. A local time the change skips
  never occurs: a span that starts in the skipped hour opens at the change. A
  local time it repeats occurs twice: a span inside the repeated hour is awake
  both times and a span across it, without a break. `days` names the day a span
  starts on in local time.
- A `Zone` is read from a TZif file (RFC 8536, version 2 or later: the 64-bit
  block is used and the footer's POSIX rule governs every instant after the
  last transition), or from a POSIX rule, or is UTC. The program loads the file
  the description names as `host.timeZoneFile`, and uses UTC when it names none
  (see Running a build).
- A Project outside its window is asleep: `Core::status(project).asleep`. It is
  not Held. Asleep, it starts nothing of any kind, is not probed, is not swept,
  has no Box built and no Runtime check asked for; the timers for those that fire
  are ignored, and a probe due stays set for waking to place. Children already
  running carry on, and their exits are counted as for any Child. Nothing else
  changes for it, and other Projects are unaffected.
- A Project enabled while asleep is asked for no probe and its Box is not built,
  so it stays Held for `box` until it wakes and its build passes (see The Box
  Hold).
- The core sets a `Timer::Window(project)` for the next change of either window
  (the earlier of the two) and reads the state again when it fires, since a
  change of one window may leave the other closed. It writes one
  `ProjectAsleep` when a Project falls asleep or is enabled asleep, and one
  `ProjectAwake` when it wakes; the program writes them as `project-asleep` and
  `project-awake`. A stale `Timer::Window` does nothing, and a new
  configuration reads the state again at once.
- On waking, by its window timer or by a new configuration, the Project's first
  probe is placed within one base interval as after a start (at once when the
  draw is zero), a sweep is asked for at once, a Runtime check that fell due
  while it slept is asked for again, and its Box build and starts are acted on,
  so the Demand it was given before it slept is acted on once the probe's
  reading has come back.
- The edge drops its timers at `Event::StopStarting`, so `Event::ResumeStarting`
  sets each window timer again; one already due is answered first, before any
  start, so a Project that wakes there wakes as above. A Project that woke while
  starting was stopped is asked for nothing then; at `ResumeStarting` it is
  placed a probe and set a sweep timer one interval on like every awake
  Project, with no sweep at once. A Project still asleep then is placed no
  probe and set no sweep timer; waking places them.
- The status shows `asleep` (see The status file), the human `status` adds an
  `asleep` word to the Project's row, and the Dashboard's State reads
  `enabled, asleep`. A disabled Project is never asleep.

### Paused Projects

- A Project is Paused while it has a pause file,
  `<state root>/projects/<name>/pause.json`, whose end is still to come (see
  The pause and resume commands). The core holds the pause as a `Pause`, its end (`ends`) on
  the core's own clock. A Paused Project is not Held and not asleep: nothing is
  missing, the operator asked for the quiet.
- Paused, it starts nothing of any kind (work, research, recover, security or Trial) and
  is not probed. The timers for those that fire are ignored, and no probe is
  set until the pause ends. Children already running carry on, and their exits
  are counted as for any Child. Late-merge sweeps go on, and so do its Box
  builds and Runtime checks: the pause holds back Children and probes only. Backing off is kept and carries
  on: its failures and its wait are not changed. Other Projects are
  unaffected.
- A Request for a Paused Project is refused as `paused`, whatever its kind:
  both check for work now and try again now. The refusal comes before the
  asleep one.
- A pause ends in one of two ways. The core sets a `Timer::PauseEnd(project)`
  for its end; when it fires the core asks the program to remove the file
  (`Action::RemovePause`), and the program answers `Event::PauseRemoved`. On a
  removal the core publishes `pause-expired` with the pause's own end. Until
  the answer the Project stays Paused, and a pause made over the ending one in
  the meantime is left in place and holds the Project on to its new end. A
  file that cannot be removed is reported once on stderr (`katabatic: cannot
  remove the ended pause of <project>: <error>`) and the pause is lifted with
  no `pause-expired`. `katabatic resume` removes the file at once; the
  program's next look finds none (`Event::PauseLooked`) and the core publishes
  `resumed`. Pausing again replaces the file, and with it the end: the core
  publishes `paused` for the new end, and the older timer, which the core
  cannot cancel, does nothing when
  it fires. When a pause ends, either way, the Project's first probe is
  placed as after waking (see Asleep Projects), and the starts that the Demand
  it already showed allows are acted on at once.
- The program reads the pause files on the link watcher's tick, every
  `appliedBuild.checkInterval`, so a pause or a resume is seen within that
  long. It does not read them once a stop has begun or the running build has
  begun waiting to replace itself. A pause found already ended when it is read
  is removed and recorded as `pause-expired`.
- A pause lasts. It is a file, so it survives a stop and a start, a Handoff to
  a build that replaces the running one, and an Apply. At a start the program
  reads each enabled Project's pause before the core exists and gives each to
  `Core::new_paused`. The core writes no `paused` for those still in force: a
  running Katabatic
  wrote it when it first saw the pause, and a restart or a Handoff would
  otherwise write it again. A pause made while Katabatic was down, or while it
  was waiting to replace itself, never gets one, so a `resumed` or
  `pause-expired` may have no `paused` before it. A pause that ended while
  Katabatic was down is removed at the start and recorded as `pause-expired`
  with its original end, so the end is earlier than the event's time.
- An Apply that removes a Project from the configuration removes its pause at
  the start of the build that takes effect, so a Project declared again later
  does not come back Paused. A pause that cannot be removed is reported on
  stderr, with the Project's name, and the start goes on. A disabled Project
  keeps its pause file, which is neither read nor shown while it is disabled.
  The program never sends `Event::Configured` to a running core: a Project is
  enabled again only by the start of the build that takes effect, which reads
  its pause like any other. The core's own contract, which the program does
  not reach, is that an `Event::Configured` enabling it again holds the pause
  kept when it was disabled, so the Project is Paused from the moment it is
  enabled, not probed first, until the pause ends or a look finds it gone.
- A pause file this build cannot read whole is honoured as far as it can be
  read. One of a schema this build does not know, with an end time it can read,
  holds the Project until that end and is then removed like any other. One
  with no end time it can read is no pause, so an unreadable file never idles a
  Project for good. The `paused` event and the status then carry the end only.
- The status shows `pause` (see The status file), and the human `status` adds a
  `Paused:` row to the Project.
- The Dashboard can pause and resume a Project with actions on, writing and
  removing the same file as the commands, with origin `{"via": "dashboard"}`
  (see The Dashboard). It shows a Paused Project as `Paused`, until its end.

### Lengthened waits

- Every wait the core repeats for a Project is lengthened, each time it is
  set, by a fresh draw of up to a quarter of the wait: the probe interval
  after a reading, a pulled-in probe, a failing probe's interval, the wait to
  a rate limit's reset, every Backing off wait, the gap after a counted
  failure, the wait after a failed Box build and the wait between a Project's
  sweeps. A wait is never shortened, so a declared interval is a lower bound.
  There is no setting.
- The idle and Backing off ceilings bound the wait before the draw is added,
  so doubling does not compound it. With a base of 60 seconds, an idle ceiling
  of 600 and the largest draw, the gaps run 75, 150, 300, 600, 750, 750. The
  status's `probe_interval` is the declared interval; `next_probe` and
  `next_trial` are the lengthened due times.
- A Project's first probe after a start, or after the new configuration that
  enables it, is set with a `SetTimer` at a drawn point within one base
  interval rather than at once; a draw of nothing probes at once. A Project
  already enabled before a new configuration is not re-spread: a next probe
  due later is pulled in to one new base interval on, lengthened, so it falls
  between one and one and a quarter base intervals on.
- The draws come from the `Source` given to `Core::new`; each `draw()` is a
  `u32` read as a fraction of `u32::MAX`. A test fixes the source, and the
  same events with the same source give the same actions. The program draws
  from the standard library's per-process hash keys (`RandomState`).
- The starting turn's bound is a bound on one Child, not a repeated wait, and
  is not lengthened.

### The events bound

- Every rule the core repeats for a Project is at least one base interval
  apart: the probe interval in all its forms, the Backing off wait (the first
  is 5 minutes by default), the sweep interval and the gap after a failed
  Child. A probe refused for a rate limit waits until the reported reset, but
  never less than one base interval.
- `tests/events_bound.rs` runs one simulated day with one Project, a Pool of 4
  and the defaults (base 1 minute, threshold 3, first wait 5 minutes). There
  is no jitter, which is the fastest the rules allow. Children fail at once,
  the probe alternately fails and recovers, and a Trial Child completes at
  once, so the Project enters and leaves Backing off all day.
- Over 24 simulated hours the core asks for 1,239 events: 823 Child starts,
  206 Backing off, 205 Backing off ended and one each of a Box build, a Box
  Hold, its end, a failed probe and a change of Demand. It makes 1,441
  probes, none closer than one base interval. The day gives the same count
  twice, in under a second.
- The measured worst case, 1,239 events a day per Project at the defaults, is
  within one per base interval (1,440 a day). The test checks the total
  against that bound and checks each count above exactly.
- Why it holds: each Backing off cycle asks for threshold failing starts, the
  Trial Child's start and the two Backing off records, threshold + 3 events.
  The failing starts are one base interval apart, so a cycle lasts at least
  (threshold - 1) base intervals plus the first wait. The events stay within
  one per base interval whenever the first wait is at least four base
  intervals; at the defaults that is 6 events per 7 minutes.
- `generated_sequences_never_break_a_rule_of_starting` checks generated
  sequences of events: running Children never exceed the Pool size, a lowered
  Pool size starts nothing until running Children are below it, no Child starts
  for a Project that already has as many running Children, unclaimed ones
  included, as its Cap in force, so a lowered Cap starts nothing until its
  Project is below it, at most one Child holds the starting turn, and no Child
  starts for a Project that is Held, disabled or failing to probe. The
  generator gives each Project no Cap or one from 0 to 3, changes them on
  reconfiguration, and the test requires that it lowered a Cap under running
  Children and started Children up to a Cap many times over.

### A Handoff

- `Event::StopStarting` tells the core to start nothing new. From then no
  Child starts, however many Slots are free and however much Demand remains,
  until `Event::ResumeStarting`. The Child holding the starting turn still keeps it
  until it claims, exits or its bound expires, and `Core::starting_turn()`
  reads `None` once no Child holds it. Probes go on as before. When the event
  is sent, and what follows it, is the Lifecycle spec's. The program sends it
  when it begins waiting to replace itself (see The Applied build).
- `Event::ResumeStarting` is sent only after `StopStarting`, when the program
  gives up the replacement (the link names the running build again, or the new
  build cannot be started). The program ended every probe and sweep the core had
  asked for, and dropped every non-Turn timer that fired and every reading
  and sweep result, so the core treats those probes and sweeps as gone: it
  probes every Project afresh, sets a timer for each due time it holds, then
  starts whatever is due. Failure counts, Holds and Backing off are kept. The
  program sends it once no probe or sweep the wait ended is still out. After a
  stop request the core is never told to start again.
- `Core::new(config, at, source, handed)` takes the Children a Handoff passes
  over, each a `Handed`: its `ChildId`, Project, kind, Slot, whether it has
  `claimed` and the `issue` it claimed, whether it is `waiting` (Waiting out a
  limit), and the Model account it started under (`acct`). A start with a
  Handoff passes the Children it took up (see The Applied build), each with the
  id and Slot it had; a start without one passes each leftover Child (see The
  start without a Handoff), with a fresh id, and a fresh Slot when another
  leftover holds its own, since a dead Katabatic's ids and Slots can repeat.
- A handed Child counts against the Pool and its Project's share from the
  start. A handed recover Child counts like any running recover Child: it
  gives the later kinds the Project's next start while they have Demand, and
  further recover Children start once they do not. A handed research Child
  counts like any running research Child:
  it gives work the Project's next start while work Demand remains, and further
  research Children start once it does not. Its later claim, ending and exit
  are handled as any Child's: its exit frees its Slot and its ending counts
  towards its Project's failures. A leftover's end is told with the exit
  `Unwatched` and no settle, which reads as `Excused` and counts neither way.
- A handed Child that has not claimed counts as started and unclaimed against
  remaining Demand, but it does not hold the starting turn, and no turn timer
  is set for it. New Children get ids past the highest handed one.
- What crosses is each Child: its id, Project, kind, Slot, claim, Model account
  and whether it is Waiting out a limit. An open wait stays open, and the Child's next
  Box-started record or its exit ends it as for any Child. The new program
  writes `waiting-out-a-limit-ended` when a crossed Child's wait ends, and no
  `waiting-out-a-limit` again for that wait; a leftover after a start without a
  Handoff is always handed as not waiting. A crossed wait limits
  its Model account as any wait does, with no reset shown. Nothing else crosses: failure
  counts, Backing off, Holds and probe intervals all begin fresh, and a
  Project's first probe is spread as at any start.

### Not yet built

- The core's state is rebuilt at every start; nothing of it is persisted. The
  edge's Child records (see "Child records") are the only state read back.
- The reset a handed waiting Child reported is not handed, so its wait shows
  none.
- Nothing damps the share across Projects: it follows running Children at
  once.
- A probe that would not spawn is asked again by the program's edge after one
  probe base interval, with no backoff and not lengthened; the core does not
  retry it. The credentials re-ask has no backoff either (see Held Projects).

## The Configuration flake

An operator's Configuration flake builds its Configuration by calling
`katabatic.lib.mkConfiguration` with the options below. `system` names the
host's platform and is not an option; everything else is.

```nix
katabatic.lib.mkConfiguration {
  system = "x86_64-linux";
  pool.size = 2;
  runtime = "bwrap";
  git.name = "Katabatic Operator";
  git.email = "operator@example.com";
  projects.demo.flake = inputs.demo;
}
```

| Option                   | Meaning                                                    |
| ------------------------ | ---------------------------------------------------------- |
| `pool.size`              | How many Boxes the Pool runs at once. A positive integer, required, no default. |
| `runtime`                | The host's Runtime, which is the Runtime of every Project that names none. Required, no default. The accepted values are the Runtimes of Katabatic's pinned spindrift (`bwrap`, `podman`, `docker` and `rancher`), read from its runner rows; any other value fails as `runtime ... is not of type`. |
| `git.name`               | The git `user.name` every launcher gets when its Consumer flake sets none. A non-empty string, required, no default. |
| `git.email`              | The git `user.email` every launcher gets when its Consumer flake sets none. A non-empty string, required, no default. |
| `secretsFile`            | The host-wide Secrets file, offered to every Project: an absolute path, as a string, to a file outside the Nix store that holds credential values as plain data. Optional, default `null`. A Nix path value, a relative path, any other type, a path under the Nix store and a string that interpolates a store path (which carries store context) all fail the evaluation as `secretsFile ... is not of type`, the type being an absolute path outside the Nix store. The refusal stops the build, but the interpolation has already put the file in the store, so name the file by its location on the host as a plain string. The description omits it when `null`. |
| `extraVars`              | Extra non-secret variables every launcher receives, as plain data. An attribute set of strings, default `{}`. A name that is a spindrift setting (taken from spindrift's env-schema registry) fails the build as `extraVars.<name>: a spindrift setting`, so a Project is configured through its Consumer flake and never the environment. So does a name the launcher reserves for itself (`PATH`, `HOME`, `USER`, `XDG_RUNTIME_DIR`, `TMPDIR`, `LANG`, `GIT_CONFIG_GLOBAL`, `GIT_CONFIG_NOSYSTEM`, the same list as `BASE_VARS` in `src/launch.rs`; `XDG_RUNTIME_DIR` stays reserved on macOS, where the launcher does not set it), and an empty name or one containing `=`; the launcher would refuse each at every start. One message names every refused name, with the ways through (rename or remove it from `extraVars`). A Connector's own settings, which are registered per Consumer, are not seen by this refusal. The description always carries it, as `{}` when none. |
| `revision`               | The Configuration flake's own revision; an operator passes `self.rev or null`. Optional, default `null`. A dirty tree has no `rev`, and the description then omits it. |
| `projects.<name>.flake`  | The Project's Consumer flake input, required for each entry. The entry's name is the Project's identity and a directory name in the result, so it must not be empty, `.`, `..` or contain `/`. The input must resolve to a commit, as set out below. `projects` itself defaults to none. |
| `projects.<name>.enabled` | Whether the Project is evaluated, built and checked. A bool, default `true`. A disabled Project's Consumer flake is never read, so it has no harness and no `projects/<name>` in the result, and the description lists it by name as disabled. |
| `projects.<name>.driver` | Which of the Consumer flake's Drivers (the keys of `drivers` in its `spindriftHarnessArguments` export) the Project runs. A non-empty string, optional, default `null`, which runs the export's `defaultDriver`. Only the Driver the Project runs is evaluated; the others are never read, so a broken Driver nobody runs cannot fail the build, and naming one is the first time it is checked. |
| `projects.<name>.secretsFile` | The Project's own Secrets file, offered to this Project only: an absolute path, as a string, to a file outside the Nix store that holds credential values as plain data. Optional, default `null`. A Nix path value, a relative path, any other type, a path under the Nix store and a string that interpolates a store path (which carries store context) fail the evaluation as `projects.<name>.secretsFile ... is not of type`, the type being an absolute path outside the Nix store. The refusal stops the build, but the interpolation has already put the file in the store, so name the file by its location on the host as a plain string. The build never reads it, so the file need not exist when the Configuration is built, and the description omits it when `null`. |
| `projects.<name>.runtime` | The Runtime this Project's harness is built for, replacing the host's `runtime` for this Project only. One of the values `runtime` accepts, optional, default `null`, which uses the host's. The Consumer flake's own Runtime is not read. |
| `projects.<name>.weight` | The Project's relative claim on the Pool: a Project with twice the Weight is owed twice the share of Slots. A positive integer, default 1. |
| `projects.<name>.cap`    | The most Children the Project may have running at once, however free the Pool is. A positive integer, optional, default `null`, which is no Cap. |
| `projects.<name>.modelAccount` | A label naming the Model account the Project draws on; it is not a credential and holds none. A non-empty string, optional, default `null`, which is the host's one Model account. Declared and carried only. |
| `projects.<name>.probe.idleCeiling` | A ceiling for this Project's probe interval while it stays idle, in seconds, replacing the host's `probe.idleCeiling` for this Project. A positive integer, optional, default `null`, which uses the host's. It may only lengthen the host's: a shorter one fails the build (see below). It is the only `probe` option a Project entry has. A disabled Project's is not checked. |
| `projects.<name>.awakeWindow` | The spans of the week in which Katabatic acts for this Project, inside the host's `awakeWindow`: a Project is awake only inside both. A list of spans (see `awakeWindow`), default `[]`, which narrows nothing. Needs the host's `timeZone`. A Project outside either window is asleep (see Asleep Projects). |
| `probe.baseInterval`     | The base interval between probes of a Project's Demand, in seconds. A positive integer, default 60 (1 minute). |
| `probe.idleCeiling`      | The ceiling the probe interval grows to while a Project stays idle, in seconds. A positive integer, default 600 (10 minutes). |
| `probe.timeLimit`        | The time limit on a Demand probe, in seconds. A positive integer, default 120 (2 minutes). |
| `backingOff.threshold`   | How many consecutive failures put a Project into Backing off. A positive integer, a count rather than seconds, default 3. |
| `backingOff.firstWait`   | The first Backing off wait before a Project's first Trial Child, in seconds. A positive integer, default 300 (5 minutes). |
| `backingOff.ceiling`     | The ceiling for Backing off, for failing probes and failing Box builds alike, in seconds. A positive integer, default 3600 (1 hour). |
| `lateMergeSweep.interval` | The interval between late-merge sweeps, in seconds. A positive integer, default 600 (10 minutes). |
| `lateMergeSweep.timeLimit` | The time limit on a late-merge sweep, in seconds. A positive integer, default 300 (5 minutes). |
| `boxBuild.concurrency`   | How many Box builds run at once. A positive integer, a count rather than seconds, default 1. |
| `boxBuild.timeLimit`     | The time limit on a Box build, in seconds. A positive integer, default 7200 (2 hours). |
| `runtimeCheck.timeLimit` | The time limit on a Runtime check, in seconds. A positive integer, default 120 (2 minutes). |
| `logRemoval.enable`      | Whether Katabatic removes old logs from its Projects' state directories (see [Removing old files](#removing-old-files)). A bool, default `false`. |
| `logRemoval.days`        | How old a log must be before it is removed, in days. A positive integer, default 60. |
| `eventsRemoval.enable`   | Whether Katabatic removes old events from the Events database (`events_v1`; the Children in `children_v1` and `children_v2` they described stay). A bool, default `false`. |
| `eventsRemoval.days`     | How old an event must be before it is removed, in days. A positive integer, default 120. |
| `childrenRemoval.enable` | Whether Katabatic removes Children that ended long ago from the Events database (`children_v1` and `children_v2`; their events stay until `eventsRemoval` removes them, and their log files until `logRemoval` does). A bool, default `false`. |
| `childrenRemoval.days`   | How long ago a Child must have ended before it is removed, in days. A positive integer, default 120. |
| `checkInterval`          | The interval between Runtime checks and routine Box rebuilds, in seconds. A positive integer, default 300 (5 minutes); it may not be shorter than `probe.baseInterval`. |
| `awakeWindow`            | The spans of the week in which Katabatic acts for any Project; it is awake only inside them. A list of spans, default `[]`, which is always awake. A span is `{ start, end, days }`. `start` and `end` are a time of day as `HH:MM`, `00:00` to `23:59` with two digits for each part, in the host's `timeZone`; an `end` earlier than `start` means the span crosses midnight into the next day, and an `end` equal to `start` means it lasts a whole 24 hours. `days` is a non-empty list drawn from `mon`, `tue`, `wed`, `thu`, `fri`, `sat`, `sun`, the days the span starts on (a span that crosses midnight ends on the day after; a day listed twice counts once), and defaults to `null`, which is every day. A malformed time of day, a day that is not one of those, or an empty `days` fails the evaluation naming the option. Every Project is asleep outside it: nothing is started, probed, swept or built for it, though Children already running finish (see Asleep Projects). A span is read against the local wall clock in `timeZone`, so a daylight-saving change shifts it in elapsed time, not in clock time. |
| `timeZone`               | The one time zone, as an IANA name such as `Europe/London`, in which every Awake window is read. Optional, default `null`, and shaped like an IANA name: letters, digits, `_`, `+` and `-`, with components separated by `/`, so a path such as `../x` fails naming `timeZone`. Required once `awakeWindow` is declared on the host or on an enabled Project; the name is not checked against the time zone database when the Configuration is evaluated, but the build puts the zone's TZif file from nixpkgs' `tzdata` in its description (`host.timeZoneFile`), so a name tzdata has no file for builds and is refused at the program's start and by `katabatic check` (see Running a build). |
| `appliedBuild.checkInterval` | The interval at which the running Katabatic checks the Applied-build link (see The Applied build), in seconds. A positive integer, default 2. |
| `appliedBuild.applyWait` | How long Apply waits for the running Katabatic to become the new build, in seconds. A positive integer, default 300 (5 minutes). |
| `requests.maxAge`        | The staleness bound on a Request: how long the command waits for the answering event, and how long after it was made Katabatic will still take it up, in seconds. A positive integer, default 30. |
| `pause.longest`          | The longest a Project may be paused for, in seconds. A positive integer, default 86400 (24 hours). |
| `child.abortWait`        | The bound on the wait for an aborting Child, in seconds. A positive integer, default 120 (2 minutes). |
| `child.leftoverCheckInterval` | How often Katabatic checks whether a leftover Child (one a dead Katabatic left running past the abort wait) is gone, in seconds. A positive integer, default 5. |
| `child.turnBound`        | The bound on how long a Child may hold the starting turn before it passes on, in seconds. A positive integer, default 120 (2 minutes); provisional until a hand trial of a real Project measures how long a healthy launcher takes to reach its claim. |
| `dashboard.listenAddress` | The address the Dashboard listens on, as `ip:port` or `[ipv6]:port`; a host name, or an address with no port, is refused naming the option. Default `127.0.0.1:8098` (loopback). A non-loopback address serves every Project's logs to anyone who can reach it, unauthenticated. The Dashboard of a build listens on its own build's value (see The Dashboard). |
| `dashboard.look` | The look the Dashboard opens every page in when the query names none: one of `ledger` (the Ledger's own neutral look), `solarized`, `catppuccin-frappe`, `catppuccin-macchiato`, `catppuccin-mocha`, `gruvbox`, `tokyo-night`, `tokyo-night-storm`, `tokyo-night-moon`, `dracula`, `nord` or `nord-snow-storm`. Any other value is refused naming the option. Default `ledger`. The Dashboard of a build opens in its own build's value (see The Dashboard). |
| `dashboard.actions.enable` | Whether the Dashboard offers actions and accepts writes. Off, no page offers an action and a `POST` to one is answered `403`. On, each Running card on the Ledger offers an abort, and each Project offers to check for work now, try again now, pause and resume (see The Dashboard). Default `false`. |
| `dashboard.actions.behindAuthenticatingProxy` | Declares that an authenticating proxy fronts the Dashboard. With `dashboard.actions.enable` on and a `dashboard.listenAddress` that is not loopback, the Dashboard exits 1 at start unless this is `true`; with it `true`, a write is also accepted for a `Host` that is not loopback. Default `false`. It authenticates nothing itself: it is the operator's word. |
| `runtimes.bwrap.program` | The package whose main program is the `bwrap` every launcher runs, or the absolute location of a `bwrap` on the host as a string. Default: Katabatic's nixpkgs `bubblewrap`. |
| `runtimes.bwrap.helperPrograms` | The packages whose main programs a launcher's `bwrap` runs by bare name, in search-path order; an entry may instead be the absolute location of a program on the host as a string, reached by its last component. Default, in order: `pasta` (from `passt`) and `sh` (from `dash`). A declared list replaces the default, in the order written. |
| `runtimes.podman.program` | The package whose main program is the `podman` every launcher on the `podman` Runtime runs, or the absolute location of a `podman` on the host as a string. Default: Katabatic's nixpkgs `podman`. |
| `runtimes.podman.helperPrograms` | The packages whose main programs a launcher's `podman` runs by bare name, in search-path order; an entry may instead be the absolute location of a program on the host as a string, reached by its last component. Default: none, because nixpkgs' `podman` sets its own `PATH` for the helpers it runs. Rootless `podman` also needs the distribution's setuid `newuidmap` and `newgidmap`, which an operator adds as locations. A declared list replaces the default. |
| `runtimes.docker.program` | The package whose main program is the `docker` every launcher on the `docker` Runtime runs, or the absolute location of a `docker` on the host as a string. Default: Katabatic's nixpkgs `docker-client`. |
| `runtimes.docker.helperPrograms` | As `runtimes.podman.helperPrograms`, for `docker`. Default: none. |
| `runtimes.rancher.program` | The package whose main program is the `nerdctl` every launcher on the `rancher` Runtime runs, or the absolute location of a `nerdctl` on the host as a string, such as the one Rancher Desktop installs under `~/.rd/bin` (written out in full). Default `null`: a Project that runs on `rancher` fails the build until it is set (see below). |
| `runtimes.rancher.helperPrograms` | As `runtimes.podman.helperPrograms`, for `nerdctl`. Default: none. |
| `nixProgram`             | The package whose main program is the `nix` a Box build runs, or the absolute location of a `nix` on the host as a string. Default: Katabatic's nixpkgs `nix`. |
| `secretCommandPrograms`  | The programs a Secrets file's `<NAME>_CMD` command can run by bare name: a list of packages and absolute locations as strings. A package contributes its whole `bin` directory, so a vault tool runs its own helpers (rbw's `rbw-agent`); a string contributes only that one program, by its last component, and is not checked at build. The directories are searched in order, after Katabatic's own programs, by that command only, never by a launcher. Host-wide, never set in a Consumer flake. Example: `[ pkgs.rbw ]`. Default: `[ ]`; a bare name not found then exits 127 and Holds the Project as `command-failed`. |

The `git`, `probe`, `backingOff`, `lateMergeSweep`, `boxBuild`, `runtimeCheck`,
`logRemoval`, `eventsRemoval`, `childrenRemoval`, `checkInterval`,
`appliedBuild`, `requests`, `pause`, `child`, `runtimes.bwrap`,
`runtimes.podman`, `runtimes.docker`, `runtimes.rancher`, `nixProgram`,
`secretCommandPrograms`, `timeZone` and `extraVars` options are host-wide:
they are set once at the top level, and a Project entry has no such option,
except that it may set its own `probe.idleCeiling` (and `awakeWindow` is set on
both). There are no per-Project variables: `projects.<name>.extraVars` fails as
an unknown option, `projects.demo.extraVars ... does not exist`.

Each of the program options (a Runtime's `program`, its `helperPrograms` and
`nixProgram`) holds a package or, for a program already on
the host, its absolute location as a string. The launcher's search path
links a Runtime's program under the name spindrift runs (`bwrap`, `podman`,
`docker` or, for `rancher`, `nerdctl`) and the Nix program as `nix`, whatever the
package's `meta.mainProgram`, which only locates the executable; a helper is
linked under its own `meta.mainProgram`. A package whose `meta.mainProgram` is
missing, empty, `.`, `..` or contains `/` (for a helper too), a Nix path
value, a relative path, a path under the Nix store, a string that carries
store context, a location with an empty, `.` or `..` component (so one
ending in `/` or spelling the store `/nix//store`), a location holding a
control character, or any other type fails the build naming the option.

The `podman`, `docker` and `rancher` program options are read only for a
Runtime some enabled Project runs on (its own `runtime`, else the host's), so
a mistyped or unset option of one no enabled Project uses fails nothing and
changes nothing in the description; the `runtimes.bwrap` options are always
checked. The one without a default is
`runtimes.rancher.program`: Katabatic cannot know which `nerdctl` matches the
Rancher Desktop VM the operator installed. An enabled Project on `rancher`
with it unset fails the build, before its Consumer flake is read, naming the
Project, whether the Runtime is its own or the host's, and the option. The ways
through are to set it to the location of Rancher Desktop's `nerdctl`, to give
the Project another Runtime, or to disable the Project.

A location reaches the search path the way a package does, through a
directory in Katabatic's build that holds only a symlink to it, so naming
`/usr/bin/newuidmap` brings that program and nothing else from `/usr/bin`. The
link is named as above for those programs and by the location's
last component for a helper. The build does not check that a location exists;
a missing one is for the Runtime check to catch.

A program reached through such a link runs as it would at its location.
`exec` resolves the symlink and runs the target file, so the setuid and setgid
bits and the file capabilities applied are the target's, never the link's own
mode, which Linux ignores. `argv[0]` is the link's name: the Runtime's program's
bare name or `nix`, and
for a helper the last component of its location. This holds for a setuid
id-mapping helper such as `newuidmap`. The flake check
`runner-programs-come-from-katabatic` confirms that the launcher finds the
link to a location (using `/bin/sh`). It cannot run a setuid helper, because
the build sandbox has no setuid-root file (the store refuses setuid bits and
builds run with `no_new_privs`) and no `/etc/subuid`; that part rests on the
reasoning above.

The lock file's commit for the input (its `rev`) is the Project's Pin. There
is no State root setting (see Choosing the State root). An option that is
missing, misspelled or of the wrong type fails the evaluation; the message is
the module system's own and names the option, for example `pool.size`,
`pool.sise ... does not exist` or `runtime ... is not of type`. A timing or
limit option that is zero, negative or of the wrong type fails the same way,
as `probe.baseInterval ... is not of type`, and one set on a Project entry
fails as, for example, `projects.demo.probe.baseInterval ... does not exist`. A
`checkInterval` shorter than `probe.baseInterval` fails the build with a
message naming both settings; an equal one builds.

A Project's `probe.idleCeiling` shorter than the host's fails the build as
`Project '<name>' cannot be built: projects.<name>.probe.idleCeiling (<n>s) is
shorter than the host's probe.idleCeiling (<n>s), and a Project's idle ceiling
may only lengthen the host's`, with the ways through: raise it, remove it or
disable the Project. An equal or longer one builds, and a disabled Project is
not checked. A host `awakeWindow` with no `timeZone` fails naming both
(`awakeWindow is declared but timeZone is not`), with the ways through: set
`timeZone` or remove `awakeWindow`. So does an enabled Project's
`awakeWindow`, as `Project '<name>' cannot be built:
projects.<name>.awakeWindow is declared but timeZone is not`, with the ways
through: set `timeZone`, remove the Project's `awakeWindow` or disable the
Project. A disabled Project's window is never read, so it needs no `timeZone`.
There is no default zone, because one the operator did not choose would shift
the window silently. A `weight` or `cap` that is zero, negative or of the wrong
type fails as `projects.<name>.weight ... is not of type`.

Each Project's Pin is its own input's `rev`, so moving one is one lock update
(`nix flake update <input>`) and leaves every other Project's Pin where it
was. Katabatic never moves a Pin itself and has no notion of a Project's tip.
See [ADR 0005](adr/0005-katabatic-never-moves-a-pin.md).

A Project name that is not usable fails as
`projects."<name>" is not a usable Project name ... Rename the entry.` A
Project whose Consumer flake cannot be built fails as
`Project '<name>' cannot be built: <what>`, with the context `while reading
the flake of Project '<name>'. Ways through: fix the Consumer flake and move
its Pin, put the Pin back, or disable the Project.` printed once.
The cases are:

- a flake with no `legacyPackages.<system>.spindriftHarnessArguments` export,
  or an export with no `spindriftVersion`, which fail as `its spindrift is too
  old to be managed (<what>); update its spindrift.` A flake with no
  `legacyPackages` output at all says it is not a spindrift Consumer or does
  not export `spindriftHarnessArguments`;
- an export whose `spindriftVersion` is not `major.minor.patch` (with an
  optional `-` or `+` suffix), which names the setting and the value;
- an export whose `spindriftVersion` is outside Katabatic's spindrift's
  breaking series, which is the same minor before 1.0 and the same major after.
  Both versions are named. An older one says the Consumer side has to move
  (`update its spindrift to the <series> series`), a newer one that Katabatic's
  side has to (`update Katabatic to one whose spindrift is in the <series>
  series`). A version newer than Katabatic's within the series builds;
- a driver argument that Katabatic's spindrift `mkHarness` does not take,
  which names `drivers.<driver>.<key>` and Katabatic's spindrift version. An
  unknown key inside `defaults` is refused by `mkHarness` itself
  (`mkHarness: unknown defaults key(s): ...`), as is a key spindrift has
  removed (`mkHarness: defaults.<key>: <message>`), inside the same context;
- an export whose `drivers` is missing or not an attribute set, that has no
  `defaultDriver`, or that lacks that driver in `drivers`;
- a `projects.<name>.driver` naming a Driver the export does not declare in
  `drivers`, where the message lists the declared ones;
- a `defaults.networkMode`, `defaults.codeForgeRemoteURL` (`forge.remoteURL`)
  or `defaults.baseBranch` (`git.baseBranch`) that is not a string, which fail
  as `its spindriftHarnessArguments export sets <setting> to a value that is
  not a string, so it cannot be checked.` For the network mode the last clause
  is `so its Runtime's network modes cannot be checked`;
- a harness that fails to evaluate, which fails with its own error and the
  context `while building the harness of Project '<name>'` in place of the
  reading context, followed by the same ways through.

A Consumer flake whose outputs or export throw gets the reading context. Name
errors come before any Consumer is read.

The reference must resolve to a commit, because the commit is the Pin and a
Project runs at no other. An input with no `rev` (a `path:` input, a tarball, or
a git tree with uncommitted changes, which has only a `dirtyRev`), or whose
`rev` is not a string, fails as
`Project '<name>' cannot be built: projects.<name>.flake is not a commit: ...`
with the same context and ways through. The message explains that the input is
not locked to a commit of the Consumer flake's repository and says to commit any
work and refer to the repository.
This check comes before anything else is read from the Consumer flake. A
repository on the same disk is accepted at a commit, for example as `git+file:`,
and its commit is the Pin. A disabled Project's reference is not checked.

A Project whose Runtime does not fit its Consumer flake fails the whole build
the same way, as `Project '<name>' cannot be built: <what>`, with the Runtime
fit ways through in place of the sentence above: `Ways through: give the
Project its own Runtime, change the Consumer flake and move its Pin, or disable
the Project.` The cases are:

- a network mode the Consumer flake sets that the Project's Runtime accepts
  but does not honour, which names the Project, the setting and the Runtime;
- a network mode the Consumer flake sets that is invalid under the Project's
  Runtime, which names the Project, the setting and the Runtime.

Only a network mode fails, because a Runtime that cannot deliver it would run
the Box with weaker isolation than the Consumer flake asked for. Any other
setting the Runtime does not honour does not fail the build: it is listed
instead (see [Consumer settings Katabatic
ignores](#consumer-settings-katabatic-ignores)). What a Runtime does not
honour is read from spindrift's own declaration (`lib.unhonouredSettings`, by
runner family), so Katabatic keeps no list of its own. See
[ADR 0008](adr/0008-a-setting-its-runtime-does-not-honour-is-recorded-not-refused.md).

On a Darwin `system` an enabled Project builds on `podman`, `docker` or
`rancher`, since `bwrap` runs only on Linux. A host `runtime` of `bwrap` fails
naming the setting and the Runtimes to declare instead. An enabled Project
whose `projects.<name>.runtime` is `bwrap` fails naming that setting, before
its Consumer flake is read. The ways through are to build the Configuration
for a Linux system or to disable the Project; a disabled Project is not
checked. Rancher's unset `runtimes.rancher.program` is refused on Darwin
too, and nixpkgs' `nerdctl` is Linux-only, so on a Mac it is the location of
Rancher Desktop's `nerdctl`, such as `/Users/<you>/.rd/bin/nerdctl`.

The Consumer flake is read at `legacyPackages.<system>` for the Darwin system,
so it must list that system (for example `aarch64-darwin`) in its flake-parts
`systems`.
spindrift builds the Box image for the Linux twin (`aarch64-darwin` becomes
`aarch64-linux`), so building a Box image on a Mac needs a Linux Nix builder,
for example nix-darwin's `linux-builder`. The builder-container fallback is
off (see [What building does](#what-building-does)), so the Linux builder is
the prerequisite.

### The starter template

`nix flake init -t github:jordansmall/katabatic` writes a Configuration flake
(`flake.nix`, from `templates.default`, path `nix/template`) whose only input
is `katabatic`. It calls `katabatic.lib.mkConfiguration` and exposes the build
as `packages.x86_64-linux.default`. It has `runtime = "bwrap"` filled in, with
one comment, which points at the [host prerequisites page](host-prerequisites.md).
Four blanks are the operator's to fill:
`pool.size = null`, `git.name = null`, `git.email = null` and the Project entry
`projects.my-project.flake = inputs.my-project`, whose input the operator adds
to `inputs`. There is no default Pool size, and the template says nothing about
the State root. Built as it stands, it fails naming `pool.size`, as a type
error, before anything else.

The template assumes nothing about where the flake lives or what it is called,
so it can sit in an infrastructure repository. On another host, change
`x86_64-linux` in both places it appears; on macOS also use a Runtime other
than `bwrap`, and have a Linux Nix builder (see the Darwin paragraph above).

### Disabled and failing Projects

Adding or removing a Project is an edit to the Configuration flake, applied
like any other change. A Project is its name, so one Consumer flake under two
names is two Projects. Enabled together they draw from one queue, so the build
fails unless one is disabled (see
[Projects on one queue](#projects-on-one-queue)).

`projects.<name>.enabled = false` is the way past a Project that does not
build. A disabled Project's Consumer flake is never read, so it is not
evaluated, built or checked; the result holds nothing under `projects/<name>`,
and the description lists it as `projects.<name> = { enabled = false; }` and
nothing else.

One failing Project fails the whole build, rather than being set aside, so
what is running always matches one lock file. The message names the Project and
the three ways through: fix the Consumer flake and move its Pin, put the Pin
back, or disable the Project. For a network mode its Runtime does not fit,
give the Project its own Runtime in place of putting the Pin back; on a Darwin
system, build for a Linux system instead. One Project's unsupported network
mode can therefore block an unrelated Project's change until the operator
takes one of them. See
[ADR 0004](adr/0004-one-failing-project-fails-the-whole-build.md).

A Project whose Consumer flake names spindrift's local backend as its Issue
Tracker (`issues.tracker = "local"`) or its Code Forge (`forge.backend =
"local"`) fails the build too. Katabatic runs no local backend, so Projects on
it are not supported. The message names the Project, says which of the two it
is, and says to run spindrift from a checkout instead, with the same three
ways through. A disabled Project is not checked.

Only Katabatic's own programs run unconfined on the host, so a Consumer
setting that would make the host run a program the Consumer named fails the
build too. The message names the Project and the setting, says Katabatic runs
only its own programs on the host, and gives the same three ways through. The
check covers the settings in Katabatic's pinned spindrift through which a
Consumer can name a program, command or hook the launcher or Connector host
would run outside a Box, the Nix build sandbox and the Connector sandbox:

- `infra.registryProxyRoutesFile`, because a registry route's `exec`
  credential helper lives in that file and a host file cannot be read during
  evaluation. It is refused whenever it names a file. An empty value turns
  the registry proxy off and builds.
- `forge.remoteURL` when it starts with `-` or `ext::`, because the host's git
  takes the URL as a bare argument and would read it as an option such as
  `--upload-pack` or as a command transport.
- `git.baseBranch` when it starts with `-`, because the launcher's freshness
  probe passes it to the host's `git fetch origin`, which would read it as an
  option.
- `nixBuilderImage` under an oci Runtime. It names a builder image for the
  host's podman, which Katabatic does not run (it forces `builderFallback`
  off), but a setting is never silently ignored. Under bwrap it is not refused
  but listed in `ignoredSettings` (see Consumer settings Katabatic ignores).
  `imageAttrName` names the Box image and is dropped.

These were looked at and are not refused:

- `nix.hostPrebuild` (bwrap) names a flake attribute the host's Nix builds.
  The build runs in the Nix build sandbox, and the program that runs it is
  Katabatic's `nix`. At run time the host's Nix also evaluates the Target
  repo's flake to find that attribute (`nix path-info --derivation`), which
  runs no Consumer-named program.
- `git.branchPrefix` reaches the host's git in Agent branch names, but the
  launcher refuses a branch name git would read as an option before it runs
  git.
- Connector backend modules and `driverRows` modules run in the Connector
  sandbox. The dev shell, prefetch and format and lint commands run inside the
  Box.
- Overlays, packages, extra closures, skills and prompts build the Box or go
  through Nix builds; the host's programs come from Katabatic's nixpkgs.
- The Daemon app settings (`daemonApp`, `daemonSelfApp`) are read only by
  spindrift's own Daemon, which Katabatic does not run.
- `ghTokenRefreshFile` is a file the launcher reads, never runs. Secret
  commands (`<NAME>_CMD` lines) are not Consumer flake settings.

Reading a Consumer flake's exported harness arguments runs nothing on the
host. The build reads the export in pure evaluation, so there is no
`builtins.exec` (it needs `allow-unsafe-native-code-during-evaluation`) and no
`getEnv`, and an import from a derivation would build only in the Nix build
sandbox.

### Projects on one queue

Two enabled Projects whose Issue Trackers are the same tracker and the same
scope take Issues from one queue when one's Issue route contains the other's.
A route is selectors that must all match, so the route with a subset of the
other's selectors contains it: identical routes do, and so does an empty route,
which is the whole scope. Scopes compare without regard to letter case, and
on the tracker's instance: a Jira site or a Forgejo instance, by its base URL.
The base URL compares without regard to the letter case of its scheme and
host, to trailing slashes, or to a port the scheme defaults to (`:443` for
`https`, `:80` for `http`); its path is case-sensitive. Such a
pair fails the whole build, and one failure names every clashing pair, so three
overlapping Projects are not found one build at a time. Each pair is named with
both Projects, both routes, the scope and the base URL (both
spellings when they differ), the tracker and its instance, and the
setting (`issues.route` in the Consumer flake). It asks
for a route the other's does not contain or a different scope, and gives the
ways through: fix the Consumer flake and move its Pin, put the Pin back, or
disable the Project. Routes that do not contain each other build, as do
different scopes or instances, and a disabled Project takes no part.

A Project entry cannot change its Consumer flake's Issue route or scope, so one
Consumer flake under two names, both enabled, fails here.

### Consumer settings Katabatic ignores

Some settings in a Consumer flake's export are the host's to decide, or belong
to spindrift programs Katabatic does not run. The build neither fails on them
nor changes what the host does: the Project still runs the host's (or its own
entry's) Runtime and the host's Pool size, and the settings still appear in
`settings`. The description's `ignoredSettings` for the Project lists each one
the Consumer flake set (non-null in the export), named by its path in the
exported harness arguments:

- `runtime`.
- `defaults.maxParallel` and `defaults.maxJobs`, because the Pool size is the
  host's.
- `defaults.continuousDispatch`, because Katabatic runs one Box per launcher
  start with `--continuous-dispatch=0`.
- `defaults.researchReservation`.
- Every `defaults.daemon*` key: the awake window and the Daemon's settings.
  For a Project on a Driver other than the export's default, `daemonApp` and
  `daemonSelfApp` are left out, because spindrift's flake module writes them
  itself and they are not the Consumer's.
- Every `defaults.butler*` key, with `notRun` true, because Katabatic runs no
  butler Chores. The others have `notRun` false. A Consumer's
  `defaults.security*` keys are not listed: Katabatic honours them through
  the launcher, which sweeps the sources the Consumer flake declares. At the
  Apply that brings this in, a Project starts sweeping only if its Consumer
  flake already declares sources.
- Every setting spindrift declares the Project's Runtime does not honour
  (the host's, or the Project's own), with `notRun` false, such as
  `extraClosures` on bwrap or `defaults.bwrapHostPrebuild` on an OCI Runtime.
  This is read from `lib.unhonouredSettings` for the Runtime's runner family, so Katabatic
  keeps no list of its own. A network mode the Runtime does not honour is not
  among them: it fails the build (see
  [The Configuration flake](#the-configuration-flake)). A name already listed
  above is listed once, as the host's entry. See
  [ADR 0008](adr/0008-a-setting-its-runtime-does-not-honour-is-recorded-not-refused.md).

Of spindrift's concurrency settings, only these keys are the host's:
`defaults.overlapGate` reaches the harness and is honoured, so it is not listed.
The prefixes cover a later spindrift's keys that are named with them. A Project
that sets none has `[]`, and a disabled Project has no list.

### What building does

For each Project, the builder reads the `spindriftHarnessArguments` export
under `legacyPackages.<system>` of its Consumer flake and takes the arguments
of the Driver the Project runs: the one `projects.<name>.driver` names, else
that export's default Driver. It builds the Project's harness with
spindrift's `mkHarness`:

- Katabatic's own spindrift and nixpkgs build every host program, so a
  Consumer's overlays and package set never reach one. The Consumer's nixpkgs
  builds only the Box.
- The Project's launcher is spindrift's own launcher program, with no
  Katabatic wrapper around it. Only Katabatic's program sets a launcher's
  search path (see [The environment](#the-environment)): it puts the program
  and helper programs declared for the Project's own Runtime ahead of
  Katabatic's own directories, in that order. It builds that search path from
  nothing and never passes on the host's `PATH`, so a `bwrap` the host happens
  to have is not the one that runs. By default these are `bwrap`, `pasta` and
  a `sh` from Katabatic's nixpkgs on bwrap, where the launcher's `pasta` runs
  `sh` by bare name, `podman` alone on podman and Katabatic's docker client
  alone on docker. On rancher there is no default (see
  [The Configuration flake](#the-configuration-flake)). Only the Runtimes an enabled Project
  runs on are read.
  Each program reaches the search path through a directory in Katabatic's build,
  `katabatic-program-<name>`, that holds only that program, so no other tool
  of its package comes with it. A Runtime's program is linked there as the
  bare name spindrift runs (`bwrap`, `podman`, `docker` or `nerdctl`) and the
  Nix program as `nix`, whatever the package's `meta.mainProgram`; a
  helper is linked under its own `meta.mainProgram`. A program given as a
  location on the host is linked the same way, to that location. The Nix
  program is not on the launcher's search path; only a Box build adds its
  directory at run time.
  This holds unless a `harness.env` in the launcher's working directory resets
  `PATH`: spindrift's wrapper sources it with every assignment exported. Do
  not run the launcher from a directory someone else controls, such as a
  Consumer checkout.
- The Runtime is the Configuration's: the Project's own `runtime`, else the
  host's. The Consumer's own choice is ignored.
- The harness revision is the Consumer's commit, so the launcher reports it
  from `--version`.
- The builder-container fallback is off. A bwrap Project whose Consumer sets
  a builder image builds, and lists `nixBuilderImage` in `ignoredSettings`,
  because bwrap does not honour it. An oci Project whose Consumer sets one
  fails the build, because Katabatic never starts that image and a setting is
  never silently ignored. The image attribute name, which names the Box
  image, is dropped.
- Box recipes are kept in the result but not built, so a Box that cannot build
  does not fail building the Configuration.

### The result

```
description.json
gitconfig
bin/katabatic
bin/katabatic-dashboard
projects/<name>/launcher
projects/<name>/box-recipes/<KEY>
```

`gitconfig` is a link to the git configuration every launcher gets as
`GIT_CONFIG_GLOBAL`: a `user` section holding exactly `git.name` and
`git.email`. It is written when the Configuration builds, never when a
launcher starts. `launcher` is a link to spindrift's own launcher program for
the Project, not a script of Katabatic's; only Katabatic's program sets a
launcher's search path.
Each `<KEY>` is a link to the `.drv` of one Box recipe the harness defines,
such as `AGENT_ENV_DRV`; the result's closure holds the `.drv` but not its
output.
`bin/katabatic` is a wrapper that runs Katabatic's program, built from
Katabatic's own nixpkgs, with this build's own `description.json`.
`bin/katabatic-dashboard` does the same for the Dashboard (see The Dashboard):
it runs `katabatic-dashboard` with this build's description first and forwards
the rest of its arguments.

`description.json` has these fields:

| Field                                | Value                                          |
| ------------------------------------ | ---------------------------------------------- |
| `host.pool.size`                     | the `pool.size` option                         |
| `host.dashboard.listenAddress`       | the `dashboard.listenAddress` option           |
| `host.dashboard.look`                | the `dashboard.look` option                    |
| `host.dashboard.actions.enable`      | the `dashboard.actions.enable` option          |
| `host.dashboard.actions.behindAuthenticatingProxy` | the `dashboard.actions.behindAuthenticatingProxy` option |
| `host.runtime`                       | the host's `runtime` option                    |
| `host.probe.*`                       | the `probe` options, in whole seconds          |
| `host.backingOff.*`                  | the `backingOff` options: `threshold` is a count, `firstWait` and `ceiling` are whole seconds |
| `host.lateMergeSweep.*`              | the `lateMergeSweep` options, in whole seconds |
| `host.boxBuild.*`                    | the `boxBuild` options: `concurrency` is a count, `timeLimit` is whole seconds |
| `host.runtimeCheck.timeLimit`        | the `runtimeCheck.timeLimit` option, in whole seconds |
| `host.logRemoval.*`                  | the `logRemoval` options: `enable` is a bool, `days` is a count of days |
| `host.eventsRemoval.*`               | the `eventsRemoval` options, as for `logRemoval` |
| `host.childrenRemoval.*`             | the `childrenRemoval` options, as for `logRemoval` |
| `host.checkInterval`                 | the `checkInterval` option, in whole seconds   |
| `host.awakeWindow`                   | the `awakeWindow` option, a list of `{ start, end, days }` with `start` and `end` as `HH:MM` strings and `days` a list of weekday names or `null`; always present, `[]` when none |
| `host.timeZone`                      | the `timeZone` option; always present, `null` when unset |
| `host.timeZoneFile`                  | the path of the TZif file for `timeZone` in nixpkgs' `tzdata`, `<tzdata>/share/zoneinfo/<timeZone>`; absent when `timeZone` is `null`. The file is not known to exist until `tzdata` is built, so the program reports a missing or unreadable one (see Running a build) |
| `host.appliedBuild.checkInterval`    | the `appliedBuild.checkInterval` option, in whole seconds |
| `host.appliedBuild.applyWait`        | the `appliedBuild.applyWait` option, in whole seconds |
| `host.requests.maxAge`               | the `requests.maxAge` option, in whole seconds |
| `host.pause.longest`                 | the `pause.longest` option, in whole seconds |
| `host.child.*`                       | the `child` options, in whole seconds |
| `host.gitConfig`                     | the store path of the git configuration the result's `gitconfig` links to |
| `host.nixProgram`                    | the `nixProgram` option's entry, in a directory that holds `nix` only |
| `host.programLocations`              | the Nix program's search-path entry mapped to the location the operator gave, when it is given as a location; `{}` when it is a package |
| `spindriftVersion`                   | the version of Katabatic's pinned spindrift    |
| `katabatic`                          | the store path of the program itself, not the result's wrapper |
| `host.secretsFile`                   | the `secretsFile` option; absent when it is `null` |
| `host.secretCommandPrograms`         | the `secretCommandPrograms` option's directories, in order: each package's `bin` directory, or the directory holding one linked program for a location; always present, `[]` when none |
| `host.extraVars`                     | the `extraVars` option, a map of name to value; always present, `{}` when none |
| `revision`                           | the `revision` option; absent when it is `null` |
| `projects.<name>.enabled`            | `true`, or `false` for a disabled Project, whose entry holds nothing else |
| `projects.<name>.pin`                | the Consumer flake's commit                    |
| `projects.<name>.driver`             | the Driver the Project runs: the one named by the `driver` option, else the Consumer flake's default Driver |
| `projects.<name>.runtime`            | the Project's own `runtime` option, else the host's |
| `projects.<name>.runtimeProgram`     | the entry of the directory of the program declared for the Project's own Runtime, which Katabatic's program puts on a launcher's `PATH` |
| `projects.<name>.helperPrograms`     | the entries of that Runtime's helper programs' directories it puts there, in order (`pasta`, `sh` by default on bwrap; none on the others) |
| `projects.<name>.programLocations`   | each search-path entry of that Runtime's program or a helper given as a location, mapped to the location the operator gave; `{}` when none |
| `projects.<name>.secretsFile`        | the Project's `secretsFile` option, as its location only, never its contents; absent when it is `null` |
| `projects.<name>.weight`             | the Project's `weight` option, a positive integer |
| `projects.<name>.cap`                | the Project's `cap` option; always present on an enabled Project, `null` for no Cap |
| `projects.<name>.modelAccount`       | the Project's `modelAccount` label; always present on an enabled Project, `null` for the host's one Model account |
| `projects.<name>.probeIdleCeiling`   | the Project's `probe.idleCeiling` option, in whole seconds; always present on an enabled Project, `null` when it uses the host's |
| `projects.<name>.awakeWindow`        | the Project's `awakeWindow` option, in the same shape as `host.awakeWindow`; `[]` when none |
| `projects.<name>.launcher`           | the store path of spindrift's own launcher program, `<harness spindrift>/bin/spindrift`; only Katabatic's program sets its search path |
| `projects.<name>.spindriftVersion`   | the same version as the top-level field: the spindrift that built the Project's harness, which is Katabatic's |
| `projects.<name>.consumerSpindriftVersion` | the `spindriftVersion` of the Consumer flake's export, which is in Katabatic's series and may be newer than the field above |
| `projects.<name>.settings`           | the harness's resolved settings, read from its own run input rather than derived again; secret-marked settings are withheld |
| `projects.<name>.ignoredSettings`    | on an enabled Project, the Consumer settings Katabatic ignores that its Consumer flake set, a list sorted by `setting` of `{ setting, notRun }`, `[]` when none; see Consumer settings Katabatic ignores |
| `projects.<name>.issueTracker`       | `name`, the tracker the harness uses; `scope`, its Tracker scope, derived with spindrift's own rule; `route`, the harness's Issue route |
| `projects.<name>.hasPullRequests`    | whether the Project's Code Forge has pull requests: spindrift's `outboxRelayCapable` for the forge the harness uses (a Connector forge gets what spindrift gives it); a Project without them never has a recover Child started |
| `projects.<name>.requiresCgroupDelegation` | on an enabled Project, whether its Runtime check requires cgroup v2 delegation: true when the Runtime is bwrap and the resolved `MEMORY_LIMIT` (`infra.limits.memory`) or `PIDS_LIMIT` (`infra.limits.pids`) is non-empty and differs from spindrift's default (`5g` and `2048` at the pin). spindrift always resolves both defaults into a Project's settings, so only a limit the operator set can require it, and `""` disables a limit rather than setting one; the comparison is on the value as written, so a value of the same size spelled differently (for example `5G` or `5120m`) counts as one the operator set |
| `projects.<name>.credentials`        | the Project's credential rules, each `{ "anyOf": [names] }`, unique: one rule per required credential of the Driver the Project runs (see below) with its alternatives kept together, and one one-name rule for the credential of the backend row (first-party or Connector) the harness uses as its Issue Tracker and for the one it uses as its Code Forge |
| `projects.<name>.optionalCredentials` | the Project's optional credential names, unique: each of its Driver's env files and merges, and the names of each Driver rule no model tier uses. A name here is passed when a Secrets file supplies it and never Holds the Project when none does; one also in a `credentials` rule stays required |

`credentials` come from spindrift's `lib.credentialNames` over the exported
harness arguments, so a Driver or tracker the Consumer's own Connector
declares is included. If that call throws, for example for an unknown Driver,
the Project fails to build with the same context and ways through as any
other Consumer failure. Any one alternative meets a rule. A backend the
harness knows but uses as neither its Issue Tracker nor its Code Forge
(`settings.ISSUE_TRACKER`, `settings.CODE_FORGE`) needs nothing, so a GitHub
Project is not asked for a Forgejo credential.

A Driver rule with a `modelPrefix` is required only when one of the Project's
model tiers starts with that prefix. The tiers are `MODEL`, `REVIEW_MODEL`,
`WORKER_MODEL`, `SCOUT_MODEL` and `FILER_MODEL`, read from the Project's
resolved `settings`; spindrift exports no such list, so Katabatic keeps these
five names itself, in `nix/configuration/model-tiers.nix`; the
`model-tier-keys-match-spindrift` check fails the build when they differ from
the pinned spindrift's driver-valued `MODEL` and `*_MODEL` settings. An unset
tier (`""`) matches no prefix. A rule no tier uses contributes its names to
`optionalCredentials` instead, since a tier baked into the image may still
select that Provider. A rule with no prefix is always required, and changing
a tier changes the required rules at the next Apply. A pi Project whose tiers
all use `anthropic/` needs only `ANTHROPIC_API_KEY` of its Driver's keys.

The description is internal to Katabatic. It carries no version marker,
because the program that reads it is built in the same result, and it is not a
Published surface.

### The description reader

`katabatic --description <path>` on its own reads the `description.json` at
`<path>`. It exits 0 when it can read it, printing nothing; it evaluates no Nix,
starts no process and never touches the State root or what is Applied. With no
arguments, or with arguments that match no command, it prints this usage to
standard error and exits 2. `--state-root` with no command is such a usage
error.

```
usage: katabatic --description <path>
       katabatic --description <path> run [--state-root <dir>]
       katabatic --description <path> check --state-root <dir>
       katabatic --description <path> disk [--json] --state-root <dir>
       katabatic --description <path> takes-up-children
       katabatic status [--json] --state-root <dir>
       katabatic check-now <project> --state-root <dir>
       katabatic try-again <project> --state-root <dir>
       katabatic abort <child> --state-root <dir>
       katabatic pause <project> [<length>] --state-root <dir>
       katabatic resume <project> --state-root <dir>
       katabatic stats <project> --state-root <dir>
       katabatic compare [<old-build>] <new-build> [--json]
       katabatic apply <build> [--state-root <dir>]
```

When it cannot read the description it exits 1 with

```
katabatic: cannot read the description of the build at <dir>: <why>
```

where `<dir>` is the directory holding the file. The reader refuses a file
that is missing or not valid JSON, an unknown field at any level, a missing
field at any level other than the optional ones, and a value of the wrong type.
The optional ones are `revision`, `host.secretsFile`, `host.timeZoneFile`,
`host.dashboard.look`, a Project's `secretsFile` and a span's `days`. `cap`,
`modelAccount`, `probeIdleCeiling` and `host.timeZone` may be `null` but not
missing. A Project entry that lacks `hasPullRequests`, or holds it as anything
but a boolean, is refused naming the Project. A Project
entry of `{ "enabled": false }` is accepted, and any other field on a disabled
entry is refused; the Project is left out of what the program schedules, but
its name is kept, in name order, in the Description's `disabled`, for the
status file. It also refuses what starting a
launcher would refuse later: a Project name that is not a single safe path
component, a `launcher` that is not an absolute path, a `katabatic`,
`runtimeProgram` or `helperPrograms` entry that is not an absolute path to a
file in a directory without `:`, a `host.nixProgram` that is not an absolute
path (the same rule as the Runtime program), a credential name that is empty,
malformed or shadows the base, a credential rule with no alternatives, a
`host.extraVars` name that is empty,
malformed or shadows the base, a `host.extraVars` value containing NUL, a
`host.secretCommandPrograms` entry that is not an absolute path or is not
valid UTF-8 or contains `:`, and a `host.secretsFile`, Project `secretsFile`
or `host.gitConfig` that is not an absolute path, and a `programLocations`
location that is not an absolute path or whose key is no search-path entry of
its own section. The reader hands out the host Secrets file and the Nix program
(`nix_program`) as paths, the Nix program's location (`nix_program_location`),
each Project's `program_locations`, the host's extra variables, which every
launcher start is given, each Project's own Secrets file location, which
that Project's launcher start is given, each Project's ignored settings
(`ignored_settings`, a list of `IgnoredSetting { setting, not_run }`), the
host timings as plain values, the durations as `Duration`s and the Backing off
threshold and Box build concurrency as counts. It also hands out the host's
Awake window (`awake_window`, a list of `Span { start, end, days }`) and time
zone (`time_zone`, an optional string, not checked against any database) and its
`time_zone_file` (an optional path), and each
Project's `weight`, `cap` (`None` for no Cap), `model_acct` (`None` for the
host's one Model account), `probe_idle_ceiling` (an optional `Duration`) and
`awake_window`. A `Span`'s `start` and `end` are a `TimeOfDay { hour, minute }`
and its `days` an optional list of `Weekday`s, `None` for every day. The reader
refuses a time of day that is not `HH:MM` with two digits each, `00:00` to
`23:59`, and a day that is not `mon` to `sun`. It does not check that a window
has a `time_zone` or that a Project's idle ceiling is no shorter than the
host's; the builder has done both.

### Running a build

`katabatic --description <path> run [--state-root <dir>]` chooses the State
root, finds what is Applied there (see below), reads the description as above,
then runs the build until it is asked to stop. The result's `bin/katabatic`
forwards its arguments, so `bin/katabatic run [--state-root <dir>]` runs it.
Its `apply`, `status`, `check-now`, `try-again`, `abort`, `pause`, `resume`,
`stats` and `compare` forms work as the bare program's do, and none of them
reads the build's description (one that needs a description reads that of the
build Applied at the State root):
`<build>/bin/katabatic apply <build> [--state-root <dir>]`,
`<build>/bin/katabatic status [--json] --state-root <dir>`, and
`<state root>/applied/bin/katabatic status --state-root <state root>`. The
program skips a leading `--description <path>` before these forms.
`src/program.rs` is the edge around the scheduling core.

- Before it writes anything, it takes the State root lock (see below). A
  second Katabatic on the same State root exits 1 and writes nothing.
- The edge builds the core's `Config` from the description: the Pool size, the
  probe base interval, `probe.idleCeiling` as the idle ceiling,
  `child.turnBound` as the turn bound and each Project's enabled flag. A
  Project's own idle ceiling is its `probe.idleCeiling`, `None` when it sets
  none.
- It probes with `probe.timeLimit`. It starts every Child with no time limit
  (no setting bounds a Child's whole run) and `child.abortWait` as the abort
  wait.
- Each event it gives the core carries the time since the program started. It
  fires the timers the core sets.
- Each core record and edge report is an event: a row in the Events database
  (see [The Events database](#the-events-database)) and one line on stdout.
  Each line is recorded in the database, then written to stdout, by a thread of its
  own that writes in the order the events happened: a database that is locked
  or slow delays the lines, never what the program does. A database that cannot be written holds
  its events in a queue (see [The Events database](#the-events-database)),
  which the program tries once more before it replaces itself or stops. The
  state root is made absolute when the program starts, so the location does not
  depend on the working directory. A state root that cannot be made absolute
  stops the program with a `katabatic: ...` line and exit code 1.
- Before the lock, it reads the TZif file the description names as
  `host.timeZoneFile` into the core's zone, and uses UTC when it names none.
  A file that cannot be read or is not a TZif file of version 2 or later
  stops the start with `katabatic: cannot read the time zone file <path>:
  <reason>`, exit code 1, and nothing taken or written. The host's
  `awakeWindow` and each Project's reach the core as given.
- A failed write is reported on stderr as `katabatic: cannot write the Events
  database: ...` or `katabatic: cannot write to stdout: ...`, once until that
  target next takes a line (for the database, until a write next succeeds, a
  retry of the queue counting as one), and the program goes on.
- A line is one JSON object, with keys in this order: `schema`, `id`, `at`,
  `event`, then the event's fields. `id` is the event's identity: a UUIDv7 in
  canonical lower-case text, unique per event. Identities increase in write
  order, so sorting by `id` is write order; it does not depend on the clock.
  Across a Handoff it holds only if the new program can open the Events
  database, which its identities carry on from; if it can't, they come from
  the clock alone. `schema` is the event's
  own plain integer marker, currently `1` (not spindrift's `series`). It is
  bumped only when an event or field is renamed or removed, changes type or
  changes meaning, never for an addition. `at` is the time in UTC as RFC 3339
  to the second, such as `2026-01-02T03:04:05Z`. `event` is the name below.
  Field names are camelCase.
- An optional field that is absent is omitted, never `null`. A reader ignores
  fields it does not know and events it does not know.
- Every event about a Project, Slot or Child carries `project`; those about a
  Slot or Child carry `slot`, and those about a Child carry `child`, its
  number, and `childId`, its identity. `child` is a display label that
  starts again at 0 when Katabatic starts afresh; nothing pairs events by
  it. `childId` is a UUIDv7 in canonical lower-case text that never repeats
  on this host and sorts by when the Child started. A Child keeps it across
  a Handoff, and one taken up from a record an earlier build wrote without
  one gets one then. Paths are absolute. A value from a launcher or the
  file system (`why`, `message`, `class`, `error`) is clipped to 4096 bytes
  and escaped; JSON escaping keeps every event on one
  line. No credential value is written: a Hold names variables, files and
  line numbers only.
- `katabatic: ...` lines on stderr are not events.
- Each event is written once, when it happens. The probe events write a
  change, per Project, not every probe: see the note on them below.

| Event | Fields | When |
| ----- | ------ | ---- |
| `child-started` | `project`, `slot`, `child`, `childId`?, `kind` (`research`, `work`, `recover`, `security`), `childLog`, `pin`, `spindriftVersion`, `configurationRevision`?, `modelAccount`? | a Child is started; `childLog` is the Child log and `pin` the Pin it runs; `modelAccount` is the name of its Model account, absent for the host's own |
| `child-adopted` | `project`, `slot`, `child`, `childId`, `kind`, `childLog`, `pin`, `spindriftVersion`, `configurationRevision`?, `modelAccount`?, `issue`?, `startedAt` | a Child running across the upgrading Apply was recorded by a build that gave it no identity; the new build gives it one and takes it up; its `child-started` carried no `childId` and so made no row, so this carries what its record holds, with `startedAt` the time the Child started; a Child handed across with an identity needs no such event |
| `child-not-started` | `project`, `slot`, `child`, `childId`?, `kind`, `why` (`held`, `launch-failed`), `error`? | a Child was not started: its Project was Held for credentials, or the launcher could not be run, when `error` is the io error |
| `child-claimed` | `project`, `slot`, `child`, `childId`?, `issue`?, `source`?, `recordId`? | a Child claimed an issue, or, for a `security` Child, a Security source: `source` is sent in place of `issue` |
| `image-build-started` | `project`, `slot`, `child`, `childId`? | a Child began building its own Box image, as it reported; not the Box build Errand Katabatic runs for a Project (`box-built`), and it names no issue, as it comes before any claim |
| `image-build-finished` | `project`, `slot`, `child`, `childId`? | a Child's own Box image build ended, as it reported; whether it succeeded is not recorded |
| `box-started` | `project`, `slot`, `child`, `childId`?, `issue`?, `source`?, `phase`?, `passLog`? | a Child started a Box of its claimed issue, the first one included; `passLog` is that Box's Pass log |
| `waiting-out-a-limit` | `project`, `slot`, `child`, `childId`?, `issue`?, `source`?, `reset`? | a Child began Waiting out a limit; `reset` is what it reported as the limit's reset, written as given and unchecked, when it reported one; a wait before the Child has claimed is not reported, nor is its end |
| `waiting-out-a-limit-ended` | `project`, `slot`, `child`, `childId`?, `issue`?, `source`?, `reset`? | a Child stopped Waiting out a limit; `reset` is the one it reported when that wait began, when it reported one; a Child handed across a replacement carries no reset, so its stopped event has none |
| `waiting-on-ci` | `project`, `slot`, `child`, `childId`?, `issue`, `prUrl`, `runUrl`? | a Child reported waiting on CI for its pull request; `runUrl` is the CI run it reported, when it reported one. Every report is its own event: one when the wait begins and another each time the run first appears or changes. A report from a Child that has not claimed, or that names an issue other than its claim, is not recorded |
| `recover-outcome` | `project`, `issue`, `outcome` (`landed`, `released`, `parked`) | a recover Child settled its issue; written right after that Child's `child-ended` |
| `child-ended` | `project`, `slot`, `child`, `childId`?, `issue`?, `source`?, `exit` (`exited`, `timed-out`), `code`?, `signal`?, `reason`?, `timeLimitSeconds`?, `outcome`?, `recover`?, `note`?, `why`?, `settleReason`?, `prUrl`?, `childLog`, `passLogs`, `stoppedOnRequest` | a Child ended, also while the program is stopping |
| `pr-merged` | `project`, `slot`?, `child`?, `childId`?, `issue`, `prUrl`?, `late` | a pull request of `issue` merged. From a Child's settled record whose reason is `merged`, written when that record arrives, before the Child's `child-ended`, with `late` false and the Child's `slot`, `child`, `childId` and `prUrl`; or from a sweep's late merge, beside each `late-merge-recorded`, with `late` true and no `slot`, `child`, `childId` or `prUrl` |
| `report-line-undecodable` | `project`, `slot`, `child`, `childId`?, `line` | a Child's report line could not be decoded; `line` is clipped |
| `turn-expired` | `project`, `slot`, `child`, `childId`? | a Child's turn bound expired |
| `leftover-child-gone` | `project`, `slot`, `child`, `childId`?, `childLog`, `issue`?, `source`? | at start, a Child an earlier Katabatic left a record of had already gone (a `security` Child that claimed carries `source` in place of `issue`); its record is removed; `childLog` is the Child log of that Child, the same path its `child-started` named |
| `leftover-child-asked-to-stop` | `project`, `slot`, `child`, `childId`?, `childLog`, `issue`?, `source`? | at start, a Child an earlier Katabatic left running was asked to drain and then abort (`source` in place of `issue` for a `security` Child that claimed); nothing is started until it exits or the abort wait passes; one still alive then is counted as running until it is gone; `childLog` is the Child log of that Child, the same path its `child-started` named |
| `leftover-child-ended` | `project`, `slot`, `child`, `childId`?, `childLog`, `issue`?, `source`? | such a Child is gone (`source` in place of `issue` for a `security` Child that claimed): it exited during the wait, or, held as a leftover, its launcher was found gone, also while the program stops; its record is removed; `childLog` is the Child log of that Child, the same path its `child-started` named |
| `held` | `project`, `cause` (`credentials`), `need`, `files` | a Project is Held for credentials |
| `held` | `project`, `cause` (`foreign-claim`), `issues`, `history`, `stampedAt`? | a Project is Held for a Foreign claim |
| `held` | `project`, `cause` (`box`) | a Project is Held for its Box; internal until the Published surfaces spec |
| `held` | `project`, `cause` (`runtime`), `reason` | a Project is Held for its Runtime; `reason` is the failed check's words, on one line |
| `model-account-limited` | `account`? | a Child began Waiting out a limit of this Model account, which had none waiting before; `account` is the name the description gives, absent for the host's own; every Project on it is Held, and the status lists the cause `model-account` |
| `model-account-released` | `account`? | the last Child waiting out a limit of this Model account stopped waiting or ended; its Projects are no longer Held for it |
| `project-asleep` | `project` | a Project left its window or the host's, or was enabled outside them, and starts nothing until `project-awake`; its running Children go on. It is not a Hold, and the status shows `asleep` |
| `project-awake` | `project` | a Project asleep is inside its window and the host's again; its first probe is placed within one base interval and a sweep is asked for at once |
| `hold-ended` | `project`, `cause` (`credentials`, `foreign-claim`, `box`, `runtime`), `issues`?, `output`?, `reason`? | a Hold ended; `issues` is sent for a Foreign claim only, `output` for a Box only, `reason` for a Runtime only (that of the Hold that ended) |
| `box-built` | `project`, `result` (`passed`, `failed`, `timed-out`), `output`, `seconds` (whole seconds the build ran; `0` if it could not be started) | a Box build ended, or could not be started (`failed`, empty `output`), and it is news: the Project's first since Katabatic started or the Project was enabled, any failed or timed-out one, or the first pass after a failure; a routine passing rebuild writes none; internal until the Published surfaces spec |
| `foreign-claims-changed` | `project`, `issues` | the Foreign claims changed while the Project stays Held for them |
| `external-blockers-changed` | `project`, `issues` | the Project's External blockers differ from the last reading's; no earlier reading counts as empty |
| `pool-resized` | `from`, `to` | the Pool size changed |
| `backing-off` | `project` | a Project started Backing off; not written again while it stays so |
| `backing-off-ended` | `project` | a Project stopped Backing off, also for each one a new configuration ended |
| `demand-changed` | `project`, `research`, `work`, `recover`, `security`? (left out when `0`) | a probe read counts that differ per kind from the last reading's, or the first reading since the program started |
| `probe-failed` | `project`, `cause` (`exited`, `timed-out`, `undecodable`), `code`?, `signal`?, `class`?, `message`?, `timeLimitSeconds`?, `output`? | a probe got no answer when none failed since the last answer, or as the first probe since the program started; `output` is the file that kept what it printed |
| `probe-rate-limited` | `project`, `reset`? (RFC 3339), `output` | a probe was refused for the rate limit after something other than a refusal; `reset` is when it lifts |
| `probe-recovered` | `project` | a probe answered after a failure, whatever came between |
| `sweep-failed` | `project`, `output`? | a sweep failed when none failed since the last success, or as the first sweep since the program started; `output` is the file that kept what it printed, omitted when nothing ran (missing credentials, or a launcher that would not start) |
| `sweep-recovered` | `project` | a sweep succeeded after a failure |
| `late-merge-recorded` | `project`, `issue` | a sweep reported a late merge of `issue`; one for each issue, every time a sweep reports them, on a success or a failure |
| `request-accepted` | `request`, `kind` (`check-now`, `try-again`, `abort`), `target`, `origin` (`{"via": "cli", "user": <the Unix user>}`, or `{"via": "dashboard"}`) | a Request was taken up: for `check-now` its probe is, or is now, under way (see A check now), for `try-again` the Trial Child may start now, or is already running (see A try again), and for `abort` its Child is being aborted (see An abort); `request` is the Request's id, not the line's `id`, and `target` is the Project's name or, for an abort, the Child's identity |
| `request-refused` | `request`, `kind`, `target`, `origin`, `reason` (`no-such-project`, `disabled`, `asleep`, `paused`, `rate-limited` for `check-now` only, `not-backing-off` for `try-again` only, `no-such-child` for `abort` only, `stale`, `unreadable`) | a Request was turned away; the other fields are as for `request-accepted`, except that for `unreadable` the file could not be read as a Request, so `request` is the file's name without `.json` and there is no `kind`, `target` or `origin` (see Requests) |
| `trial-brought-forward` | `project`, `request` | a `try-again` Request ended a Project's Backing-off wait early; written right after that Request's `request-accepted`, and not for a Request accepted with a Trial Child already running or the wait already ended. It tells a Trial Child started by hand from one started by the wait |
| `paused` | `project`, `made`? (RFC 3339), `origin`?, `ends` (RFC 3339) | a running Katabatic first saw the Project's pause file, or saw its end replaced (pausing again writes another with the new end); `made` and `origin` are as in the file, and absent when the file could be read only for its end. None is written at a start for a pause already in force (see Paused Projects) |
| `resumed` | `project` | the Project's pause file went away before its end (see The pause and resume commands); Katabatic only sees the file go, so the event does not say who resumed |
| `pause-expired` | `project`, `ends` (RFC 3339) | a pause reached its end and Katabatic removed its file; `ends` is the pause's own end, so for a pause found already ended when Katabatic started it is earlier than the event's time |
| `stopping` | none | the first request to stop |
| `began-waiting-to-replace-itself` | `running`, `applied` | the Applied-build link names a build other than the running one; both are build directories. Written once; from then on nothing of the running build is started (see The Applied build) |
| `replacement-cancelled` | `running`, `applied` | after `began-waiting-to-replace-itself`, the replacement is off: the link names the running build again, and Children start again; or a stop request came, and `stopping` follows. `applied` is the build the program had been waiting for |
| `replacement-failed` | `running`, `applied`, `why` | the program of the build the link names could not be started: the program carries on as itself and Children start again. Written once; it tries again only when the link next moves, never on an interval. `why` is the error |
| `replaced` | `old`, `new`, `children` | a program started with a Handoff: build `old` replaced itself with `new`, in the same process. `children` is how many Children the new program took up |
| `events-lost` | `count`, `from`, `to` | the first successful database write after the queue dropped its oldest entries during an outage; `count` is how many events were dropped, `from` and `to` the `at` of the first and last of them, so the history lacks exactly that span |

- `?` marks an optional field. `slot`, `child`, `children` and `count` are
  numbers; `issue` is the issue's id as text. A Child Katabatic starts always
  has a `childId`: when none can be minted for it, it is not started. It is
  absent only on a Child taken up from an earlier build's record that had no
  identity, when none could be minted for it.
- On `child-ended`, `issue` is present only when the Child claimed one and
  `reason` only when it exited with a code and made no claim (`nothing-to-do`,
  `nothing-claimed`, `none-dispatchable`, `box-absent`, `config-invalid`,
  `stopped-on-request` or `failed`). `outcome` (`complete`, `failed`,
  `ambiguous`, `recoverable`) and `note` (`budget-exhausted`,
  `limit-give-up`) come from the Child's settled record, `prUrl` from it
  too. `recover` (`landed`, `released`, `parked`) is present when that
  record carries a recognised recover outcome, which a recover Child's
  settle does. `why` is that record's note text, present when
  the note is not empty, with or without a `note`. `settleReason` is the
  settled record's reason, escaped and clipped like `why`, and absent when the
  launcher sent none. `passLogs` lists every Pass log in order and is present,
  empty if there is none; `stoppedOnRequest` is true when the launcher was still
  running when the abort reached it.
- On `pr-merged` from a Child, only the settle reason `merged` writes one,
  once per Child. Any other reason, such as `manual`, `merge-guard-hit` or
  `auto-merge-enqueued`, writes none, and neither does a settled record with
  no reason, from a launcher older than the reason. `child-ended` is the same
  either way.
- On `held` for credentials, `need` has one entry per unmet rule, itself the
  list of variable names of which any one meets it; an optional name never
  appears. `files` has one entry per unusable Secrets file: `path` and
  `problem` (`absent`, `unreadable`, `readable-by-other`, `malformed`,
  `command-failed`, `command-empty`, `command-timed-out`), and `line` for a
  malformed file or a command's.
- On `held` for a Foreign claim, `issues` lists each as `{kind, issue}`.
  `history` is `already-in-progress` or `not-katabatic` (the core's
  `AlreadyInProgress` and `Other`), and `stampedAt` is the state directory's
  stamp when there is one.
- On `external-blockers-changed`, `issues` lists every work issue the latest
  reading holds on an External blocker as `{issue, blocker, project?, state,
  error?}`, so an empty list means none is held any more. `issues` is
  sorted by issue then blocker as text (so `10` comes before `7`), so a reading
  listing the same set in another order writes nothing.
  `issue` and `blocker` are the launcher's words, escaped and clipped like
  `error`, and `state` is `open` or `unreadable`; `error` is the launcher's
  lookup error, sent only for an unreadable blocker. `project` names the one
  other enabled Project on the holder's Issue Tracker whose scope the reference
  points at (`owner/repo#N` is scope `owner/repo`; `#N` or a bare number is the
  holder's own scope; a Jira key `KEY-N` is scope `KEY`; any other form names
  no Project; scopes compare without letter case) and whose Issue route is
  empty, the whole scope. A reference carries no labels, so a Project with a
  narrower route is never named, nor is the holder. It is omitted when no such Project or several exist, and for a
  host-qualified reference. A disabled Project is never named, since the
  configuration keeps it by name alone.
- On `probe-failed`, `class` and `message` are present only when the probe
  exited and its output held a record with an `error`; they are the launcher's
  words, clipped to 4096 bytes. A probe that left no such record has neither.
- Probe events: per Project the program keeps the last reading's counts,
  whether a failure has gone unanswered, and whether the last probe was
  refused. `demand-changed` is written when the counts differ from the last
  reading's, and for the first reading after the program starts.
  `probe-failed` is written when a probe fails and no failure has been
  written since the last answer, or as the first probe; a failure that
  follows a failure writes nothing, but its `output` file is still kept. A
  refusal neither starts nor ends a failing period. `probe-rate-limited` is
  written when a refusal follows anything but a refusal; a repeated refusal
  writes nothing and keeps its file. The first answer after a `probe-failed`
  writes `probe-recovered`, whatever came between. That one probe then also
  writes `demand-changed`, after `probe-recovered`, when its counts differ
  from the last reading's or it is the first reading since start. A `Held`
  reading changes none of this.
- Sweep events: per Project the program keeps whether the last sweep failed.
  `sweep-failed` is written when a sweep fails and the last one did not, or as
  the first sweep; a failure that follows a failure writes nothing, but its
  `output` file is still kept. The first success after a failure writes
  `sweep-recovered`. A sweep that went as the last one did writes neither.
  `late-merge-recorded` is written for each issue a sweep reported, before
  that sweep's `sweep-failed` or `sweep-recovered`, each just after a
  `pr-merged` with `late` true for the same issue.
- `box-started` is written for each Box: the first at the claim, from the
  Claimed message, and later ones as the Child reports them.
- Other failures go to stderr as `katabatic: ...` lines; a failed probe is a
  `probe-failed` event, unless the last probe failed too.
- A Child's `Started` and `Claimed` become the core's `ChildStarted` and
  `ChildClaimed`, and its `Ended` becomes `ChildEndReported`, then
  `ChildEnded`. A start refused for credentials becomes `CredentialsMissing`,
  then `ChildNotStarted`; an io error starting a Child becomes
  `ChildEndReported`, then `ChildNotStarted`.
- A Counts reading becomes `ProbeAnswered`, on which the core ends a Hold for
  credentials, then `Reading`. The `Reading` carries the probe's start as
  `seen`, so a claim made while the probe ran is not counted as seen by it.
  Both are stamped with the time the edge handles them, so the turn bound and
  the next probe run from then. A probe refused for credentials becomes
  `CredentialsMissing`, which Holds the Project. The recover count goes to the
  core with the others.
- A probe that fails or is refused for the rate limit becomes the core's
  `ProbeFailed`, and the core times the next probe. A probe whose launcher
  cannot be started sends no reading, so the edge asks again after one probe
  base interval.

#### The Events database

Every event is recorded in `<state root>/katabatic.db`, one SQLite
database per host, beside the status file and the lock. It is opened by the
first write that can open it, in WAL mode so a reader never blocks the writer,
with a busy timeout of 5 seconds and incremental auto-vacuum. Its descriptors
are close-on-exec, so none survives a Handoff.

- Katabatic does not write, read, import or remove the Events files an
  earlier build left, `<state root>/events/<YYYY-MM-DD>.jsonl`. `katabatic
  disk` measures them. Each is JSON lines, one event per line, so `jq -c .
  <state root>/events/*.jsonl` reads them. A build from before the Events
  database, when Apply goes back to it, records events as files and not in
  the database, which leaves a gap in it.
- The published surface is the views `events_v1`, `children_v1` and
  `children_v2`, and a reader uses nothing else. The columns of `events_v1`
  are:

  | Column | Meaning |
  | ------ | ------- |
  | `id` | the event's identity, a UUIDv7 in canonical lower-case text; `ORDER BY id` is write order, whatever the clock did, across a Handoff too, unless the table holds an id at the very end of the UUIDv7 range (only bad content can), after which new ids restart from the clock |
  | `at` | the event's time, the same UTC RFC 3339 text as the event's `at` |
  | `kind` | the event's name, its `event` |
  | `project`, `slot`, `child` | as in the event, null when the event has none |
  | `child_id` | the event's `childId`, null when the event has none |
  | `event` | the JSON object, exactly as printed on stdout |

- `children_v1` gives one row per Child, kept up to date by the events. It is
  filled from events written after the upgrade only: a Child seen before it
  has no row, or a partial one from its later events. Its columns are:

  | Column | Meaning |
  | ------ | ------- |
  | `id` | the Child's identity, its `childId`; `ORDER BY id` is start order and `ORDER BY ended_at, id` is finish order |
  | `number` | the display number, as `child` in events |
  | `project`, `kind`, `slot`, `model_account` | as started; `model_account` is null for the host's own |
  | `pin`, `spindrift_version`, `configuration_revision` | as started |
  | `state` | `running`, `ended` or `not-started` |
  | `not_started_why`, `not_started_error` | for `not-started` only |
  | `started_at`, `claimed_at`, `ended_at`, `seconds` | RFC 3339 text; `seconds` is derived from start and end, in whole seconds, and null until the row has both `started_at` and `ended_at` |
  | `issue`, `record_id` | from its claim |
  | `exit`, `code`, `signal`, `reason`, `time_limit_seconds`, `stopped_on_request` | how it ended; `stopped_on_request` is 0 or 1 |
  | `outcome`, `note`, `why`, `recover` | its settled result |
  | `pr_url` | its pull request: the one its end gave, or a named `pr-merged` that made its row; failing that, the first one it reported waiting on CI for, so a running Child, or a recover Child whose end names none, has one too |
  | `pr_merged_at` | when Katabatic learned its pull request merged |
  | `child_log`, `pass_logs` | `pass_logs` is a JSON array of the Pass logs, in order |
  | `limit_waits` | how many times it began Waiting out a limit |
  | `adopted` | 0 or 1; 1 for a Child taken up across the upgrade with no identity in its record, whose row is made from that record by `child-adopted` |
  | `ended_by` | null while running. `katabatic` when its own Katabatic saw it end. `leftover` when a later Katabatic dealt with it after an unclean end; `ended_at` is then the time it was dealt with |

- `children_v2` has the same rows and the columns of `children_v1`, in the same
  order, then one more:

  | Column | Meaning |
  | ------ | ------- |
  | `source` | the Security source a `security` Child claimed, as in its `child-claimed` event; null for every other kind, and for a `security` Child that has not claimed |

- A row outlives its events and its logs: removing events or log files leaves
  it, and `child_log` and `pass_logs` go on naming files that may be gone.
  `childrenRemoval` removes rows (see [Removing old
  files](#removing-old-files)).

- A Child's row is updated in the same transaction as the event that changes
  it, and an event whose `id` is already present changes no row. A started
  event, an adopted event, a not-started event and a claim write their
  columns. A Box started adds its Pass log to `pass_logs`. A `waiting-on-ci`
  gives a row its pull request when no earlier report gave one. An image build
  event changes no row. Waiting out a limit counts up `limit_waits`. An ended
  event sets `ended_by` to `katabatic`; one that names no pull request leaves
  `pr_url` as it was. A leftover event (`leftover-child-gone`,
  `leftover-child-asked-to-stop` or `leftover-child-ended`) closes a row
  still `running` as `ended`, with `ended_by` `leftover` and `ended_at` the
  event's `at`; a row already ended keeps what it has, so the
  `leftover-child-ended` after an asked-to-stop changes nothing. A
  `recover-outcome` sets `recover` on the latest ended row for its Project
  and issue. A `pr-merged` sets `pr_merged_at` on the named Child's row, or,
  for a late one, which names none, on the Project's latest row for the issue
  whose `pr_url` came from its end or a named `pr-merged`, never one that has
  it only from waiting on CI; the first time learned is kept. An event with no
  `childId` changes no row otherwise. A Child whose first event seen is not
  its start, such as one that ended with no start recorded, still gets a row,
  from the fields of the events seen. A `child-adopted` writes the row of a
  Child taken up across the upgrade with no identity, with `adopted` 1; its
  later events and its end update that row like any other. A Child handed
  across an ordinary Handoff keeps its one row, with `adopted` 0. Opening a
  database written before Children kept the pull request they waited on CI
  for gives each row the first one its recorded `waiting-on-ci` events name.

- The tables beneath the views are internal and may change between versions.
  So is `PRAGMA user_version`, the mark Katabatic uses to bring an older
  database up to date at open, in one transaction that also redefines
  `events_v1`, `children_v1` and `children_v2`, so each view keeps its columns.
  A `_v1` never changes its columns, so a new column comes in a `_v2` beside
  it, as `source` does in `children_v2`.
- Each event, with its Child row update, joins a queue in memory, and the
  whole queue is written in order, in one transaction, on each event; it is
  emptied only when that commits. While the database can be written, an event
  is recorded before stdout shows it. While it cannot, because it is locked
  past the busy timeout, read-only, full, corrupt or cannot be opened,
  stdout still gets each event as it happens and so runs ahead of
  the database, and the queue keeps the events. Scheduling and Children go on.
  A corrupt database is reported like any failed write and never replaced.
- A queue that is not empty is tried again every second with no new event, and
  once more when the program shuts down its writer. Writing an entry already
  recorded changes nothing, so a retry never duplicates history. The queue
  holds at most 10,000 events; past that the oldest is dropped for each new
  one and counted, and the first successful write after a drop records an
  `events-lost` event with `count`, `from` and `to`, the `at` of the first and
  of the last event dropped.
- A failed write, from an event or a retry, is reported on stderr as
  `katabatic: cannot write the Events database: <error>`, once per run of
  failures: again only after a write succeeds and a later one fails.
- Before it replaces itself in a Handoff, the program tries the queue once
  more. Events still queued are lost, since the queue is not carried across,
  and stderr says `katabatic: N events not yet in the Events database, lost
  to the Handoff` (`1 event` for one).
- A database whose `PRAGMA user_version` is newer than this build, as after a
  rollback, is refused: `database is newer than this build (user_version N,
  this build M)`. It is checked, read-only, before anything else is done to
  the file, and neither the file nor its WAL is ever written. Events go to
  stdout and the queue only, and the failure is reported as
  above.
- To read it by hand: `sqlite3 -readonly <state root>/katabatic.db 'SELECT at,
  kind, project FROM events_v1 ORDER BY id DESC LIMIT 20'`, or `'SELECT
  number, state, seconds, outcome FROM children_v1 ORDER BY id DESC LIMIT
  20'`.
- `tests/fixtures/events-database/events_v1.txt` and `children_v1.txt` are
  text dumps of what `events_v1` and `children_v1` return after the fixture
  history is written, produced by the real writer, and `children_v2.txt` is the
  same for `children_v2`; `events_v1` shows each
  `id` as `ID`, since it is random, and the children views are ordered by `id`. The
  surfaces test reads only the views.

#### Removing old files

The removals are off by default and set once for the host (`logRemoval`,
`eventsRemoval` and `childrenRemoval`, each with `enable` and `days`).
`src/removal.rs` does the work on log files and takes the time from its caller;
the Events database is pruned by the Writer in `src/events.rs`. Events files
are never removed.

- Log removal looks only in `<state root>/projects/<name>` of each Project in
  the description, enabled or not. It removes regular files named as a kept log
  is, `katabatic-<kind>-<nanos>-<seq>.log` (`state_root::is_log_name`; a
  Child's or any Errand's), whose modification time is more than
  `logRemoval.days` old, and never the Child log of a Child that has a record
  under `<state root>/children/`. While any record there cannot be read, no log
  is removed.
- Events database removal deletes, from `events_v1`, the events whose `at` is
  more than `eventsRemoval.days` old (with `eventsRemoval` enabled), and, from
  `children_v1` and `children_v2`, the Children that ended more than `childrenRemoval.days` ago
  (with `childrenRemoval` enabled). A running Child, and a Child that never
  started, which has no end to compare, are never removed. Each setting removes
  only its own view's rows: a Child outlives its events, and an event outlives
  its Child's row.
- Database removal runs when a UTC day turns over: when the first event
  recorded on a later UTC day than the database's latest is written. The
  latest day is read from the database when it is opened, so a restart or
  Handoff on the same day removes nothing. It deletes in batches of short transactions, so a long backlog never
  holds the write lock for long. After any deletion it runs an incremental
  vacuum and a checkpoint, so the file shrinks while Katabatic runs. A failure
  is reported on stderr as `katabatic: cannot remove old history: <error>`.
- Log removal never touches the database: a Child's row keeps naming its
  `child_log` and `pass_logs` after those files are removed, and removing a
  row leaves its log files for `logRemoval`.
- Nothing else is touched: not the state directory stamp, a Pass log, a Local
  trace, an outbox bundle, the records database or any other spindrift file, a
  `projects/` directory that matches no Project, or a Runtime's image store.
- The Writer runs log removal, as of that event's time, when an event is
  written on a later UTC date than the latest it knows: the database's latest,
  read when it is opened and moved by each line recorded, or none when the
  database is empty or cannot be opened, in which case the first event runs it.
  It runs at most once per date per process, whether or not the database took
  the line. A restart or Handoff on the same day, and a step back in date,
  remove nothing.
- A file that cannot be removed is reported on stderr as `katabatic: cannot
  remove <path>: <error>`, and the removal goes on.

#### The status file

`<state root>/status.json` is one JSON document of the program as it is now.
Its location is fixed and part of the Published surface; the state root is
made absolute when the program starts, as for the Events database.

- It is replaced whole: written to a dotted temporary name in the same
  directory, then renamed into place, so a reader never sees a partial
  document. It is written before the loop and after each pass whose content,
  ignoring `at`, differs from the last write. It also exists after the program
  exits, showing the final state (no busy Slot, no Child). A failed write is
  reported on stderr as `katabatic: cannot write the status file: ...`, once
  until a write next succeeds, and the program goes on.
- The document is pretty-printed, with keys in this order: `schema` (the status
  file's own plain integer marker, currently `1`; bumped only when a field is
  renamed or removed, changes type or changes meaning, never for an addition),
  `at` (RFC 3339 UTC to the second), `katabatic`, `pool`, `children`,
  `leftovers`, `projects`. Field names are camelCase. Unlike an event, an absent
  value is `null`, except a Slot's `project` and `child`, which are omitted
  for an idle Slot. A reader ignores fields it does not know.
- It shows the inputs the scheduling rules read, never an explanation of a
  choice. No credential value is written.

| Object | Fields |
| ------ | ------ |
| `katabatic` | `spindriftVersion`; `configurationRevision`, `null` for a dirty build; `build`, the build this program runs from; `applied`, `{build, at}`, the build the Applied-build link named when the program last read it and when the link first named it (its own modification time, unchanged when Nix re-creates the link with the same target); `replacement`, `null` or `{state}` with `state` `waiting` (waiting to replace itself), `waiting-for-turn` (the same, with a Child holding the starting turn) or `failed` (the build `applied` names could not be started, `why` says why; it stays until the link names another build); `logRemoval`, `null` while log removal is disabled, else `{days}`, the configured `logRemoval.days` |
| `pool` | `size`; `slots`, one `{slot, state (idle, busy), project?, child?}` per Slot; `startingTurn`, `{child, since}` for the Child that has started and not yet claimed or exited, else `null` |
| `children[]` | `child`, `project`, `slot`, `kind` (`research`, `work`, `recover`, `security`; `unknown` for a Child handed across by a build whose kind this one does not know), `issue` and `claimed` (`null` until the claim), `source`? (the Security source a `security` Child claimed, left out otherwise), `started`, `pin`, `spindriftVersion`, `configurationRevision`, `waiting` (`null`, or `{reset}` while the Child waits out a limit, `reset` being the time it reported, as reported and unchecked, or `null` when it reported none); sorted by `child` |
| `leftovers[]` | `child`, `project`, `slot`, `issue` (`null` until it claimed), `source`? (the Security source a `security` Child claimed, left out otherwise), `state` (always `asked-to-stop`); one for each leftover Child holding a Slot after a start without a Handoff; sorted by `slot` |
| `projects[]` | `name`, `enabled`, `tracker`, `asleep`, `awakeWindow`, `weight`, `cap`, `held`, `probeFailed`, `probeIntervalSeconds`, `sweepFailing`, `lastSweep`, `backingOff`, `pause`, `running`, `olderBuildChildren`, `demand`, `securitySources`?, `externalBlockers`, `heldOnRoute`, `pin`, `spindriftVersion`; in name order |

- Every Project of the configuration is listed. A disabled one has
  `enabled: false`, `tracker: null`, `asleep: false`, `awakeWindow: null`, `weight: null`, `cap: null`, `held: []`, `probeFailed: false`, `probeIntervalSeconds: null`, `sweepFailing: false`, `lastSweep: null`, `backingOff: null`, `pause: null`, `running: 0`,
  `demand: {}` and a `null` `pin` and `spindriftVersion`. A directory under
  `<state root>/projects/` that matches no Project is not listed.
- `held` lists the Holds in the core's order, each in the shape of the `held`
  event's cause and fields: `credentials` with `need` and `files` (names and
  paths only), `foreign-claim` with `issues`, `history` and `stampedAt`?,
  `runtime` with `reason`, `box` or `model-account`, each with no other
  field. The waiting Children of a `model-account` Hold are the `waiting` of
  their `children[]` entries.
- `asleep` is true while an enabled Project is outside its Awake window or the host's (see Asleep Projects); it is false for a disabled Project. It is not a Hold, so `held` does not list it, and a Project enabled while asleep with no Box built yet still lists `box` until it wakes and its build passes.
- `tracker` is `{name, scope}`, the Project's issue tracker as the configuration names it (for example `{"name": "github", "scope": "example/demo"}`), and `null` for a disabled Project.
- `awakeWindow` is the Project's own Awake window, not the host's, as a list of `{start, end, days}` spans in the host's time zone: `start` and `end` are `HH:MM`, and `days` is the list of lowercase three-letter days (`mon` to `sun`) the span starts on, or `null` for every day. It is `[]` when the Project declares no window, and `null` for a disabled Project. `asleep` still reflects the host's window as well.
- `weight` and `cap` are the Weight and Cap the scheduling rules read for an
  enabled Project: `weight` is never below 1, and `cap` is `null` for no Cap.
  Both are `null` for a disabled Project.
- `running` is the number of the Project's live Children.
- `olderBuildChildren` lists `{child, slot, build}`, by slot, for each of the
  Project's Children, live (one that crossed a Handoff included) or
  leftover, whose record names a build other than the Applied build
  (`katabatic.applied.build`); `build` is the build as the record names it. A
  Child the Applied build started is never listed. It is `[]` once every such
  Child has ended, which is when an Apply has fully taken effect for the
  Project.
- A leftover stays in `leftovers` until its launcher is gone (see The start
  without a Handoff). `child` is the id the dead Katabatic's record gave it;
  those ids restart in every Katabatic, so it can equal a live Child's id, and
  `slot`, the Slot it holds now, tells them apart. Katabatic has sent it both
  stop requests and waits for its process to be gone, so `state` has no other
  value. Its Slot in `pool.slots` is `busy`, with its Project and that id. A
  Child that exited within the abort wait is never listed.
- `demand` is `{}` before the Project's first ask. After it, it has `recover`,
  `research` and `work`, and `security` while the last answer had a Security
  source due (as `demand-changed` leaves it out at `0`), each `{count, asked, failed}`. `asked` is when the
  latest probe began. `count` is that kind's count in the last answer, `null`
  while none has come. `failed` is whether the latest ask yielded no reading:
  it is set when the probe fails, is refused for the rate limit or is refused
  for credentials (which also Holds the Project); it is `false` while the
  ask is in flight and after an answer. So `count` can be older than `asked`.
- `securitySources` is left out while the Project has no enabled Security
  source in its latest reading. Otherwise it lists one `{name, state}` per
  such source, in the launcher's order. `state` is `due`; `not-due`, with
  `until`, the RFC 3339 instant it becomes due (for example a spent daily
  budget's reset); `not-due-until-tip-move`, which only a move of the tip
  lifts; `unreadable`, with `reason`? as spindrift gave it, word for word; or
  `not-known`, when the latest probe yielded no reading (it failed, was refused
  for the rate limit, could not ask, or would not start), so the last
  reading's states are not shown as current and only its names are kept.
  `until` and `reason` are published only: nothing schedules on them. The
  status reader accepts a file with or without the section, and reads a state
  word it does not know as unknown, not as an error.
- `probeFailed` is narrower: true from a probe failure (exit, time out,
  undecodable) until the next answer, the same period as `probe-failed` to
  `probe-recovered`. A rate-limit refusal or a credentials Hold neither sets
  nor clears it.
- `probeIntervalSeconds` is the probe interval in force, in whole seconds: the
  gap the latest probe reading timed (the idle ceiling after a reading slowed
  for a full Pool, see Probing), or the base interval since a reset. It is
  `null` while the Project is disabled. A probe already set may still fall
  due on an older, shorter gap, or at a rate-limit reset past it.
- `sweepFailing` is true from a failed late-merge sweep (a non-zero exit, a time out,
  missing credentials, or a launcher that would not start) until the next sweep
  succeeds. It is never a Hold. `katabatic status` shows it as `failing to sweep`.
- `lastSweep` is `null` until the Project's first sweep ends, else
  `{ended, succeeded, skippedLogs}`: `ended` is when the program heard the
  result (RFC 3339 UTC to the second), `succeeded` is whether the sweep
  succeeded, and `skippedLogs` lists the Pass logs the sweep's warnings said
  it skipped as unreadable. A failed sweep's output is kept in the Project's
  state directory, and the `sweep-failed` event names it.
  A replacement does not carry `lastSweep` or the failing state across: the new
  build starts with `lastSweep` `null`, and its first failed sweep writes
  `sweep-failed` again.
- `backingOff` is `null` unless the Project is Backing off (see Backing off),
  else `{failures, nextTrial}`: `failures` is the count of consecutive failed
  Children, and `nextTrial` is when the next Trial Child may start (RFC 3339
  UTC to the second), `null` while the Trial Child runs.
- `pause` is `null` unless the Project is Paused (see Paused Projects), else
  `{made, origin, ends}`: `made` and `ends` are RFC 3339 UTC to the second,
  and `origin` is `{"via": "cli", "user": <the Unix user>}` or
  `{"via": "dashboard"}`, as for a Request.
  For a pause file the program could read only for its end, `made` and
  `origin` are omitted. It is `null` for a disabled Project, whose pause is
  not read.
- `externalBlockers` lists the work issues the Project's latest reading holds
  on an External blocker, in the shape of the `external-blockers-changed`
  event's `issues`, `project?` rule included; `[]` before the first reading
  and for a disabled Project. `heldOnRoute` is the count of work issues
  waiting on a blocker on the Project's own route, `0` likewise. It is only
  counted, never listed, and no event reports it.

#### Choosing the State root

`src/state_root.rs` holds the one rule, and every command that needs the State
root uses it. It is applied before any configuration is read, so the
Configuration flake cannot name the State root. It is the same on Linux and
macOS ([ADR 0006](adr/0006-the-state-root-follows-xdg-on-macos-too.md)).

- The `--state-root` setting, as given. An empty setting is refused with
  `katabatic: the State root setting is empty` and exit 1.
- Otherwise `$XDG_STATE_HOME/katabatic`, when `XDG_STATE_HOME` is set to an
  absolute path. An empty or relative value counts as unset, as the XDG Base
  Directory specification says.
- Otherwise `$HOME/.local/state/katabatic`. An empty `HOME` counts as unset.
- With none of these, exit 1 with
  `katabatic: cannot choose the State root: neither XDG_STATE_HOME nor HOME is set`.

#### The Applied build

`<state root>/applied` is a symbolic link to the Applied build: the directory
holding its `description.json`, `bin/katabatic` and `bin/katabatic-dashboard`.
The run form only reads it; Apply moves it. The Dashboard reads it too, and
replaces itself when it moves (see The Dashboard).

The link roots only the Applied build; an older build that still has
a running Child is rooted under `roots/` (see Roots of older builds). The
Configuration flake and the Secrets
files stay where the operator keeps them, and nothing under the State root is a
copy of them.

The run form starts in this order, before it reads its own description, takes
the State root lock or starts anything:

- It resolves the State root and creates it, so a first run needs no
  preparation.
- With no link, it exits 1 with
  `katabatic: nothing is Applied at <root>: a build must be Applied first`. No
  lock is taken and no launcher is started.
- With a link to a build other than the one this program belongs to (the
  directory holding its description, compared after resolving symbolic links),
  it replaces itself in the same process, with the same process id, with
  `<that build>/bin/katabatic run --state-root <root>`. A build that is gone or
  an exec that fails exits 1 with a message naming the build.
- With a link to its own build, it runs as described above.

`katabatic --description <path> run --state-root <root> --handoff <fd> <old
build>` is the form a program uses to replace itself, not one for an operator:
`<fd>` is the descriptor of the State root lock, which the program holds, and
`<old build>` is the build that handed over. The start in the first list
passes both on if it finds the link naming yet another build, unless that
build takes up no Children: it then runs itself, and replaces itself once its
Children have ended, as below. A program so run finds the link naming another
build before it starts anything: it starts no probe, box build or Child of its
own, writes `began-waiting-to-replace-itself` at once and does not wait for the
link watcher's first look.
`katabatic --description <path> takes-up-children` exits 0 and reads nothing:
it is how a program asks a build whether it takes up handed Children. A build
older than that refuses it with its usage line, which means no.

While it runs, a link watcher thread looks at the link every
`appliedBuild.checkInterval`, resolving it as the start does. A link that
cannot be resolved is not a move. The watcher reports each change of the
link's resolved target, the first against the build the link named when the
program began, so a move back to the running build is reported too. It
compares against whichever look at the link was latest, its own or the one a
replacement makes once its wait ends: so after a replacement is cancelled
because the link was found back on the running build, Applying another build
within the same check interval is still reported, and after a replacement
fails on a build, a move elsewhere is reported too. A report made before the
replacement's own look at the link is ignored. When it
reports a build other than the running one and no wait is under way, once:

- The program writes `began-waiting-to-replace-itself` and tells the core to
  start nothing new (`StopStarting`; see A Handoff). A Child that holds the
  starting turn keeps it until it claims, exits or its bound expires.
- The rule for the old build: from then on it starts no launcher of any kind.
  A probe, late-merge sweep, Box build or Runtime check the core still asks
  for is not run, nor is a start whose credential read finishes now (that
  Child never ran: its Slot and starting turn go back, not counted as a
  failure unless its turn had already expired during the read, and neither
  `child-started` nor `turn-expired` is written for it). A probe or late-merge
  sweep of the old build in flight is ended with its process group, as its
  time limit would end it, then reaped, and its result is discarded: the core
  is not told of it. A Box build or Runtime check in flight runs to its end
  and the core hears its result; the replacement waits for it.
- Once no Child holds the starting turn, no leftover Child is held (see The
  start without a Handoff), nothing of the old build is in flight and every
  running Child has a record, it replaces itself in the same process, with the
  same process id, with the `bin/katabatic` of the build the link names at that
  moment (not the one it named when the wait began; see the cases below), as
  the `--handoff` form above. Running Children do not hold it up, unless that
  build takes up no Children (below). A Child with no record (its launcher was
  already gone or could not be named when it started, or it has no Child log or
  build) does: the new program could not take it up. If the link cannot be read
  then, the build last named is used. An exec that fails (a build whose
  `bin/katabatic` cannot be started, or that cannot be spawned to be asked
  whether it takes up Children, a missing `bin/katabatic` included, counts the
  same) leaves this program running as itself: the lock is taken back, running
  Children are supervised again with their records and report pipes brought
  back, `replacement-failed` (`running`, `applied`, `why`) is written once, and
  `katabatic: cannot replace the program with the build at <build>: <why>` goes
  to stderr. The wait is then over as for a cancel (below): the core is told it
  may start again. It tries again only when the link next moves, never on an
  interval. A watcher that reports the same build late, after the replacement
  already tried it, is not a move.
- Before the exec each running Child is released (see Releasing a Child and
  taking it up) and its record brought up to date with what the release gave
  back: the report pipe's descriptor, the unread part of a report record, the
  claim, the settle and the stop requests so far (see Child records). The
  descriptors kept open across the exec are the lock's and each Child's report
  pipe. The Children's launchers are not signalled, and their output goes on to
  their Child logs, which they hold open themselves.
- With a Child running, the build is first asked whether it takes up Children,
  once per build. One that does not would lose them, so nothing is released:
  the program writes `katabatic: the build at <build> takes up no Children, so
  the replacement waits for them to end` once, and replaces itself only when no
  Child runs. A build that does not answer within 5 seconds is asked again at
  the next input, and counts as no until it answers; the start counts a build
  it cannot start as no. A build whose program cannot be spawned to be asked
  is a replacement that cannot start (above), unless the spawn failed for want
  of a resource at the moment (EAGAIN, EMFILE, ENFILE, ENOMEM): that counts as
  unanswered, and is asked again at the next input. The build asked inherits no
  descriptor beyond its standard ones.
- A Child that ends while the Children are released means the program takes
  them back, supervises them as before and tries again at the next input. So
  does a record that cannot be written. A stop request that arrives then also
  has the Children taken back, and is sent again once they are: it is handled
  as in Stopping, not lost. The program then waits as before.
- The new program takes over the lock (see The State root lock). Once it has
  found the State root and the Applied build, and before it reads its
  description, it takes up the Children whose records the old program wrote for
  it, and supervises them. It skips the start without a Handoff, passes the
  core those Children (see A Handoff), so the Pool counts them at once, and
  writes `replaced` with `children` the number taken up. Otherwise it starts
  as any program does: failure counts, Backing off, Holds and probe intervals
  are fresh and each Project's first probe is spread as at any start (see A
  Handoff).
- A new program that fails after taking up its Children (an unreadable
  description, say) exits non-zero. Their records are left as a death leaves
  them, so the service's next start, without a Handoff, asks them to drain and
  then abort (see The start without a Handoff). This is an accepted cost. A
  program that cannot take up or supervise a Child (a crossed descriptor that
  is not an inherited pipe, or it cannot make a descriptor, say) exits 1 the
  same way, rather than leave the Child unsupervised.
- A Child of an older build runs to its end on its own launcher, the one its
  own build started. The probes, sweeps and new Children come from the Applied
  build only.

The wait ends in one of these ways, besides the exec:

- The link moves again to another build before the replacement: the program
  replaces itself with whatever the link names at that moment, as above. No
  new `began-waiting-to-replace-itself` is written and nothing is started.
- The link names the running build again before the replacement (the watcher
  reports it, or the link is read so at the replacement): `replacement-cancelled`
  (`running`, `applied`) is written at once, `applied` being the build waited
  for. The core is told it may start again (`ResumeStarting`) once no probe,
  sweep, Box build or Runtime check is still out, and the program goes on as the same
  process, as if it had not waited. A move to another build in between starts a
  new wait.
- A stop request during the wait: `replacement-cancelled` is written, then
  `stopping`, and the drain proceeds as in Stopping. The core is not told to
  start again, and the next start runs the build the link names, the Applied
  build.
- The build cannot be started: `replacement-failed`, as above.

A stop request that arrives while the Children are released is handled as
above. A stop signal that has come but not yet been heard when the program is
about to exec stops the exec: the lock is taken back, the Children's records
lose their crossing, the Children are supervised again, and the stop is handled
as a stop request during the wait (`replacement-cancelled`, then `stopping`,
the drain). Only a signal that lands in the exec itself, after that last look,
is not handled as a stop request: the new program does not see it, and it is
not sent again.

#### Apply

`katabatic apply <build> [--state-root <dir>]` makes `<build>` the Applied
build of the State root, chosen by the rule in Choosing the State root. It
evaluates, builds and fetches nothing, needs no credential, and sends a running
Katabatic no signal and no message. It does not make the running Katabatic
replace itself: the running Katabatic notices the moved link by itself (see
The Applied build); Apply then waits, reading only the status file, to see that
it has (see The wait below). With any other arguments it prints the usage and
exits 2. Every refusal below exits 1. A build's own
`<build>/bin/katabatic apply <build>` runs it the same way (see Running a
build).

- A `<build>` that is not a directory holding a `description.json` is refused
  with `katabatic: <build> holds no build description (description.json)`.
- The self-check runs `<build>/bin/katabatic check --state-root <root>` (see
  The check command): the new build's program reads the description and then
  every Child record under the State root with its own reader, so a build that
  could not read what a Katabatic has left is not made Applied. It takes no
  lock, starts no launcher, touches no Issue Tracker and writes nothing. A
  failure exits 1 with one line per problem:

  ```
  katabatic: <build> failed its self-check (<exit status>): <problem>
  ```

  where `<problem>` is a line the build printed, less its own `katabatic: `
  prefix. Nothing is created or changed, the link stays as it was, and a
  running Katabatic carries on. A missing Secrets file does not fail it, since
  the description only names the file.
- A change to the Child record that a new build cannot read therefore refuses
  an Apply only while such a Child exists, running or with its record left by
  a death. The way through is to stop Katabatic with a drain and Apply once no
  Child is left.
- With the build already Applied, it prints
  `<build> is already the Applied build at <root>: nothing changed` and exits
  0. Apply leaves the link alone, but a build in the store is still registered
  as below, so a registration that failed earlier can be retried by Applying
  again; Nix may re-create the link in place with the same target as it does.
- Otherwise it creates the State root if need be and moves the link: the new
  link `applied.new.<pid>` (the Apply's own process ID, so Applies at once do
  not share it) is made beside `applied` and renamed over it, so a crash
  leaves the old build Applied or the new one, never neither. Such a crash can
  leave `applied.new.<pid>` behind; nothing reads it, and it is safe to remove.
  A failure exits
  1 with `katabatic: cannot make <build> the Applied build: <why>`.
- A build in the Nix store is then registered as a garbage-collector root, so
  Nix does not collect the Applied build. Katabatic runs the build's own
  `nixProgram` (the Nix program its description names, never one found on the
  host's search path) under the name `nix-store`, which `nix` serves by the
  name it is invoked as:
  `nix-store --add-root <root>/applied --indirect --realise <build>`. The root
  is indirect and names the link's location, not its target, so it follows the
  link when it moves. Realising a path that is already valid builds and
  fetches nothing. A build outside the store is not registered. When
  registration fails, it exits 1 with

  ```
  katabatic: the Applied link at <link> now points to <build>, but could not be registered as a garbage-collector root: <why>
  ```

  The link has already moved at that point. When the build was already
  Applied, the line says `already points to` instead of `now points to`.
- It then looks at the State root lock without taking it. With no Katabatic
  running it exits 0 with
  `Applied <build>; Katabatic is not running with the State root <root>: the next start runs it` and
  does not wait. Otherwise it prints one of two lines, which say only what is
  true now, and waits as below:
  - `Applied <build>; Katabatic is running as process <pid> with the State root <root>`
  - `Applied <build>; Katabatic is running in a process outside this PID namespace with the State root <root>`

  If the lock cannot be asked about, it exits 1 with
  `katabatic: cannot tell whether Katabatic is running with the State root <root>: <why>`,
  with the link already moved.

##### The wait

Apply reads `<root>/status.json` (see The status file) about every 150 ms; a
file that is missing or does not parse is only not there yet. It counts only a
status about this move: `katabatic.applied.build` is `<build>` and
`katabatic.applied.at` is not before the second in which Apply moved the link,
so a file an earlier program left, or a failure of an earlier Apply of the same
build, is ignored. Within the status it ends on the first of these:

- `katabatic.build` is `<build>`: it prints
  `Katabatic is now running <build>: the replacement is confirmed` and exits 0.
- `katabatic.replacement.state` is `failed`: it exits 1 with
  `katabatic: the replacement failed (<why>); the Applied link has moved and <build> stays the Applied build`.
- The bound passes: it exits 1 with
  `katabatic: the Applied link has moved and <build> stays the Applied build, but the replacement is not yet confirmed after <n> seconds`.

When `katabatic.replacement.state` is `waiting-for-turn` it prints, once,
`Katabatic is waiting for the starting turn held by Child <n> before it replaces itself`
(without the holder if the status does not name one), so a slow claim does not
look like a hang. The bound is the `appliedBuild.applyWait` option of the
description of the build being Applied, in seconds, default 300, which is also
the bound for a build from before the option. A value the option does not
allow (zero, negative, fractional or not a number, which only an edit of the
description could put) is read as the default, as is a description that cannot
be read. In every ending the link has moved and the build stays Applied; a
replacement not yet confirmed still happens when the turn is released, except
that a build whose replacement already failed is not retried if the link left
it and came back within one look of the link (`appliedBuild.checkInterval`);
Apply then waits out its bound.

#### Going back

Going back is Applying an earlier build: `katabatic apply <earlier build>`.
Katabatic keeps no list of earlier builds, and the Applied link's
garbage-collector root covers only the Applied build. An older build that still
has a running Child is rooted as well (see Roots of older builds); Nix may
collect any other. An earlier build that Nix has collected is built again from
the Configuration flake's history first; Apply then takes the new path like
any other. A build from before The check command answers the self-check with
its usage message, so Apply refuses it.

#### Roots of older builds

`src/old_roots.rs`, kept up to date by the running Katabatic. Internal, not a
Published surface. It keeps a build whose Children are still running from being
collected after Apply has moved the link off it.

- `<state root>/roots/` holds one symbolic link for each build other than the
  Applied build (the target of the `applied` link) that still has a Child
  Katabatic holds a record for: one taken up across a Handoff, a leftover after
  a death, or one that did not stop within the abort wait. The link's target is
  the build. Its name is the build's absolute path without the leading `/`,
  with `%` written `%25`, `/` written `%2F` and any other byte that is not
  printable ASCII written `%XX` in upper-case hex.
- At start the program makes `roots/` hold exactly that set, removing a link an
  earlier Katabatic left that no longer belongs. It does so again whenever the
  set changes: a Child starts or ends, a leftover ends, or the Applied link
  moves. A build's root goes once its last Child, leftovers included, is gone.
  `katabatic status` names each such Child in its Project's
  `olderBuildChildren`.
- A build that is the Applied build is rooted by the Applied link alone. Applying
  back to an older build that has a running Child therefore removes its root,
  and the build it replaced gets one while it has Children.
- A build in the Nix store is also registered as a garbage-collector root, as
  Apply registers the Applied link (see Apply):
  `nix-store --add-root <link> --indirect --realise <build>`, run with the
  `nixProgram` the build's own description names. A build outside the store
  (a fixture) gets the link only.
- A root that cannot be made or registered prints
  `katabatic: cannot root <build>: <why>` on standard error. The roots are tried
  again at the next change, and also once `appliedBuild.checkInterval` has
  passed since a try that failed, however idle the program; never at every
  step, as each try may run Nix. A failure is printed again only when it
  differs from the last one printed. The other failures are
  `katabatic: cannot make <dir>: <error>`,
  `katabatic: cannot remove <link>: <error>` and
  `katabatic: cannot read <dir>: <error>`; none stops the program.
- A Child with no record (no launcher, or no build) is not rooted. Nor is a
  leftover whose record this build cannot read or parse: its build is unknown,
  so it is reported and skipped. Katabatic removes no generation itself, and a
  Box's own store paths are rooted elsewhere: spindrift's launcher holds the
  lock of its generation.

#### The State root lock

`<state root>/katabatic.lock` makes one Katabatic own a State root.

- Katabatic takes it at start, creating the State root if it is not there and
  before it writes the Events database, the status file or anything else, and
  holds it for the life of the program. It is a POSIX record lock (`fcntl`
  `F_SETLK`, a write lock on the whole file). The operating system drops it
  when the process dies, so a crash leaves no stale lock.
- A second Katabatic on the same State root exits 1 with
  `katabatic: the state root <path> is in use by another Katabatic (process <pid>)`
  and writes nothing.
- The file's contents are empty and unused. The holder is found with
  `F_GETLK`, which names the process without taking the lock. Nothing else in
  Katabatic opens the file while the lock is held, since closing any
  descriptor to it would drop the lock. Children do not inherit it.
- A program that replaces itself keeps the lock across the replacement (see
  The Applied build). Its descriptor, with each Child's report pipe, is all
  that is left open across the exec, so the lock never lapses and no second
  Katabatic can take it between the two programs. The new program adopts the
  descriptor after checking it is the State root's `katabatic.lock`, and makes
  it close-on-exec again, so Children do not inherit it. A descriptor that is
  not that file stops the program with a `katabatic: ...` line and exit code 1.

#### Child records

`src/child_record.rs`. Internal, not a Published surface: the edge's own note
of each running Child, for a later Katabatic to find.

- One file per running Child under `<state root>/children/`, named
  `<launcher pid>-<launcher start time>-<Child id>.json`, since Child ids
  restart at 1 in every Katabatic. It is written beside the target and renamed
  into place, so a reader sees the old record or the new one, never a part. A
  file that cannot be read is reported on stderr and skipped, and so is a
  `children/` that exists but cannot be listed.
- It is written when the Child starts (none is written if its launcher is
  already gone) and written again at the claim, with `claimed` and `issue`
  set. A write that fails is reported on stderr and the Child goes on.
- It holds the Child id, the Child's identity (`child_id`; absent in a
  record an earlier build wrote, and given one when the Child is taken up),
  the Project, the kind (`recover`, `research`, `security` or `work`), the
  Slot, the
  Applied build, the launcher's process id and the start time the operating
  system reports for it, the start time (seconds since the Unix epoch),
  whether the claim is made and the issue (or, for a security Child, the
  Security source it claimed, as `source`), the Child log, the Pin, the
  spindrift version, the Model account it started under (written as `null`
  for the host's; a record with no such field, written before it existed,
  also reads as the host's) and the Configuration revision (absent for a
  dirty tree).
- While the Child is handed across a Handoff, the record also holds what the
  new program needs to take it up (see The Applied build): who handed it over,
  its report pipe's descriptor, the unread part of a report record, and the
  claim, settle and stop requests so far. The new program removes that again
  as soon as it has taken the Child up, so a record is a plain leftover unless
  a Handoff is in progress; one still holding it when a program starts without
  a Handoff, or that names another process, is read as a leftover.
- Apply's self-check reads every record with the new build's reader (see The
  check command), so a change to what a record holds refuses an Apply only
  while a Child's record exists.
- It is removed once the Child's end is handled, a Held end included. A Child
  that did not stop within the abort wait keeps its record, since it may still
  be running; a leftover's is removed once its launcher is gone (see The start
  without a Handoff).

#### The start without a Handoff

A start with a Handoff (see The Applied build) skips all of this: the program
before it held the lock throughout, and the Children it left running are taken
up from the records it wrote for them, not asked to stop.

After the lock is taken and before the scheduling core is built (so before
anything is started, a probe included), the edge reads every Child record and
deals with each (one it cannot read is reported and skipped; Apply's self-check
refuses a build that could not read it):

- A launcher that is gone, a zombie, or a process id since taken by another
  process (its start time differs): the record is removed, with
  `leftover-child-gone`. It is never signalled.
- A launcher that is alive is sent the two stop requests a launcher counts,
  SIGTERM (drain) then SIGINT (abort), and `leftover-child-asked-to-stop` is
  written. The SIGINT goes once the launcher has taken the SIGTERM (on macOS,
  after a fixed one-second pause), or after two seconds regardless; the start
  waits for that even past `child.abortWait`.
- It then waits up to `child.abortWait`, starting nothing, and ends early once
  every such launcher has exited. A launcher that exits in the wait has its
  record removed, with `leftover-child-ended`.
- One still alive at the end, a leftover Child, keeps its record and the start
  goes on. It is handed to the scheduling core as a running Child, from its
  record's Project, kind, Slot and claim, so it holds its Slot and counts for
  its Project against the Pool, the Project's share and its
  Cap. It is never killed and is sent nothing beyond the two stop requests it
  has had. Its report pipe has no reader; its output still goes to its Child
  log. A Slot that two leftovers share stays with the first; the second is
  given one past every record's.
- A leftover is not the program's child, so its exit status cannot be
  collected. Every `child.leftoverCheckInterval` the program looks whether its
  launcher is gone (as in the first rule above). When it is, its record is
  removed, `leftover-child-ended` is written, and the core is told that a
  Child stopped on request ended, with no outcome: it counts neither for nor
  against its Project's Backing off, and its Slot is free.
- The program does not replace itself while a leftover is held (see The
  Applied build); it does once the last is gone. Stopping does not wait for a
  leftover and keeps its record, so the next start finds it and asks it to
  abort again. One that ends while the program stops still loses its record
  and gets `leftover-child-ended`.
- A stop signal that arrives during the wait is handled once the wait ends.
- A claim such a Child left stranded is taken up by a recover Child, through
  the ordinary probe (see "Stranded claims"). A leftover is counted until it
  is gone, but not re-adopted: nothing of its output or end is read.
- `katabatic status` shows each leftover, in the status file's `leftovers` and
  on its Slot's row, until its launcher is gone.

See [ADR 0007](adr/0007-a-leftover-child-is-counted-until-it-is-gone.md).

#### The check command

`katabatic --description <path> check --state-root <dir>` is what Apply's
self-check runs. It reads the description as in The description reader and then
every Child record under `<dir>/children/`, whether or not a Katabatic is
running, so records left by a death are read too. It takes no lock, starts no
launcher, touches no Issue Tracker and writes nothing, not even the State root.
It exits 0 printing nothing, or 1 with one `katabatic: ...` line per problem:
the description's error as above, then `katabatic: cannot read the time zone
file <path>: <reason>` when the description names a `host.timeZoneFile` that
cannot be read as a TZif file (the words the start stops on), so Apply
refuses such a build, then
`katabatic: cannot list the Child records in <dir>/children: <error>` when that
directory exists but cannot be listed, or for each record it cannot read

```
katabatic: cannot read the record of Child <id> of Project <project> (<file>): <error>
```

with `Child <id>, whose Project is unknown` in place of
`Child <id> of Project <project>` when the file cannot be read, is not JSON, or
holds no `project` string. The Project is printed with control characters
escaped, so each problem stays on one line.
Unlike the start, which reports a record it cannot read and skips it, the check
counts each as a failure.

#### The status command

`katabatic status [--json] --state-root <dir>` (`--json` may also follow the
dir) reports the status file of the State root. It works whether or not a
Katabatic is running and writes nothing. It never takes the State root lock;
it only asks who holds it.

- The human form is rendered for a person and is not a Published surface. It
  shows whether Katabatic is running (with its process id, or a note that the
  holder is outside this PID namespace), when the status file was written and
  how long ago, the Pool with each Slot and the starting turn, and each
  Project. A leftover's Slot row reads `Child 3 (leftover, issue 17, asked to
  stop)`, and each Child of an older build adds a row under its Project,
  `Older build: Child 3 in Slot 2, <build>`. A Project asleep has the word
  `asleep` on its row beside `disabled`, `held` and the rest. A Project that
  is Paused has a `Paused:` row under it, `Paused: until <end>, made <time> by
  <user> via cli`; `made`, `by` and `via` are left out when the status does
  not carry them.
- After a Project's `Demand:` row, each Security source has a row,
  `Security source <name>: <state>`, with the state `due`, `not due until
  <until>`, `not due until the tip moves`, `unreadable: <reason>` (`unreadable`
  when none was given), `not known`, or `state <word>` for a state this build
  does not know.
- `--json` is a Published surface: one pretty-printed document,
  `{"schema": 1, "running": bool, "ageSeconds": int, "status": <document>}`.
  `schema` is this form's own integer marker, currently `1`, independent of
  the status file's. `status` is the status file's document unchanged, but
  its nested keys come out sorted, so it equals the file as a JSON value and
  not byte for byte. `ageSeconds` is how long before now the document's `at`
  says it was written; a time in the future counts as `0`.
- With no status file, both forms print `katabatic: no status file at <path>`
  on stderr and exit 1. An unreadable or malformed status file or a failed
  lock check also prints `katabatic: <reason>` and exits 1. Otherwise both
  exit 0, running or not.

#### The check-now command

`katabatic check-now <project> --state-root <dir>` asks the running Katabatic
to look for work in the Project now, rather than at its next probe. It makes a
Request (see Requests, next), waits for the answer, and writes nothing else.

- With no Katabatic running at `<dir>`, by the test `status` uses, it exits 1
  at once with `katabatic: Katabatic is not running with the State root
  <dir>` and writes no Request, since nothing would take it up. A failed lock
  check, no Applied build to read the bound from, or a Request that cannot be
  written also prints `katabatic: <reason>` and exits 1.
- It then waits up to the Applied build's `requests.maxAge`, asking the Events
  database (read only, never opened for writing) for the event that names its
  Request.
- On `request-accepted` it prints `Accepted: <project> was asked to check for
  work now.` on stdout and exits 0. Accepted means the probe has been asked
  for, not that it has finished or found work.
- On `request-refused` it prints `katabatic: refused: <reason in words>` on
  stderr and exits 1. The reasons are those of A check now: there is no
  Project of that name, it is disabled, it is Paused, it is outside its Awake
  window, its probe is rate limited, the Request was made too long ago to be
  taken up, or the Request could not be read.
- With no answer within the bound it prints `katabatic: no answer from
  Katabatic within <n> seconds` on stderr and exits 1. The Request may still be
  taken up later: the bound is the command's wait, not the Request's life.

#### The try-again command

`katabatic try-again <project> --state-root <dir>` asks the running Katabatic
to start a Backing-off Project's Trial Child now, rather than when its wait is
over. It makes a Request and waits for the answer exactly as `check-now` does:
it refuses before writing when Katabatic is not running at `<dir>`, and waits
up to `requests.maxAge`.

- On `request-accepted` it prints `Accepted: <project> was asked to start its
  Trial Child now.` on stdout and exits 0. Accepted means the wait has ended,
  or a Trial Child is already running, not that one has started: it waits for
  a Slot and the starting turn as any Child does.
- On `request-refused` it prints `katabatic: refused: <reason in words>` on
  stderr and exits 1. The reasons are those of A try again: there is no
  Project of that name, it is disabled, it is Paused, it is outside its Awake
  window, or it is not Backing off. A Request that is too old or cannot be
  read is refused as for `check-now`.

#### The abort command

`katabatic abort <child> --state-root <dir>` asks the running Katabatic to
abort one running Child. `<child>` is the Child's identity: its `child_id` in
the Events database, also named on its `child-started` event. It makes a
Request (see Requests, below), waits for the answer, and writes nothing else.

- It refuses and waits as `check-now` does: with no Katabatic running at
  `<dir>` it exits 1 at once and writes no Request, and it waits up to the
  Applied build's `requests.maxAge` for the event that names its Request.
- On `request-accepted` it prints `Accepted: Child <id> was asked to abort; its
  issue may be taken again.` on stdout and exits 0. Accepted means the Child
  has been asked to stop, not that it has ended.
- On `request-refused` it prints `katabatic: refused: no running Child is
  <id>: it has ended or never ran` on stderr and exits 1. A Request that is
  too old or cannot be read is refused as for `check-now`, as `katabatic:
  refused: the request for <id> was too old` or `... could not be read`.
- With no answer within the bound it prints `katabatic: no answer from
  Katabatic within <n> seconds` on stderr and exits 1.
- The Child is stopped as An abort describes, and its issue returns to
  Dispatchable, where it may be taken again; the abort Holds nothing.

#### The pause and resume commands

`katabatic pause <project> [<length>] --state-root <dir>` stops Katabatic
starting anything for a Project, and probing it, until a time at most the
longest pause away (see Paused Projects). `katabatic resume <project>
--state-root <dir>` ends the pause at once. Neither is a Request: each writes
or removes the Project's pause file directly, and works whether or not a
Katabatic is running at `<dir>`. It needs only an Applied build to read the
Projects and the longest pause from, and takes no State root lock.

- `<length>` is a whole number with a unit, `s`, `m`, `h` or `d` (`90m`, `2h`,
  `1d`), or a bare number of seconds. With none, the pause lasts the longest
  pause, `pause.longest`, default 86400 seconds (24 hours). The end is that
  long after the command's time, and is not moved by a restart.
- It prints `Paused: <project> until <end>.` on stdout, the end in RFC 3339,
  and exits 0. The pause file holds the time it was made, the end and who made
  it (`{"via": "cli", "user": <the Unix user>}`). The format is internal and may
  change; the command is the contract. The file is written whole and renamed
  into place, so Katabatic sees all of a pause or none of it, and the Project's
  state directory is made if the Project has not started yet.
- A Project that is already Paused has its pause replaced, so pausing again is
  how a pause is lengthened or shortened. A running Katabatic writes `paused`
  for the new end.
- `pause` prints `katabatic: <reason>` on stderr and exits 1, writing
  nothing, when there is no Applied build to read, there is no Project of that
  name, it is disabled, the length is not one of those forms or is zero, the
  length is longer than the longest (`a pause of <n> seconds is longer than
  the longest, <m> seconds`, and any pause already there is left as it was),
  or the file cannot be written.
- `resume` removes the file and prints `Resumed: <project> is no longer
  Paused.`, and exits 0. A Project that was not Paused prints `<project> was
  not Paused.` and exits 0 too. A running Katabatic writes `resumed` when it
  sees the file go. `resume` prints `katabatic: <reason>` and exits 1 for no
  Applied build, no Project of that name, a Project that is disabled, or a
  file that cannot be removed.
- Either command with no `<project>` or no `--state-root`, or `resume` with a
  length, prints the usage on stderr and exits 2.

#### Requests

A Request is an operator's ask of the running Katabatic. The kinds are
`check-now`, `try-again` and `abort`. A pause is not one: nothing takes it up,
and no `request-accepted` or `request-refused` answers it.

- A Request is a small JSON file, `<state root>/requests/<id>.json`, holding
  `schema` (currently `1`), `id`, `kind`, `target` (the Project's name, or an
  abort's Child identity), `made` (RFC 3339) and `origin` (`{"via": "cli", "user": <the Unix user that ran the
  command>}`, or `{"via": "dashboard"}` for one the Dashboard made, which has
  no user). The `id` is a fresh identity, not any event's `id`. The format
  is internal and may change; the command is the contract.
- The command writes it whole: to a dotted temporary name in the same
  directory, then renamed into place, so Katabatic sees all of a Request or
  none of it. The directory is created on first need.
- Katabatic takes Requests up on the link watcher's tick, every
  `appliedBuild.checkInterval` (see The Applied build), so a Request waits up
  to that long. It reads the files in name order, removing each as it reads it,
  and answers each with one event, `request-accepted` or `request-refused`; the
  refusals of unreadable files come first.
- A Request made longer ago than `requests.maxAge` when it is taken up is
  refused as `stale` by the core, before any other reason, so nothing is
  probed for it. One made at a time still to come is not stale. The bound is
  the one the running build declares.
- A file that cannot be read as a Request, because it is not one or its
  `schema` is a number this build does not know, is removed and refused as
  `unreadable`. The event's `request` is the file's name without `.json`, the
  id its writer made, and it has no `kind`, `target` or `origin`. The other
  files are taken up as usual.
- Requests are not taken up once a stop has begun, or once the running build
  has begun waiting to replace itself (`began-waiting-to-replace-itself`): the
  files are left for the incoming build, or for the next start, whenever that
  is. The incoming build takes up every Request waiting when it runs, under the
  same bound, so a Request made during an Apply is answered once, by the
  incoming build, and one that waited longer than `requests.maxAge` is refused
  as `stale`.
- A directory that cannot be read is reported once on stderr and tried again
  at the next tick.

#### The disk command

`katabatic --description <path> disk [--json] --state-root <dir>` (`--json` may
also follow the dir) reports what the State root takes up on disk. It works
whether or not a Katabatic is running and writes nothing. It never takes the
State root lock; it only reads the directory tree. The description names the
Projects, so it comes first, as with `check`.

- It measures, for each Project of the description, enabled or disabled, in
  name order, what Katabatic keeps in the Project's state directory
  (`<dir>/projects/<name>`) apart from what spindrift keeps there. Katabatic's
  are the top-level entries whose names begin `katabatic-`; everything else
  there is spindrift's. It also measures the Events database,
  `<dir>/katabatic.db`, together with the write-ahead log and the other files
  SQLite keeps beside it (`-wal`, `-shm`, `-journal`); the old Events files in
  `<dir>/events` together (everything under it counts, whatever its name), so
  an operator can see they can be reclaimed, since Katabatic does not write,
  read or remove them; and the leftovers: each directory under
  `<dir>/projects` that matches no Project of the description. The Events database is not measured when
  there is none, nor the Events files when there is no `<dir>/events`.
- Sizes are apparent bytes (file lengths, not blocks), summed over regular
  files. A symlink is never followed and counts for nothing. A Runtime's image
  store is not measured.
- The human form is rendered for a person and is not a Published surface. Names
  come from disk, so control characters in them are escaped. A directory name
  that is not valid UTF-8 is read with each invalid sequence replaced by
  U+FFFD, both when matching it against Project names and in either form.
- `--json` is a Published surface: one pretty-printed document ending in a
  newline,
  `{"schema": 2, "projects": [{"name": str, "katabaticBytes": int,
  "spindriftBytes": int}], "eventsDatabaseBytes": int, "eventsBytes": int,
  "leftovers": [{"name": str, "bytes": int}]}`. `schema` is this form's own
  integer marker, currently `2`; it is bumped only when a field is renamed or
  removed, changes type or changes meaning, never for an addition. Schema 2 is
  where `eventsBytes` became omittable. `eventsDatabaseBytes` is omitted when
  there is no Events database, and `eventsBytes` when there is no
  `<dir>/events`. A Project with no state directory reads `0` for both sizes.
  `leftovers` is in name order and empty when there are none. Its fixture is
  `tests/fixtures/disk/disk.json`.
- With no State root at `<dir>`, or something other than a directory there,
  both forms print `katabatic: no State root at <dir>` on stderr and exit 1; a
  failed read prints `katabatic: cannot measure <path>: <reason>` and exits 1.
  Otherwise both exit 0.

#### The comparison command

`katabatic compare [<old-build>] <new-build> [--json]` (a build's own program
may pass `--description <path>` first; it is not read) says what changes
between two builds, for the host and for each Project, before one is Applied.
Each argument is a build result directory, the directory holding the build's
`description.json`, and only that file is read. With one build there is no
earlier build, as when nothing is Applied yet: the new build shows as all new,
which is for comparing before a first start. Going back is accepting an earlier
build, so comparing against an earlier build is the same command. It is
read-only: it fetches nothing, evaluates no Nix, takes no State root lock, asks
no Issue Tracker, reads no credential and writes nothing. It works when no
Katabatic is running, and needs no State root. Comparing is not accepting:
Apply is the only acceptance step, and `compare` never changes what is
Applied.

- It lists every Project in either build, in name order, with a `change`:
  `changed` (enabled in both, and its pin or a setting or fact differs),
  `unchanged` (enabled in both with nothing differing, or disabled in both),
  `added` (in the new build only, even when it is disabled there), `removed`
  (in the old build only), `enabled` (disabled in the old build, enabled in the
  new) or `disabled` (the reverse).
- For each Project it gives whether it is enabled, the pin of each build, and
  `consumerSpindriftVersion`, shown beside `katabatic.spindriftVersion` so a
  Project ahead of or behind Katabatic in the spindrift series is visible. Each
  is a pair of the old and new value, `null` on a side where the Project is
  absent or disabled (`enabled` is `null` only where absent).
- For each Project that will run it gives the differences in what the Project
  runs with, in two groups. Box-only settings change only what runs inside a
  Box; the Box-only keys are `AUTO_FORMAT`, `AUTO_LINT`,
  `DRIVER_BASH_TIMEOUT_MS`, `SPINDRIFT_PROMPT_DIR`, `SPINDRIFT_SKILLS_DIR`,
  `DEV_SHELL_NAME` and `DEV_SHELL_PROBE_TIMEOUT`. Every other settings key is
  host-affecting, and so is every Katabatic fact, so a key a newer spindrift
  adds can never read as Box-only. The facts are `driver`, `runtime`,
  `runtimeProgram`, `helperPrograms`, `issueTracker.name`,
  `issueTracker.scope`, `issueTracker.route`, `credentials`,
  `optionalCredentials`, `secretsFile`, `weight`, `cap`, `modelAccount`,
  `probeIdleCeiling` and `awakeWindow`.
- A Project newly running (`added` or `enabled`) has `null` for every old
  value, lists every one of its settings and facts in `host` and `box`
  whether or not the value is `null`, and carries `ignoredSettings`: the
  Consumer settings Katabatic ignores that its Consumer flake set, as
  `{setting, notRun}` sorted by setting, `[]` when none. No other Project has
  the field. A Project that is `removed` or `disabled`, or `added` but disabled
  in the new build, has `null` new values and an empty `host` and `box`:
  nothing of it will run.
- It also compares the builds as a whole: `katabatic.spindriftVersion` and
  `katabatic.revision`, each as the old and new value, both sides always given
  and `revision` `null` on a side whose build declared none; and `host`, each
  host setting that differs.
  A host setting is named by the path of its entry in the description's `host`,
  which is the option path (`pool.size`, `probe.baseInterval`,
  `dashboard.listenAddress`, `runtime`, `secretsFile`, `nixProgram`,
  `secretCommandPrograms`, ...), with `extraVars.<NAME>` one entry per
  variable. `gitConfig` stands for the
  `git.name` and `git.email` options: the description records only the store
  path of the git configuration, so an identity change shows as that path
  moving. `programLocations` is one entry. With no earlier build `host` lists
  every host setting, and every old value is `null`.
- The description's `launcher` is not compared.
- A value is shown as each build has it. A credential is only ever a variable
  name in the list of a Project's credentials and a Secrets file only its
  location, and the builder withholds secret-marked settings from the
  description, so no credential value appears.
- The human form is rendered for a person and is internal: it is not a
  Published surface.
- Both forms are drawn from the same document, so the human form shows
  exactly the facts `--json` prints (each Project's name, its `change` and
  `enabled`, its Pin, every setting with its old and new values, the versions,
  the host settings and the ignored Consumer settings) and nothing `--json`
  lacks. Only its layout is internal.
- `--json` is a Published surface: one pretty-printed document ending in a
  newline,
  `{"schema": 1, "earlierBuild": bool, "katabatic": {"spindriftVersion":
  {"old": str | null, "new": str | null}, "revision": {"old": str | null,
  "new": str | null}}, "host": [<difference>], "projects": [{"name": str,
  "change": "changed" | "unchanged" | "added" | "removed" | "enabled" |
  "disabled", "enabled": {"old": bool | null, "new": bool | null}, "pin":
  {"old": str | null, "new": str | null}, "consumerSpindriftVersion": {"old":
  str | null, "new": str | null}, "host": [<difference>], "box":
  [<difference>], "ignoredSettings": [{"setting": str, "notRun": bool}]}]}`,
  where a difference is `{"setting": str, "old": value, "new": value}` and
  `ignoredSettings` is present only on a newly running Project. `schema` is
  this form's own integer marker, currently `1`, independent of the other
  Published surfaces'. An addition leaves it at `1`, so a reader ignores fields
  it does not know; `earlierBuild`, `katabatic`, the top-level `host`, each
  Project's `enabled`, `consumerSpindriftVersion` and `ignoredSettings`, and the
  change values `added`, `removed`, `enabled` and `disabled` are all additions.
  A side without the setting reads `null`.
  `host` and `box` are each in setting order and both are empty when nothing
  differs. Its fixtures are `tests/fixtures/comparison/changed.json`,
  `identical.json`, `set-of-projects.json` and `no-earlier-build.json`.
- A build with no readable `description.json` prints `katabatic: the old build:
  <reason>` (or `the new build`) on stderr, naming the directory, and exits 1.
  Otherwise both forms exit 0, whatever differs. Any other arguments print the
  usage and exit 2.

#### The stats command

`katabatic stats <project> --state-root <dir>` (a build's own program may pass
`--description <path>` first; it is not read) prints a Project's Dispatch
Records summary. It reads the description of the build Applied at the State
root, finds the enabled Project by name and runs its launcher as `stats --json`
in the Project's state directory, through the launcher invocation module. That
directory must already exist: a Project with none (never started) is refused by
name with exit 1, and nothing is created. The environment is a probe's, but
with no credentials: no Secrets file is read. stdin is null, and the launcher's
stdout and stderr are Katabatic's own, so its lines are printed byte for byte
unchanged. There is no time limit.

- Katabatic never parses or reshapes the output, and there are no cross-Project
  totals. The lines carry spindrift's own marker: they are spindrift's, not a
  Published surface of Katabatic.
- The exit code is the launcher's, or 128 plus the signal number when a signal
  ended it. It is 1 with `katabatic: <reason>` when nothing is Applied, the
  description cannot be read or the launcher cannot be started. A name that is
  unknown or disabled prints `katabatic: no Project named "<name>" in the
  Applied build <build>`, with the name escaped so it stays on one line, and
  exits 1, starting nothing and creating no state directory. Any other
  arguments print the usage and exit 2.
- Checked first against spindrift's launcher (last checked against 0.40.2,
  the version flake.lock pins, and 0.40.3): `stats --json` runs in a
  directory that is not a checkout and needs no Connector host or credentials.
  Run in an empty directory outside any git checkout with an empty
  environment, it exits 0; it creates `.spindrift/dispatch-records.db` there
  and warns on stderr that, without a checkout, it cannot fill reverts or
  churn.

#### The Dashboard

`katabatic-dashboard [--description <path>] --state-root <dir> [--listen
<ip:port>] [--listener <fd>]` is a program of its own in the same build, so
Katabatic itself never holds a network listener. It is a view of one
State root, read-only unless `dashboard.actions.enable` is set, when it can
also ask Katabatic to abort a Child, to check a Project for work or to try a
Backing-off Project again, and can pause and resume a Project. It holds no Children and no state and
never takes the lock, so it runs and serves whether or not Katabatic runs, for
instance to read what happened after a crash.

- A build's `bin/katabatic-dashboard` passes that build's description as
  `--description`. With it, the listen address is the description's
  `dashboard.listenAddress` unless `--listen` is given, and the default look
  is its `dashboard.look`; a description that cannot be read exits 1 with
  `katabatic-dashboard: <reason>`, and one naming a look the Dashboard does
  not know exits 1 with `katabatic-dashboard: dashboard.look is not a look:
  <value>`. Both are read once at start, so they follow an Apply: the new
  build's Dashboard reads its own description.
- Without `--description` it watches nothing and `--listen` defaults to
  `127.0.0.1:8098` (spindrift's own Dashboard uses 8099, so the two can run
  side by side). A malformed address exits 1, naming
  `dashboard.listenAddress`; any other bad usage prints the usage line on
  stderr and exits 2. Once bound it prints `katabatic-dashboard: serving
  <addr>` on stdout. A non-loopback address also prints a warning on stderr at
  start that it is serving every Project's logs unauthenticated.
- It answers `GET` and `HEAD` and, with actions on, `POST` to the five actions
  under `/api/v0` (see below). `/api/v0` is the app's private API, which
  `/api/v0/openapi.json` describes and which also serves, to `GET`, the Live
  view, the Events list, the Projects facts (`/api/v0/projects`: what a
  Project's card shows beyond the Live view), one Child's facts
  (`/api/v0/children/<id>`, below), History (`/api/v0/history`, below) and
  what became of a Request (`/api/v0/requests/<id>`: `pending`, `accepted` or
  `refused` with its reason).
  Any other method is answered `405` with `Allow: GET, HEAD`, as plain text
  (`This address only answers GET and HEAD.`) and, below `/api/v0`, as
  `{"error":"method-not-allowed"}`. There are no form endpoints: a `POST` to
  `/abort`, `/check-now`, `/try-again`, `/pause` or `/resume` is answered `405`
  like any other address outside `/api/v0`. `404` is for a path that is not
  below (the `404` page is described below). It is a plain HTTP
  server on the standard library, one thread per connection and at most 32 at
  once; a connection beyond that is answered `503`.
- `GET` and `HEAD` for `/assets/<name>` answer the app's bundle (JavaScript),
  its first-frame script and the stylesheet, which every page the app draws
  links. `<name>` carries a hash of the asset's bytes, so it changes with each
  build that changes the asset, and a name from another build is answered
  `404`. Each is sent
  gzipped when `Accept-Encoding` accepts gzip (named, or by `*`, with a weight
  above zero) and uncompressed otherwise, with `Vary: Accept-Encoding` and
  `Cache-Control: public, max-age=31536000, immutable`.
- A link that leaves the Dashboard (a GitHub issue, a pull request and a CI
  run) opens in a new tab and is announced to a screen
  reader as opening one; every link within the Dashboard opens in place. The
  app builds a link to a pull request, a CI run or an issue only for a
  Project whose Tracker is GitHub.
- `/` is the Ledger, the app's page, like `/events`, with actions on or off:
  drawn from Panels registered by name, from the Live view and History
  (`GET /api/v0/history`, below), served inside the page so the first view
  arrives filled in. With actions on, each Running card offers an abort (see
  below). It opens with a headline, `<busy> of <pool size> slots in use.` or
  `All <pool size> slots are free.`, with zero to twelve written as words and
  larger numbers as digits, and `slots` in lowercase as in any sentence. Below
  it is a strip of one card per Slot, either `free` or naming its Project, then
  `#<issue> · <kind> · <pass> · waiting on CI` of the Child holding it
  (a security Child's Security source, as in `dependabot · security`, in place of
  `#<issue>`; `claiming · <kind>` before the Child has claimed an issue or a
  source, and no kind for a Child an earlier Katabatic left behind). `<pass>` names the Pass in words
  from the phase of the Child's newest `box-started`:
  `initial pass` for `initial`, `fix pass N` for `fix-pass-N`, `resolving
  conflicts` for `conflict-resolve`, any other phase as reported. It is left
  out for a recover Child (a leftover's kind being that of its matching
  Events Child) and while the Child's events name no Box. In the same place
  a Child building its Box image reads `building its Box image`, from its
  `image-build-started` until its `image-build-finished` or a `box-started`
  after it, whichever comes first, a recover Child included. `waiting on CI`
  follows while the Child's newest `waiting-on-ci` event has no `box-started`
  after it, and the card carries no link of its own for it. Every card is
  one size, wide enough for the widest card's text, and shows its whole
  text: the strip wraps onto more rows in Slot order, and on a page too
  narrow for a card the text wraps inside the cards, which grow taller
  together. A Slot card fades in and out as Children take and leave Slots:
  when a Live refresh changes who holds a Slot, the old card fades out over the
  new one as that fades in, in place over 150 milliseconds, and the strip does
  not move. A card whose work line only changes updates in place, and the
  page's first draw, a return to the Ledger and reduced motion draw no fade.
  Below that, on one line, is every Project with one word for its
  state, the first that holds of
  `disabled`, `asleep`, `Paused` (followed by `until <time>`, the pause's end,
  shown as the Projects page shows times), `Held`, `Backing off`,
  `probe failing` (its latest probe failed), `running N`, `has Demand` (a count
  above zero) and `idle`. A Project whose name is plain is a link to its card, `/projects#<name>`,
  keeping `look`, `theme` and `live`; a name that is not plain is not
  linked.
  A busy Slot's card links to the Ledger with `open=<id>`, as a Running card's
  run line and a History row do (below), the page's other query parameters
  kept but `tab`: the Child opens beneath its Running card, and the page takes
  the reader to that card, scrolling it until its top is at the window's top
  and focusing the open logs, with a glide, or a jump under reduced motion.
  A live Child's identity
  is found in `children_v2`, as the newest running row of the card's Project,
  number and Slot, since the status file carries none; a leftover's is found
  there too, as the newest running row of its Project and number that no live
  Child holds. A Child with no running row (the database unavailable, or
  behind the status file) has no phase, log peek or link, and a live one
  takes its start from the status file's `started`; with the database missing,
  unopenable or without its views, Running says why after its cards. A Slot
  with no identity, or whose identity holds a character outside
  `A-Za-z0-9-._~:`, is not linked.
  Below that, Last 24 hours, worked out from `children_v2` and `events_v1`,
  shows 48 half-hour bars: the 47 most recent whole
  UTC half hours and the current one, measured over the time so far. Each
  bar is stacked by Project in its colour, softened toward the card, on a
  faint track, so an idle half hour shows as an empty bar. A Project's value
  in a bar is the time its Children held Slots within the half hour divided
  by its length; a Child counts from its `child-started` to what ends it, or
  to the request while it is still running. Heights are against the Pool
  size, or against the busiest half hour when the status file cannot be
  shown or that half hour is busier than the Pool. A half hour ending before
  the oldest event in the Events database reads `no data`, is hatched, and is left out of the
  summary. The summary sits right-aligned on the section's label line, muted
  and in normal case: `busiest half hour 21:30–22:00, 3.1 · average 0.5
  Slots`, the busiest half hour's range, then its total and the mean busy
  Slots, each to one decimal. Under the bars an axis gives the window's
  start, then every six hours after it, ending with `now`. Hovering or
  keyboard-focusing a bar shows its time range and its average, and each
  Project's; Escape hides them again until the bar is next entered. A
  screen reader reads every bar's figures, shown or not. Each segment is
  ringed in a stronger shade of its Project's colour, so the Projects
  stay apart by a drawn line, not by colour alone. Each Project keeps one
  of eight colours, chosen from its name alone.
  Under that comes Running: a card for every Child holding a Slot, one an
  earlier Katabatic left behind included, oldest start first, and its run
  line is the card's link, to the Ledger with that Child open; with actions
  on, each also offers an abort, a glyph at the end of its run line (see
  below). Its line names the Project by its coloured dot, the
  issue and kind (the source, unlinked, for a security Child with no issue;
  `claiming` and the kind before it has an issue or a source), the Pass
  or the build in the same words as its Slot card (a chip, absent where the
  Slot card names neither), `waiting on CI` while the Slot card says so,
  linking the CI run when its number is known, else its pull request, and
  only on a GitHub Tracker whose scope is a plain `owner/repo` (the link sits
  above the card's own link, never inside it),
  `waiting out a limit, resets HH:MM` (without the time when none
  was reported), and how long the Child has run, from its `child-started` event
  (else the status file's `started`), right-aligned in the same form as
  History's duration: seconds under a minute (`45s`), then whole minutes
  (`12m`), then hours with two-digit minutes (`1h 05m`). Under that line
  is a faded peek at the last three lines of its Child log, indented to the
  Project's name, read from at most the last 4 KiB of the file and escaped;
  a Child with no Child log yet, or one that cannot be read or is blank, has
  none. The peek shows only while the card's Child is not open: an open
  card shows its run line and then its logs, with the peek still on the page
  but hidden. Opening it grows the peek into the logs, and closing it brings
  the peek back as the logs draw down into it, the reverse of the open; a
  close while the open is still growing starts from where the open got to. A
  card with no peek, and History's rows, open their logs down from nothing.
  Until an opened card's logs have loaded it keeps its peek, so it
  never shows neither, and it shows both only in a brief crossfade as the
  logs hand over to a peek whose lines differ from theirs. The peek is
  taken from the Live view, which carries it for each running Child. The issue is a link to `https://github.com/<scope>/issues/<number>`
  when its Project's `tracker.name` in the status file is `github`, the
  `tracker.scope` is a plain `owner/repo` and the issue is only digits; on any
  other Tracker, or when the status file names none, it stays a plain
  `#<number>`. History's issue links the same way, while the Slots' cards and
  the Events page keep it plain. The card's link is named `Open Child log`;
  where the run line holds another link or the abort, the card's link is
  stretched over the card from beside the line, under them. It goes to the
  Ledger with `open=<id>`, the page's other query parameters kept but `tab`,
  and the page moves there in place, without a reload. With `open` naming that
  Child, its logs are drawn beneath its card, as on the Child's page (below):
  a tab for the Child log and each Pass log (`tab`), the link between the
  readable and as written views (`log`), and `Close`, which goes back to the
  Ledger without `open` and `tab`. The open log follows the Child live as it
  does there, and moving between its tabs or views keeps the Ledger in place.
  The open card's link is named `Close Child log` and does the same as
  `Close`. Opening or closing the Child's logs draws like a window shade: the
  logs draw down from the top of the card to their full size, or back up
  before they go, over about 200 milliseconds. Closing a Running card whose
  Child has a peek draws its logs down into the peek instead: the logs shrink
  from the top, keeping the newest lines, and their text moves onto the
  peek's indent and fades to its look, over about 260 milliseconds, while
  the card goes straight to its closed size. Where the logs' last three
  lines read the same as the peek's, the peek takes over at once at the
  end; otherwise the two crossfade over about 120 milliseconds. Other
  closes, a History row's or a card with no peek, still draw back up. A
  second click on a Running card's link while the open or close it started is
  still on its way takes that move back: a close still moving runs
  backwards from where it is to the open logs, one that has already drawn
  the logs down onto the peek opens them again from the peek, and an open
  whose logs are still being fetched is dropped, the card staying closed. A
  move taken back adds no history entry and leaves the address as it was. A
  click on the card's link while a close started by `Close` is on its way
  takes that close back the same way. A second click on `Close` while the close is on its way is the same close
  and does nothing more, so `Close` never reopens the logs. A second click
  on a History row's link or a tab while its move is on its way does
  nothing more either. A live refresh, a page loaded with a Child open, or
  a move off the Ledger with one open draws nothing,
  while a move to the Ledger with one open, such as Back, draws its logs
  down as a reader's open does. With reduced motion preferred they appear and
  go at once. An
  `open` that names no Child on a card, or is not plain (`A-Za-z0-9-._~:`),
  opens nothing and the Ledger is drawn as usual; a bookmarked `/?open=<id>`
  opens that Child. That Child's facts (`GET /api/v0/children/<id>`, below)
  are then served inside the page beside History, as on the Child's page, so
  its logs are drawn in the first view; an `open` that names no Child, or is
  not plain, carries none. Running cards fade and slide in and out as
  Children start and finish, about 200 milliseconds in and 350 out, the
  cards below moving to make or close the room; the last card leaving gives
  way to the sentence only once it has gone, and the first arriving
  replaces it. A page load, a move to the Ledger, a card whose logs are open
  when its Child finishes, and reduced motion add and remove cards in one
  draw, with nothing to wait for. When no Slot is busy it says
  `Nothing is running.`
  The page follows the system's light or dark setting unless the reader has
  chosen a theme (below).
  The header's switch cycles Auto, Light, Dark. It is a small pill showing an
  icon of the current setting, an inline line drawing in the text colour: a
  half-filled circle for Auto, a sun for Light and a moon for Dark. Its
  accessible name and tooltip name the current setting and the next, such as
  `Theme: Auto. Switch to Light`. The colours come from a look,
  chosen by `look` in the query: none gives the default look (the
  description's `dashboard.look`; without `--description`, the Ledger's own
  neutral greys), `look=ledger` gives the Ledger's own, and `look=solarized`,
  `look=catppuccin-frappe`, `look=catppuccin-macchiato`,
  `look=catppuccin-mocha`, `look=gruvbox`, `look=tokyo-night`,
  `look=tokyo-night-storm`, `look=tokyo-night-moon`, `look=dracula`,
  `look=nord` and `look=nord-snow-storm` give the look of that name; any other
  value is ignored, as if absent. A one-sided default look behaves as any
  one-sided look. The theme still picks Light or Dark within
  the look: the three Catppuccin looks take Latte for Light and Frappé,
  Macchiato or Mocha for Dark, Gruvbox takes Gruvbox Light and Gruvbox Dark,
  both at medium contrast, the three Tokyo Night looks take Day for Light and
  Night, Storm or Moon for Dark, and Dracula takes Alucard for Light and
  Dracula Classic for Dark. Every look meets WCAG AA contrast on each side
  it has, so a look's text colours are tuned away from its palette where
  the palette's own falls short: text reaches 4.5:1 against the page, cards
  and tinted Slot cards, a Project's name is drawn in a shade of its colour
  that reaches 4.5:1 too, and a Project's dot keeps its colour inside a ring
  of that shade. The bars of the Last 24 hours chart and of History's runs
  carry the same ring, and a Project card's edge stripe is drawn in the
  shade, all reaching 3:1 against what they sit on. Two looks have one side
  only: Nord is dark only and Nord Snow Storm is light only. A one-sided look
  ignores the theme and the system's setting and always renders its one side,
  and in place of the switch the header shows a fixed pill with that side's
  moon or sun, not a link, labelled `Dark only` or `Light only`. The header's Look menu, beside the switch, lists every look
  (Ledger, Solarized, Catppuccin Frappé, Catppuccin Macchiato, Catppuccin
  Mocha, Gruvbox, Tokyo Night, Tokyo Night Storm, Tokyo Night Moon, Dracula,
  Nord, then Nord Snow Storm) and marks the current one; each entry is a plain
  link that keeps the page's other query parameters. The default look's entry
  links without `look`; every other entry carries its own `look` value, the
  Ledger's too when it is not the default.
  On every page the app draws (`/`, `/projects`, `/events`, a Child's page
  and the `404` page) the Look and theme are the reader's own,
  kept in the browser's local storage rather than the query: choosing a Look
  in the menu or pressing the switch applies at once, without a page load,
  and the browser remembers it, so a new tab opens in it. A script loaded
  from its own file, ahead of the first draw, puts the remembered choice on
  the page, so it does not flash; the content security policy allows only the
  Dashboard's own scripts.
  With nothing remembered, the default look applies and the theme follows
  the system. `look=` in a link applies for that visit only and leaves the
  remembered choice alone; choosing from the menu during such a visit makes
  the choice the reader's own and drops `look` from the address. The pages do
  not read `theme` from the query, and their nav links carry neither `look`
  nor `theme`, with actions on or off.
  Every page shows the nav, the Look menu and the switch or fixed pill. The
  Look menu's links drop `theme` and the switch's link is `#`.
  The header wraps onto more lines when
  it does not fit, and below 40rem the Look menu opens from the header's left
  edge and spans the header's width, so every control stays reachable. The
  nav's links keep only `live`, never another page's parameters such as
  `project`, `failed` or `tab`, and the link to the current page has
  `aria-current="page"`. With `live=off` as the first `live` in the address, a
  Child's page does not follow its open log. No control sets it; the nav keeps
  it. Every clock time is shown in the browser's own time zone, and `tz` in
  the query is ignored. The half hours of Last 24 hours stay whole UTC half
  hours; only their labels move. Unknown or malformed query parameters are
  ignored on every page. When the status file cannot be
  shown, its explanation replaces the headline, Slots, Projects and Running;
  Last 24 hours and History still show (each explains an Events database it
  cannot read in its own place, as below).
  History, below them, lists the Children that have finished, read from
  the Events database (`children_v2`): newest finished first, ties in start
  order, a page of 100 by default (paged as below), grouped by the day each
  Child finished, under Today, Yesterday and then the weekday with day and
  month. A leftover-closed Child sits at its reconciled end (when it was
  gone), not when it was first asked to stop. Each row gives the end time
  (no date, as it is always on the day the row is filed under; the start time
  on hover, with its day and month when the Child started on an earlier day
  than it ended), the Project, the issue and kind (`no claim` and the kind
  when it has no issue; a security Child's source in place of `no claim`, and
  after the kind ` · <note>` with its note),
  the outcome as the event gives it (its `reason` when it has no `outcome`),
  and the duration (`5s`, `23m`, `1h 52m`: seconds drop once minutes show)
  beside a bar against the longest shown. The outcome is green for `complete`
  or a recover that `landed`, muted for `nothing-to-do`, `nothing-claimed`
  or `none-dispatchable`, and red otherwise; an older row with code 0, no
  issue and `reason` `failed` reads as `nothing-claimed`. A pull request
  shows as a `PR` link to `https://github.com/<scope>/pull/<number>` on a
  GitHub Tracker whose scope is a plain `owner/repo`, else as plain
  `PR #<number>`.
  On a row with a pull request whose outcome is `complete`, the settle reason
  reads `merged` (green), `auto-merge queued` for `auto-merge-enqueued`
  (amber), and `left open` (amber) for `manual`, `merge-guard-hit`,
  `merge-guard-check-error`, `tuning-provenance` or `merge-blocked`. A later
  `pr-merged` with `late` true for the same Project and issue, after the
  Child ended, turns `left open` and `auto-merge queued` into `merged later`
  (green). Hovering over the outcome shows the reason as written. A row
  with no reason, or one not listed, keeps the outcome as above; the row's
  colour and `failed=1` are unchanged, so `left open` is not a failure.
  A research Child that settled on a verdict (its `child-ended` completed with
  settle reason `verdict` and `why` `verdict <word>`) shows the word as
  written in place of `complete`: green for `recommend`, amber for `unclear`,
  muted for `reject` and the plain text colour for any other word, with
  `verdict` in its title. Whatever it says, a verdict is a completed Child,
  so `failed=1` leaves it out, and the Child's page names the same word as
  its Outcome.
  `project=<name>` keeps one Project's Children,
  the name compared as received (an empty one is ignored), and `failed=1`
  (exactly `1`) keeps the red ones; together they keep the Children matching
  both, and the page counts only the Children kept. With `project=` and
  without `failed=1`, History also lists that Project's own Requests and
  pauses among its Children, each as a row of its time, the Project and one
  sentence, as the Events feed words it, placed among the Children by finish
  time: its `check-now` and `try-again` Requests with their answers, and its
  `paused`, `resumed` and `pause-expired` events. An `abort` is not listed, as
  its target is a Child. They are those from the finish of the oldest Child on
  the page, when older Children follow, up to the finish of the Child the page
  follows, at most the page's size. A Project with only such rows does not
  read `No finished Child matches.` On History's heading
  line, with the link to `/events`, are the filter links `All`, one per
  Project with a finished Child in the Events (a name with a character
  outside `A-Za-z0-9-._~:` gets none), and `failures only`, which drops
  `failed` when it is on. Each keeps the page's
  other query parameters but `before`, so a changed filter starts from the
  newest Child, and the active ones are marked. A filter matching
  nothing says `No finished Child matches.` Each row links to its Child on
  the Ledger (the issue and kind cell, stretched over the row; with a linked
  issue, the row's link covers the kind alone), named `Open Child log` and
  working as a Running card's does:
  `open=<id>`, the page's other query parameters kept but `tab`, in place.
  With `open` naming that Child, its logs are drawn inside the row, as beneath
  an open Running card (above), and the row's link is named `Close Child log`
  and does the same as `Close`. Only the first row for the open Child draws
  them, so a Child recorded twice opens once, and no row does when the Child's
  Running card shows them. A finished Child's log that is pruned or missing
  reads `pruned` or `missing`, as on its page. The filters keep
  `open`, so the Child stays open across them and live updates. A Child
  whose `child-started` carries no `childId`, or whose identity is not plain,
  is not linked. A cell wraps its text rather than
  cutting it off, at every width, and on a page narrower than 40rem each row
  stacks its cells one to a line.
  History's rows fade and slide in and out as Children finish and events
  arrive, about 200 milliseconds in and 350 out, the rows below moving to
  make or close the room; a day's heading comes with its first row and goes
  with its last, and the sentence saying History has none yet gives way to
  the first row and waits for the last to go. A page load, a move to the
  Ledger, a filter move, an older load, a row whose logs are open, and
  reduced motion add and remove rows in one draw, with nothing to wait for.
  History shows 100 Children by default; `size=<n>` asks for more, held to
  1,000, and a `size` that is malformed, zero or absent means 100. History
  draws no `Older` link. An invisible marker after the last row starts a load
  when it comes within about 400px of the view, and a reader who Tabs to the
  last row brings it into view, so loads more the same way. A load asks for
  the next older page, takes its last Child and puts `through=<id>` of that
  Child in the address without adding a Back entry, so Back still leaves the
  Ledger. History grows by the new rows in place, with one heading per day
  however the rows were loaded, and focus, the scroll position and the open
  Child stay where they are. One load runs at a time; a load that fails waits
  one poll period before trying again, and an end that gave nothing is not
  asked again. The depth loaded is held in the address, so live updates, a
  reload, and Back and Forward keep the loaded rows. History ends with
  `No older Child.` whenever nothing older remains. After each load a polite
  live region, which the page keeps outside what it redraws so live updates
  and moves between pages leave it in place, says `Loaded 1 older Child.` or
  `Loaded <n> older Children.` when the load added any, followed by
  `No older Child.` when it reached the end, or by
  `History shows at most 1000 Children at once.` when it reached the cap. A
  load that fails says nothing, so a failure is never told as the end. A page
  asked for with `before=<id>`, the identity of a Child, starts at the
  Children after that one in History's own order (newest finished first,
  ties in start order), leftover-closed Children included, and is read by that
  Child's finish and identity: a page costs the same at any depth, and does
  not shift as new Children finishing land on top. A `before`
  that is not a canonical lower-case UUIDv7, or names no Child History would
  list (an event, a running Child, a Child it does not list), is ignored and
  the first page is shown. A known `before` with nothing older shows
  `No older Child.` and a `Newest` link to the first page, so a `before` in an
  old bookmark still works. The Ledger also
  takes `through=<id>`: History then renders from the newest finished Child (or
  from just past `before`) down to and including that Child in finish order,
  whatever `size` says, with one heading per day. Its depth is held to 1,000
  Children: past that History renders the first 1,000 and ends with `History
  shows at most 1000 Children at once.` in place of `No older Child.`, and
  nothing further loads. The cap is a hard end on the Ledger; Children past it
  stay reachable through History's filters and the Events page. A `through`
  that is not a canonical
  lower-case UUIDv7 is ignored. One naming no Child History shows (an id
  with no row, or a running Child) runs to that depth of 1,000 with no Child
  to stop at, as every Child past a pruned one is gone too. One that
  finished later than every Child the page would show is dropped: the page
  is one of `size`.
  The same `size` and
  `before` rules hold on `/events`, where `before` is an event's `id` in
  `events_v1`; `/events` takes `through` too (below). An Events database that is
  missing, cannot be opened or read, or lacks its views is explained in place
  of the rows, and the status file's parts still show; Running (after its
  cards) and Last 24 hours explain it the same way, each in its own place.
  The Ledger asks for the Live
  view about once a second while the tab is
  visible, and for History, with the `ETag` it holds, only when Live's
  `versions.history` moves or its query changes. History's filters
  move the page in place (below) and show a new page, while scrolling adds
  older rows to the one on show (above). `/projects`, whether actions are on or off, is the app's page, like
  `/events`: drawn from Panels registered by name, from the
  Live view and the Projects facts, both served inside the page so the first
  view arrives filled in. It asks for the Live view about once a second while
  the tab is visible, and for the Projects facts only when their version in it
  moves. The Live view gives each Project's pause from its pause file, not the
  status file, so a pause or resume made on the Dashboard, in another tab or
  with the pause command shows in about a second, before Katabatic has read it
  and while Katabatic is not running; Katabatic acts on it at its next check.
  A pause whose end has passed is none there. Its links move the page in place
  (below). `/projects` shows one card
  per Project, in the status file's order, in its palette colour, headed by
  its name and the same word and tone as the Ledger's Project line; a disabled
  Project's card says only that, besides its settings block (below).
  Otherwise a card lists, in order and each only when it holds: the causes
  it is Held for as sentences (credentials, foreign-claim, box, runtime and model-account; any other by its `cause`
  name), `Paused until <time>`, Backing off, probe, sweep, Demand per kind, `running N of Cap M ·
  Weight W` (`running N, no Cap · Weight W` without a Cap), External blockers,
  held on route, Children of an older build, and the Pin (its first 12
  characters, the full value on hover) with the spindrift version. Above the
  cards the page reads the Pool size as a sentence (`The Pool is 4 Slots,
  shared by every Project.`), and each card, below its facts, reads whether the
  Project is enabled, its Cap, its Weight and its own Awake window (the status
  file's `awakeWindow`, not the host's) each as a sentence of its own. The
  Pool's sentence, and a card's sentences together, are followed by the
  Configuration flake text that sets them, in a block of its own with a `Copy`
  button: `pool.size = 4;` for the Pool, a `projects.<name> = {
  enabled = true; weight = …; cap = …; awakeWindow = [ … ]; };` block for an
  enabled Project (laid out over several lines, with `cap = null;` for no Cap,
  and `weight` and `awakeWindow` left out when the status file carries none),
  and `projects.<name>.enabled = false;` for a disabled one; a name that is not
  a plain Nix identifier is quoted. A Project the status file does not say is
  enabled or disabled has no settings block. The blocks are display only: they
  change nothing, and each sentence says the setting is set in the
  Configuration flake, so a lasting change is made there and Applied. `Copy`
  puts the flake text on the clipboard, which the browser allows only on a
  secure origin such as loopback; elsewhere the text stays selectable. On the
  app's page the button reads `Copied` for about a second and a half after it
  has. A card
  whose name is plain, a disabled one too, has it as its anchor
  (`id="<name>"`) and ends with two links, History to `/?project=<name>` and
  Events to `/events?project=<name>`, each keeping only `look`, `theme`
  and `live`; a name that is not plain gets neither the anchor nor the links.
  With actions on, a card also offers the Project's actions between its facts
  and its settings block, and says what became of one just asked in a status
  region of its own (see below); a disabled Project's card offers a check now
  only. The time
  Demand was asked, the sweep ended, the next Trial Child is due and a Foreign
  claim was stamped show as a clock time in the browser's own time zone, naming the day
  when more than a day away, with the full time on hover. When the status file
  is absent, cannot be read or has another marker, the page says so in place of
  the cards, as the Ledger does. It reads the status file for its cards, so they show
  whatever state the Events database is in; it reads the
  Events database only for the answer to a Request just asked (see below). `/events` shows the recent history as a feed,
  newest first, 100 rows by default (paged as below), from `events_v1` in the
  Events database. With the database missing, unopenable or without the `_v1` views, or a query on it
  failing, the page says so in place of the feed. Rows sit under day headings
  (Today, Yesterday, then the weekday with day and month) by their `at` in the
  browser's own time zone. Each row shows its clock time, with the
  full `at` on hover, the Project's dot and name in its colour (`host` for an
  event without a Project), one sentence for the event, such as `Child 4 (#212)
  ended: complete`, and its Slot. As in History, a cell wraps its text rather
  than cutting it off, and below 40rem a row stacks its cells one to a line.
  The sentence names the Child by its number, linked as below, and the issue
  as `#N` when the event has one (a security Child's event names its source
  instead, as `Child 9 claimed dependabot` and `Child 9 (dependabot) started a
  build Box`). A `waiting-on-ci` event reads
  `Child 3 (#212) began waiting on CI for its PR #<pr>` when it names no run,
  and `Child 3 (#212) is waiting on CI run <run> for its PR #<pr>` when it
  does (a later report means the run appeared or changed, not that the wait
  began); the run and the pull request are numbers in plain text, not links.
  An event of a kind this Dashboard does not know, as from a newer Katabatic,
  reads as its kind alone, such as `sleeping-on-it`, with no time, Project or
  Slot, and its disclosure lists only the kind; one whose fields cannot be
  read says `<kind>: its fields could not be read`; an event with no kind
  reads as `(no kind)`. A `child-ended` sentence takes History's tone
  (success, neutral or failure, by History's rule). A `child-ended` sentence
  names its pull request as `pull request #<pr>` and a `pr-merged` sentence
  as `PR #<pr>`, both plain text. Every field the event carries
  except `schema`, `at`, `project` and `slot`, including its `event` and
  `child`, is listed, escaped, in a disclosure on the row. A row whose `event`
  is not JSON or carries another marker is shown raw with why beside the dated
  events of its UTC day, the day its `at` begins with. Routine events are hidden
  unless the query has `routine=1` (only exactly `1` turns it on): a `box-built`
  whose result is `passed`, and `demand-changed`, `box-started` and
  `child-claimed`. A `box-built` that failed or timed out is never routine, nor
  is a raw row. `project=<name>` keeps only the events of that Project, with the `check-now`
  and `try-again` Requests aimed at it (their `request-accepted` and
  `request-refused` carry it as `target`, not `project`), and
  `kind=<event name>` keeps only the events whose `event` is that name, compared
  as received, routine or not. The filters combine, and an empty or unknown
  value is ignored: a Project neither the status file nor any event names, or a
  kind no event has. Under `project=` or `kind=` a raw row has no Project or
  kind to match and is not shown. The rows of a page are counted after
  filtering: older rows are read until the page is full or the rows run out.
  A Project or kind is checked against the whole table, not only the rows read,
  so one only older rows hold still filters. `size=<n>` asks for more rows,
  held to 1,000; a malformed, zero or absent `size` means 100. The feed pages
  in write order and draws no `Older` link. An invisible marker after the last
  row starts a load when it comes within about 400px of the view, as in History,
  and a reader who Tabs to the last row brings it into view, so loads more the
  same way. A load asks for the next older page, takes its last row and puts
  `through=<id>` of that event in the address without adding a Back entry. The
  feed grows by the new rows in place, with one heading per day however the rows
  were loaded, and focus and the scroll position stay where they are. One load
  runs at a time; a load that fails waits one poll period before trying again,
  and an end that gave nothing is not asked again. The depth loaded is held in
  the address, so a refresh, a reload, and Back and Forward keep the loaded
  rows. The feed ends with `No older events.` whenever nothing older remains.
  After each load the polite live region History uses says `Loaded 1 older
  event.` or `Loaded <n> older events.` when the load added any, followed by
  `No older events.` when it reached the end, or by `Events shows at most 1000
  events at once.` when it reached the cap. A load that fails says nothing.
  A page asked for with `before=<id>`, the `id` of an event, holds the rows with
  a lesser `id`, newest first, read by that key so a page costs the same at any
  depth and does not shift as events arrive. A `before` that is not a canonical
  lower-case UUIDv7 or names no event is ignored and the first page is shown.
  A known `before` with nothing older shows `No older events.` and a `Newest`
  link to the first page, so a `before` in an old bookmark still works.
  `through=<id>` runs the feed from the newest row the filters keep (or from
  just past `before`) down to and including that event, whatever `size` says,
  with one heading per day. Its depth is held to 1,000 rows: past that the feed
  shows the first 1,000 and ends with `Events shows at most 1000 events at
  once.` in place of `No older events.`, and nothing further loads. A `through`
  that is not a canonical lower-case UUIDv7 is ignored; one naming no event runs
  to that depth of 1,000; one not older than `before` is ignored, so the page is
  one of `size`. `/api/v0/events` takes `before`, `through` and `size` with the
  same rules and answers with `through` (as asked, when it has the shape of an
  id), `capped` (whether the cap cut the page short) and `cap` (1,000).
  A `Filter events` line above the feed links All and each Project (read from the status file and
  the events; a name that is not plain gets no link), the current kind with a
  link to clear it, and show routine or hide routine. Each row's kind, in its
  disclosure, links to its own `kind=` filter. Every link keeps the page's other
  parameters (`look`, `size` and the other filters); a filter link and `Newest` drop `before` and `through`, so they start from the
  newest row. When nothing matches, the page says `No events match.` with a link
  that clears the filters, keeping `look`, `theme` and `live`.
- Within the pages it draws, `/events`, `/projects`, a Child's and `/`, the app
  moves between its own addresses without a page load. A plain click on a
  filter link, the `Newest` link, the link that clears the
  filters, the nav's link to `/events`, `/projects` or `/`, a
  Child's link in the Events feed, on a Running card or Slot card or in a
  History row, or a tab link or the link between the readable and as written
  views on a Child's page, from any of them,
  asks for that address's list (a Child's facts, for a Child's page; History,
  for the Ledger) while the page on show stays drawn, then shows the new page
  whole and adds its address to the browser's history. A click with a modifier
  key, a middle click, a link that opens elsewhere or downloads, a link with a
  fragment, and a link to any page the app does not draw are left to the
  browser and load whole. The list is asked for ahead of the click when
  the pointer rests on a link for about 80 ms, when a link takes focus and
  when it is pressed. Up to 16 pages are kept, the least recently used going
  first, each with the version of the list it was read at; a kept page is
  shown only while that version is still the current one (History's, for the
  Ledger). A Child's page is
  kept by its path alone, at the version of the events it was read at, so
  one kept page serves every tab and view of that Child. Back and Forward
  show a kept page at once when it is still current, and otherwise keep the
  page on show until a fresh copy arrives. The scroll position is kept for
  each history entry and restored on Back, Forward and a reload. When a change
  has waited about 300 ms a 3-pixel progress bar shows at the top of the page;
  it pulses only where the reader has not asked for reduced motion
  (`prefers-reduced-motion: no-preference`). After each change, by click, Back
  or Forward, focus moves to the page's heading, so a screen reader announces
  it; a Slot card's click on the Ledger instead scrolls the page to the open
  Child's Running card, its top at the window's top (gliding, or jumping under
  reduced motion), and focuses the open logs, both dropped if the reader
  scrolls, presses a key or touches the page before the logs are drawn.
- An address the Dashboard has no page for (a path that is not `/`,
  `/projects`, `/events`, a Child's page or a log) is answered `404` with
  the app's page, titled `Not found`: the same header and Live view as
  `/events`, and under the header a `Not found` heading and `No such page:
  <path>`. It asks for no Events list, and its links load whole. A leading
  `//` or `/\` in the path is shown as given but linked as one `/`, so no
  link leaves the host.
- It reads only the status file, the Events database and the
  log files they name, afresh on every request. It opens the database
  `katabatic.db` read-only: `immutable` when it has no `-wal` file, and
  otherwise with a read-only `-shm`, which reads a live writer's committed rows
  without touching its files. Opening it creates and changes no file; a `-wal`
  with no `-shm` beside it (left by a crash) counts as unopenable. It reads only
  `events_v1` and `children_v2`: a Child's page, the `/events` feed and the
  Ledger's History, Running and Last 24 hours come from it. It holds no state
  and writes nothing, never starts, stops or schedules anything, never calls the
  stats passthrough, and shows no cost.
- On `/events`, the Child of an event that belongs to a Child links to that
  Child's page, `/child/<childId>`, from the `childId` the event itself
  carries. An event without a plain `childId` has its Child as plain text, and
  a `child-not-started` event is never linked, as that Child has no start.
- `/child/<id>`, with `<id>` the Child's identity (`children_v2.id`, the
  `childId` of its events), is the app's page, like `/events`: drawn from
  Panels registered by name, from the Live view and the Child's facts
  (`GET /api/v0/children/<id>`, below), both served inside the page so the
  first view arrives filled in. It asks for the Live view about once a second
  while the tab is visible, and for the Child's facts again, with the `ETag`
  it holds, when the Live view names another version of the events and about
  every 5 seconds besides, since its logs change without the events. Its
  title is `Child <number> of <project>` and its heading adds when the Child
  started. Its `Child` section lists the Project (in its colour), Kind,
  Issue, Source (only for a Child with a source), Slot, Outcome (in History's tone; `none yet: this Child is still
  running` while it has no end), Note, Why, Started and Ended (as `YYYY-MM-DD
  HH:MM` in the browser's own time zone, the exact time on hover; `unknown`
  for a time it has not or that does not read), Duration (in the same form
  as a Running card's; `still running` and for how long, while it has no
  end), then, only while it waits on CI (it has no end, and its newest
  `box-started` or `waiting-on-ci` is a `waiting-on-ci`), a `CI` line:
  `waiting on CI run <run>`, else `waiting on CI for its PR #<pr>`, else
  plain `waiting on CI`; and the pull request as `#<pr>`. On a GitHub
  Tracker the Issue links to its issue, the pull request to its pull
  request, and the `CI` line to the CI run when it is known, else to the
  pull request, as a Running card's does; with any other Tracker, a GitHub
  one whose scope is not a plain `owner/repo`, or none, they are plain text.
  Below them, a Child that built its own Box image lists its `image-build-started`
  and `image-build-finished` events, oldest first, as lines of the same wording
  as `/events` with the Child not linked; a Child with none has no such list.
  Absent facts read `none` or `unknown`. The Child log and the Pass logs
  are in a section of their own, `Open Child` (the Ledger draws the same
  section beneath the open Child's Running card or inside its History row,
  its links kept on the Ledger and with `open`): a tab for each, `0` being the
  Child log, linking to the page itself with `tab=<n>` and the query kept (a
  value that is not plain digits or names no tab selects the Child log), and
  the log of the selected tab: its last 64 KiB as escaped plain text, from the
  first whole line in that window (the whole window when it holds no line
  break). A log no longer on disk shows `pruned` or `missing` (below), and a
  Child with no Child log shows `none`. A Pass log whose shown lines include a
  JSON object reads as rows by default, each whole line on its own; a line that
  is not a JSON object is shown as written. Assistant text is a speech row; a
  `tool_use` is `→ <name>  <first of the input's description, command,
  file_path, pattern, prompt>` cut to 400 characters; thinking is
  `(thinking)`. A user `tool_result` is `← <content, whitespace collapsed>`
  cut to 240 characters; a user line whose content is a string shows that
  string cut to 240. A system line is dropped for `thinking_tokens`, else is
  `subagent <subtype>` for a `task_*` subtype or `system <subtype>`, then
  ` · <model>` and ` · <description or summary>`; a result is `result
  <subtype>`; any other type is dropped. Each row is coloured by its kind from
  the look, and all text is escaped. `log=raw` shows the log as written; an
  unknown value is ignored. The link between the views names the other view
  (`as written` or `readable`) and is offered only for such a Pass log, never
  the Child log. The raw and readable views each take keyboard focus, named
  `Raw log` and `Readable log`, so the keyboard scrolls them. The page asks
  `/log` for the view, as below. The app follows the open log from the `/log`
  addresses: it asks for the last 64 KiB (from the first
  whole line), and every two seconds while the tab is visible and `live=off` is not
  in the address, for only the bytes past what it has, as a `Range` request, with
  `Log-View: readable` for rows. No new bytes changes nothing, and a log
  replaced underneath (shorter than what is shown) starts again from its end.
  The log stays where the reader scrolled it as it grows and keeps to the
  bottom only when the reader is already there. A log the page names but
  `/log` cannot read says `unreadable` in its place, once. An id that names no
  row, one whose Child never started (no `child-started`, or `not-started`),
  and one holding a character outside `A-Za-z0-9-._~:` are answered `404`
  with the app's `Not found` page (above); the id is compared as received,
  never decoded.
  A Child an earlier Katabatic left behind is shown ended by its
  `leftover-child-gone` or `leftover-child-ended`, at the first of them; a
  `leftover-child-asked-to-stop` leaves it shown running. A log's `pruned` is
  judged from the newest event of the Child that names it. With the database
  missing, unopenable or without the `_v1` views, or a query on it failing,
  the page still answers `200`, draws the header, and says in place of the
  Child that it is not shown because the Dashboard did not answer.
- `/api/v0/children/<id>` answers one Child's facts as JSON (the `Child`
  schema of `/api/v0/openapi.json`): its number, Project, kind, issue, source,
  Slot, note, why, start and end, the typed result (what happened, the verdict,
  the outcome and the reason), the pull request and CI wait as numbers, its
  Project's Tracker from the status file (`null` when it names none), the
  Box image events, and each log's address, whether it is present, pruned or
  missing, and whether it reads as rows. It gives an `ETag` that covers the
  Events inputs, the status file and each of the Child's logs, and answers
  `If-None-Match` with `304`. An id that names no started Child is `404` with
  `{"error":"not-found"}`; with the Events database unreadable it is `503`.
- `/api/v0/history` answers History as JSON (the `History` schema of
  `/api/v0/openapi.json`), a page of the Children that have finished and, with
  `project` and not `failed`, that Project's Requests and pauses, as the
  Ledger's History lists them. It takes `project`, `failed`, `before`,
  `through` and `size` as the Ledger does, with the same rules. It gives an
  `ETag` and answers `If-None-Match` with `304`; with the Events database
  unreadable it is `503`. The Live view names the current `ETag` as
  `versions.history`, whatever the query, and carries for each running Child a
  `peek`, the last three lines of its Child log, or `null`.
- `/log<path>` serves a log file only when the Events database names it,
  read through the read model: a `children_v2` row's Child log or Pass logs,
  or an `events_v1` event's `childLog`, `passLog`, `passLogs` or `output`
  (such as a Box build's or a sweep's output). No Events file is read to
  decide. With the database missing or unavailable no log is served: the
  answer is `503` and its plain text says why. The request is compared as received
  against the percent-encoded form of each path the database gives; it is
  never decoded, joined or normalised, so no request, a traversal included,
  reaches a file the database did not name. Anything else is `404`. A file is
  served as `text/plain; charset=utf-8`; one that is not a regular file is
  `404`. A Pass log is served at the path the launcher reported, absolute or
  with `..` included, so the launcher's report decides which Pass log files
  are served.
  One `Range` request header is honoured, so a client can follow a log by
  asking only for bytes it has not seen. `bytes=N-` answers `206` with the
  bytes from N to the end and `Content-Range: bytes N-<last>/<length>`;
  `bytes=-N` answers `206` with the last N bytes, the whole log when N exceeds
  it. A start at or past the file's length, any suffix on an empty log
  included, answers `416` with `Content-Range: bytes */<length>`. Any other
  `Range` form (a closed range such as `bytes=0-4`, several ranges, another
  unit, `bytes=-0`) is ignored and the whole file is served `200`. The range
  is a header, so the path is compared as received all the same and a path
  the database does not name is `404`. A `Log-View: readable` header
  beside an honoured range asks for the range's readable rows instead of its
  bytes: `206` as `text/html; charset=utf-8`, one escaped `<li data-kind="<kind>">` per row by
  the readable view's rules, a line that is not JSON shown as written. Its
  `Content-Range` still counts raw bytes and ends at the last whole line's
  newline, so the next range starts on a line boundary; a `bytes=-N` range
  starts at the next whole line, as the page's own tail does. A range holding
  no whole line yet answers `416` with `Content-Range: bytes */<length>`, as no
  new bytes. A ranged answer carries `Vary: Log-View`, as its body differs by
  that header. Without an honoured range the header changes nothing. `HEAD`
  answers the same headers with no body.
- A log that is absent is shown as `pruned` or `missing`. A Child log is
  `pruned` when `katabatic.logRemoval` is set in the status file and the
  newest event naming it is older than `logRemoval.days`; any other absent
  Child log is `missing`. A Pass log absent is always `missing`: Katabatic
  never removes Pass logs. `pruned` says only that removal could have taken
  the log by its age: one deleted by hand once that old, before removal next
  runs at the first event of a UTC day, or one removal never looks at
  (a Project no longer in the description), is shown `pruned` as well.
- It reads the files by their Published surfaces and ignores a field it does
  not know. A status file or an event whose `schema` is not the marker
  it was built for (`1`), or that does not parse, is shown as written with
  why, not interpreted, and so is an Events database that cannot be read. With no status file, the pages say Katabatic may not
  have run yet.
- There is no authentication and no per-Project visibility: anyone who can
  reach the address sees every Project, whether or not actions are on.

Actions are off unless `dashboard.actions.enable` is set. Off, no page offers
an action, a `POST` to one under `/api/v0` is answered `403` and any other `POST`
`405`. On, there is an abort,
made on a Running card on the Ledger, and four actions on a Project, each
offered on its card on the Projects page. All are the app's own buttons, which
ask under `/api/v0` (below) and say what came of it in place, without moving
the page:

- Each Running card ends its run line, after the timer, with an abort button, a
  trash can glyph drawn like the Project actions' below, named `Abort` for a
  screen reader. It sits over the card's link so pressing it never follows
  the link. Abort is asked in two steps. The first, pressing the glyph, sends
  nothing: it opens a modal dialog that warns the Child "stops mid-work,
  cleans up its Boxes and hands the issue back for another run. This can't be
  taken back." and offers `Abort this Child` and `Cancel`. Only `Abort this
  Child` sends `POST /api/v0/abort` with the Child's identity as `child`.
  Escape or `Cancel` shuts the dialog and returns focus to the glyph, and a
  refresh leaves an open dialog open; a Child that finishes takes its dialog
  with its card. The glyph is not disabled while Katabatic is not running, as
  the Live view does not say whether it runs: confirming then says so in the
  mark below.
- A status region under the card, announced as its text changes, follows the
  Request, with `<id>` the Child's identity: `Asking Katabatic to abort Child
  <id>.` at once, `Request to abort Child <id> written. Waiting for Katabatic
  to take it up.` once the Request is written, then, from the Events database,
  `Aborting Child <id>: Katabatic took up the request to abort it.` or
  `Katabatic refused the request to abort Child <id>.` with the reason in
  words. A Request nothing answers within the `maxAge` it was accepted with is
  shown stale (`Katabatic did not answer the request to abort Child <id> in
  time. It may not be running; try again.`), which is not a refusal. An ask
  that could not be made says why in the mark (`Could not ask Katabatic to
  abort Child <id>.` and the reason, such as that Katabatic is not running or
  that the page is out of date). Nothing before Katabatic takes the Request up
  says the Child is aborting. While the mark is pending the glyph stays where
  it is, marked unavailable, so keyboard focus is not lost, and asks nothing
  more. The mark stays until the next abort of that Child or until the page is
  left, and a reload drops it.
- A Project's card on the Projects page offers the four as text and glyph
  buttons: `Check for work now` (`↻`, a circular arrow) to every Project, a
  disabled one too, `Try again now` (`⏭`, skip forward) only while it is
  Backing off (see A check now and A try again), `Pause` and `Resume`. `Pause`
  comes with a text field, `Pause for`, taking a whole
  number of `s`, `m`, `h` or `d`, such as `2h` (or bare seconds), as `katabatic
  pause` does; left empty it is the longest pause the description allows. The
  field and `Pause` are replaced by `Resume` while the Project is Paused, and a
  disabled Project offers neither. They ask under `/api/v0` and write what
  came of it in place, without moving the page. While an action waits on an answer its button stays where it is,
  marked unavailable, so keyboard focus is not lost; Enter in the length's
  field pauses; what was typed is kept until the pause is made and when it is
  refused.
- `↻` and `⏭` are Requests, written as the abort's is. While Katabatic is not
  running they are still offered and the ask is refused, and says so in place
  (see below), as the abort's does. Pause and Resume are not Requests: they write and
  remove the pause file as `katabatic pause` and `resume` do (see The pause and
  resume commands), with origin `{"via": "dashboard"}`, from the Applied
  build's description. They work whether or not Katabatic runs, so they are
  never refused for it. What the commands refuse is refused alike, with `400`
  and `{"error":"refused","refused":"<reason>"}` (below), which the app puts
  into words: a Project that is disabled or not declared. `409`
  `{"error":"no-description"}` is for no Applied build to read, and `500`
  `{"error":"cannot-write"}` for a file that cannot be written or removed. A `resume` of a Project
  that was not Paused is not an error.
- With a non-loopback `dashboard.listenAddress`, the Dashboard exits 1 at start
  unless `dashboard.actions.behindAuthenticatingProxy` is also set, saying
  that it would offer write access to anyone who can reach the address.
  The check is made on the address actually bound, so an inherited
  `--listener` is held to it too. The Dashboard has no authentication of its
  own; the setting only records that a proxy supplies it.
- A `POST` to an action under `/api/v0` is held to the same address rules,
  and also needs a JSON content type and the page's token in an
  `X-Katabatic-Token` header, so a plain form from another site cannot make
  it. It is turned away with a typed reason in JSON rather than a sentence,
  and with actions off it is answered `403`. A `POST` to `/api/v0/check-now`,
  `/try-again` or `/abort` that writes a Request answers `202` with the
  Request's `id` and its `maxAge`, the Applied build's `requests.maxAge` in
  whole seconds, which is how long the page waits for an answer before it
  calls the Request stale. A `POST` to `/api/v0/pause` takes the Project and
  an optional `length`, written as for `katabatic pause`; absent or `null`, it
  is the longest pause the description allows. A `length` that does not parse
  is refused with `not-a-length`, beside the reasons `undeclared`,
  `disabled`, `too-long` and `ends-too-far`. A `POST` to `/api/v0/pause` or
  `/resume` that is done answers `200` with the Project and the `pause` it has
  now (`null` for none).
- A `POST` to an action is checked before anything is written, in this order,
  and turned away with `{"error":"<word>"}`: `403` `actions-off` when actions
  are off; `403` `other-origin` when it names neither `Origin` nor `Referer`
  (the first is used when both are sent), or the one it names is not the host
  and port of its `Host` header, or, unless
  `dashboard.actions.behindAuthenticatingProxy` is set, that `Host` is not
  loopback (`localhost`, `127.x.x.x` or `[::1]`), which keeps a page of another
  domain rebound to the Dashboard's address from being the same origin; `415`
  `not-json` for a content type that is not JSON; `403` `no-token` for no token
  and `403` `stale-page` for one that is not the page's. Then `400` `no-length`
  for a body with no `Content-Length`, `413` `too-large` for one over 4096
  bytes, and `400` `bad-body` for one that does not arrive, is not JSON or
  names no `child` (an abort) or no `project` (the rest). For a Request, then
  `409` `not-running` when no Katabatic holds the State root lock, as the
  commands say; and `500` `cannot-tell` when that cannot be told or
  `cannot-write` when the Request cannot be written. A `POST` to any address
  below `/api/v0` that is not one of the five actions is answered `405`
  `{"error":"method-not-allowed"}`.
- A proxy in front of the Dashboard must pass on the browser's `Host` header.
  One that rewrites `Host` to the Dashboard's own address makes every `POST`
  fail the same-origin check with `403`, as the browser's `Origin` names the
  public host.
- The token is random, read from `/dev/urandom` once when the Dashboard starts
  and put in each page the app draws, for it to send; a Dashboard that cannot
  read it exits 1.
  A new build's Dashboard, which replaces the old one in the same process, makes
  a new token, so a page loaded before the replacement is answered `403` until
  it is reloaded.
- An accepted `POST` to `/api/v0/abort`, `/check-now` or `/try-again` writes a
  Request of that kind with the library function the command uses, and origin
  `{"via": "dashboard"}`, so the Events page says it was `made on the
  Dashboard`. Katabatic takes the Request up as for the command (see The abort
  command), so it waits for the next tick of the link watcher. An accepted
  `/pause` or `/resume` writes no Request; a pause made on the Dashboard reads
  `made on the Dashboard` in the sentence of its `paused` event, as a Request
  does.
- The app tells what became of an ask in a status region on the card it was
  asked on, announced as its text changes: a Running card's for an abort
  (above), and for a Project, in these words, the Project's card's on the
  Projects page. A check or a try again shows `Asking Katabatic to <do it>.` at once,
  `Request to <do it> written. Waiting for Katabatic to take it up.` once the
  Request is written, then, from the Events database, `Katabatic took up the
  request to <do it>.` or `Katabatic refused the request to <do it>.` with the
  reason in words. A Request nothing answers within the `maxAge` it was
  accepted with is shown stale (`Katabatic did not answer the request ... in
  time. It may not be running; try again.`), which is not a refusal. A Request
  that could not be written says why in place, as does a pause that was
  refused or could not be written (a length that is not a length, a page
  that is out of date, no Katabatic running for a Request). A pause or a
  resume says `Pausing <project>.` or `Resuming <project>.` while it waits,
  and when the answer arrives the card shows the new state at once, from the
  answer, until a Live view that came after the answer says the same, a
  second such view has come, or three seconds have passed. The cover only
  bridges a poll already under way when the answer arrived, as the Live view
  reads the pause file itself; it leaves no mark. A mark stays
  beside the controls until the next action on that Project or until the page
  is left, and a reload drops it.

Run from a build, the Dashboard follows the Applied build:

- It reads the Applied-build link at start and then every
  `appliedBuild.checkInterval`, the setting Katabatic uses. A link that cannot
  be resolved is not a move.
- When the link names another build, it prints `katabatic-dashboard: replacing
  itself with <build>` and replaces itself in the same process with that
  build's `bin/katabatic-dashboard`, handing over the listening socket as the
  internal `--listener <fd>`. Connections waiting to be accepted are served by
  the new build, so at most a request in flight is lost. The new build prints
  its `serving <addr>` line again.
- If the new build's `dashboard.listenAddress` differs, the new build binds
  that address instead. An explicit `--listen` is passed on; a request for port
  0 keeps the port the socket already has.
- If the exec fails, it prints `katabatic-dashboard: cannot replace itself
  with <build>: <error>` on stderr and keeps serving the old build. It does not
  try that build again until the link names another one.

#### Stopping

SIGTERM or SIGINT stops the program. The first signal writes the `stopping`
event. When it comes during the wait to replace the program, it writes
`replacement-cancelled` first, so the next start runs the Applied build. The
program then starts nothing more. A start whose credential read finishes after
the signal starts nothing, and the stop does not wait for the read. The core
still hears a recover settle and the end of a Box build or Runtime check, so
the outcome is written, but it starts nothing.

The first signal also sends each live Child its first stop request, the drain.
The second signal sends the abort, and later signals send nothing. Only the
abort starts the `child.abortWait` bound: after a single signal a draining
Child keeps the program running, unbounded, until it ends. The program exits 0
once no Child is live and no Errand is out (a probe, a late-merge sweep, a Box
build or a Runtime check). It stops waiting for a Child that reports
`DidNotStop`, and that Child keeps its record. It does not wait for a leftover
Child either (see The start without a Handoff), and its record stays for the
next start. One that ends meanwhile is still written as
`leftover-child-ended`, and its record is removed.

While stopping, the program still writes claims, Boxes, reports and ends as
events. It writes nothing for a probe's reading or a sweep's answer that
arrives then. A handler catches the signals; they are not blocked, because a
launcher inherits a blocked signal mask.

#### The home-manager module

The flake exports `homeModules.default`
(`nix/home-manager/default.nix`). It has three options:

- `services.katabatic.enable`.
- `services.katabatic.dashboard.enable`, off by default and effective only with
  `services.katabatic.enable`. It adds the Dashboard's own service, below.
- `services.katabatic.stateRoot`, which defaults to
  `${config.xdg.stateHome}/katabatic`: the XDG rule of "Choosing the State
  root" for the home-manager user. It must be an absolute path; a relative one
  fails the configuration. It is always passed to the program as
  `--state-root`, so the service and the operator's commands agree when given
  the same root. The default is worked out from `xdg.stateHome` when the
  configuration is built, not from the shell's `XDG_STATE_HOME` at run time; if
  the two differ (for example `XDG_STATE_HOME` set outside home-manager), the
  operator's commands choose another State root unless given the same
  `--state-root`.

On Linux, enabled, it sets up the systemd user unit `katabatic.service`,
`WantedBy=default.target`, with these properties:

- `ExecStart` runs `<state root>/applied/bin/katabatic run --state-root
  <state root>` through the Applied-build link, so a restart always runs the
  Applied build.
- `Restart=on-failure`: a clean exit 0, as after a stop, is not restarted.
  systemd's default start rate limit (5 starts within 10 seconds) still
  applies, so an Applied build that keeps crashing at once leaves the unit
  failed until the operator runs `systemctl --user reset-failed katabatic` and
  starts it again.
- `KillMode=process`: a stop sends SIGTERM to the Katabatic process alone,
  so it is a drain. A launcher runs in its own process group (see "Ending a
  run"), and a control-group stop would reach it.
- `TimeoutStopSec=infinity`: systemd's default is 90 seconds, then SIGKILL.
- `ConditionPathExists=<state root>/applied`: with no Applied-build link the
  start is skipped without the unit failing, so installing the module before
  the first Apply is harmless. A skipped start is not retried: after the first
  Apply the operator starts the unit with `systemctl --user start katabatic`
  (otherwise it starts at the next login, or at boot with lingering).
- No `User=`: nothing runs as root and no account is created.
- The paths in `ExecStart` are quoted and `%` is escaped (also in the
  condition). A State root containing `"`, `\`, `$` or a line break fails the
  configuration rather than reach systemd altered.

The module names no Katabatic package and no build of the Configuration
flake, so switching the home-manager configuration never Applies anything (on
macOS a switch can still restart Katabatic, as described below). The
program comes only from the Applied build, and the module puts no Katabatic
program on the search path; it installs `sqlite3` from Katabatic's own
nixpkgs, to query the Events database. The operator Applies a build with
`<build>/bin/katabatic apply <build> --state-root <state root>` and asks for
status with
`<state root>/applied/bin/katabatic status --state-root <state root>`; the
option description says the same.

With `services.katabatic.dashboard.enable`, on Linux it also sets up the
systemd user unit `katabatic-dashboard.service`, `WantedBy=default.target`:

- `ExecStart` runs `<state root>/applied/bin/katabatic-dashboard --state-root
  <state root>` through the Applied-build link. No `--listen` is passed: the
  address is the Applied build's `dashboard.listenAddress`. The Dashboard
  replaces itself when the link moves, so Apply needs no restart of the unit.
- `Restart=on-failure`.
- `ConditionPathExists=<state root>/applied`, as for `katabatic.service`: with
  no link the start is skipped without failing, and not retried.
- It is a unit apart from Katabatic's, quoted and escaped the same way.

The unit starts at boot only when lingering is enabled for the user
(`loginctl enable-linger <user>`). That is the operator's act; the module does
not enable it.

Not verified (#183): what systemd does with a crashed unit's Children. Under
`KillMode=process` it sends the stop signal only to the main process and
leaves the rest of the control group alone. When the main process dies, the
remaining processes stay in the unit's cgroup. Whether the next start of the
unit then finds and ends them as "The start without a Handoff" describes has
not been tested: no check runs systemd.

On macOS, enabled, it sets up the launchd user agent
`org.nix-community.home.katabatic` in the `gui` domain, with these
properties:

- `ProgramArguments` is `/bin/sh -c` with a script that exits 0 when
  `<state root>/applied` does not exist and otherwise `exec`s
  `<state root>/applied/bin/katabatic run --state-root <state root>`. The
  State root is passed to the script as an argument, not written into the
  script text, so it needs no quoting. `exec` makes Katabatic the job's
  process, so a stop signal reaches it and not a shell. Going through the
  link means a restart always runs the Applied build.
- `KeepAlive` is `SuccessfulExit=false`: the agent is restarted only after a
  failure. A clean exit 0, as after a stop or from the gate above, is not
  restarted. launchd throttles respawns (its default is 10 seconds between
  starts), so an Applied build that keeps crashing at once does not spin.
- `RunAtLoad` and `LimitLoadToSessionType=Aqua`: the agent starts at login
  at the screen, not on an SSH login.
- `AbandonProcessGroup`: when Katabatic ends, launchd does not kill what is
  left of the job's process group. A launcher runs in its own process group
  anyway (see "Ending a run"), but a Child must not be ended by the
  supervisor.
- `ExitTimeOut=0`: launchd's default is 20 seconds between its stop signal
  and SIGKILL. Zero is no limit, as a drain has none.
- No `UserName` and no `EnvironmentVariables`: nothing runs as root, no
  account is created and the program reads nothing the supervisor sets.
- The State root restriction above (no `"`, `\`, `$` or line break) applies
  here too, though the agent would take such a root as an argument.

With no Applied-build link the start exits 0 without running anything, so
installing the module before the first Apply is harmless. That exit is not
retried: after the first Apply the operator starts the agent with
`launchctl kickstart gui/$(id -u)/org.nix-community.home.katabatic`
(otherwise it starts at the next login). The gate is a shell guard and not a
launchd condition because launchd has no start precondition, and `KeepAlive`
`PathState` is ORed with `SuccessfulExit`, so it would not gate a start.

Standalone home-manager, the shape the flake checks build, rewrites the
arguments in the installed plist to
`/bin/sh -c "/bin/wait4path /nix/store && exec /bin/sh <certificate wrapper>
<the arguments above>"`. Under nix-darwin with no `NIX_SSL_CERT_FILE` set
there is no certificate wrapper; no check covers that shape. `/bin/wait4path` waits for the Nix store, so the link
gate does not run before the store is mounted. The wrapper is a script in the
store that sets `NIX_SSL_CERT_FILE` unless `NIX_SSL_CERT_FILE` or
`SSL_CERT_FILE` is already set. Both `exec`, so Katabatic and every Child
inherit `NIX_SSL_CERT_FILE`, and a Child built from nixpkgs (git, curl) uses
it. The systemd unit sets no environment.

The installed plist names the wrapper's store path, which the systemd unit's
`ExecStart` does not. A `home-manager switch` that changes the plist, as a
nixpkgs or home-manager bump that changes the wrapper does, boots the agent out
and bootstraps it again. That stops Katabatic as an ordinary first stop request
(SIGTERM, the drain; see "Stopping"). A switch that leaves the plist as it
was leaves Katabatic running.

With `services.katabatic.dashboard.enable`, on macOS it also sets up the
launchd user agent `org.nix-community.home.katabatic-dashboard`, by the same
rules: `/bin/sh -c` with a script that exits 0 without running anything when
`<state root>/applied` does not exist and otherwise `exec`s
`<state root>/applied/bin/katabatic-dashboard --state-root <state root>`;
`KeepAlive` `SuccessfulExit=false`; `RunAtLoad`; `LimitLoadToSessionType=Aqua`.
No `--listen` is passed. After the first Apply the operator starts it as for
Katabatic, with the agent's own label.

No launch daemon is defined or exported: an unattended Mac, one that runs
Katabatic with nobody logged in, is not supported in v1.

The program has no macOS special case. What follows comes from launchd and
the session, not from Katabatic:

- Katabatic stops at logout and starts again only at the next login at the
  screen, not on an SSH login.
- A logout reaches Katabatic as an ordinary first stop request (SIGTERM, the
  drain; see "Stopping"). The session then ends Katabatic and its Children,
  and the next start is "The start without a Handoff", which picks up those
  Children's issues as Stranded claims.
- Katabatic never starts, stops or configures the Runtime's virtual machine.
- It takes no power assertion and does not detect sleep. A Child cut short by
  sleep is an ordinary failure.

Not verified: what launchd does at the points below, because no check runs
launchd. The operator tries logout and a crash on a real Mac.

- How launchd handles a crashed agent's remaining processes under
  `AbandonProcessGroup`.
- Whether a stop signals only the job's process and not its process group.
- How long launchd waits between its stop signal and a kill at logout,
  whether `ExitTimeOut` applies then, and whether a Child's abort fits in it.
- That on macOS 26 and later a switch that changes the plist waits for the
  drain, which with `ExitTimeOut=0` lasts until every Child has finished, and
  then starts Katabatic again. This is read from home-manager's
  `bootout --wait`; if it holds, the switch blocks that long.
- Whether, before macOS 26, a switch that changes the plist starts the agent
  again while the old job is still draining. `bootout` does not wait there,
  and home-manager sleeps a second and bootstraps; whether that bootstrap
  succeeds is untested.

#### Plain unit files

For an operator without home-manager, the flake exports
`packages.<system>.katabatic-systemd-unit` (the file `katabatic.service`) and
`packages.<system>.katabatic-launchd-agent` (the file
`org.nix-community.home.katabatic.plist`), on every system. Both are rendered
from the home-manager module, with a placeholder State root, so they carry the
module's properties: its start gate, its stop rules and its restart rules.

Both name the XDG default State root, `$HOME/.local/state/katabatic`. In the
unit it is written `%h/.local/state/katabatic` (systemd's home specifier), in
the `ConditionPathExists` and twice in `ExecStart`. In the plist it is the last
quoted argument of the one `/bin/sh -c` script, written
`"$HOME/.local/state/katabatic"`; launchd expands no `$HOME`, the shell does,
and the root still reaches Katabatic as `--state-root`.

An operator whose State root is another (for example when `XDG_STATE_HOME` is
set, or a root of their choosing) changes it in every one of those places. The
rules of the module's option apply: the root is absolute and holds no `"`, `\`,
`$` or line break, and in the unit a literal `%` is written `%%`.

The unit goes to `~/.config/systemd/user/katabatic.service`, then
`systemctl --user daemon-reload` and `systemctl --user enable katabatic`. The
agent goes to `~/Library/LaunchAgents/org.nix-community.home.katabatic.plist`
and loads at the next login, or with
`launchctl bootstrap gui/$(id -u) <file>`. The file is copied, not linked to
its store path.

The plist differs from the one the module installs in one respect: it has
home-manager's `/bin/wait4path /nix/store && exec` prefix but not its
certificate wrapper (see "The home-manager module"). Katabatic and its Children
get no `NIX_SSL_CERT_FILE` from it, as under nix-darwin with none set. An
operator whose Children need it adds an `EnvironmentVariables` key to the plist
that sets `NIX_SSL_CERT_FILE` to a CA bundle. The plist keeps the module's Label, so it is the same launchd job and the
`launchctl kickstart` above applies to it. The unit has the module's name,
`katabatic.service`. Installing a plain file together with the module is not
supported, as they would be one job.

### Flake checks

`nix flake check` builds the Configuration from a fixture Consumer on Linux,
as the `packages.<system>.default` of a fixture Configuration flake. It checks
the description, including a Configuration built with a `revision` and one
without, the Tracker scope and Issue route under two trackers, and that the
credential rules include those a Consumer's own Driver row and Connector
declare, that a backend the harness does not use adds none, and that the
rules are unique. It checks that `tests/fixtures/description.json` and
`tests/fixtures/description-locations.json`, the second built from a
Configuration giving its programs as locations, which the reader's tests
read, match what the builder writes with store hashes
zeroed and katabatic's own version replaced by `VERSION`; on a mismatch the
check prints the built document to replace the fixture with. It checks that
the result holds an executable `bin/katabatic` that reads its own build's
description, and that the program refuses a truncated description naming the
build and the reason. It also checks that host programs ignore the Consumer's
overlay, that the Runtime comes from the Configuration, that the revision is
the Consumer's commit, that no Box is built, and that a Project name with
spaces or shell syntax reaches the result verbatim. It assembles the search
path the description gives the launcher and checks that the `bwrap`, `pasta`
and `sh` found on it are Katabatic's by default, that a declared bwrap program
and helper list replace them, and that a program given as a location is the
one found (`runner-programs-come-from-katabatic`). It checks that the shell
step `pasta` runs, given only that search path, starts and finds `bwrap`
(`pasta-chain-reaches-bwrap`). That check makes `pasta`'s exec itself, since
`pasta` cannot run in the Nix sandbox. It checks
that a declared bwrap program, helper list and Nix program reach the
description, each alone in its directory under its expected name: `bwrap` and
`nix` for those two, the helper's own `meta.mainProgram` for a helper
(`declared-programs-in-description`). It checks that a package with no
`meta.mainProgram`, a helper whose `meta.mainProgram` is not a plain file
name, a Nix path value, a relative path, a path under the Nix store, a
location with an empty, `.` or `..` component or a control character, or a
mistyped value fails naming the option (`bwrap-program-*`, `bwrap-helper-*`,
`nix-program-*`). It checks that a bwrap program, a helper and a Nix program
given as locations that do not exist build, that the description records each
location as given, and that each one's search-path directory holds only the
link to it (`programs-given-as-host-locations-link-only-themselves`). It
checks that none
of the three can be set on a Project entry (`bwrap-program-set-on-a-project`,
`bwrap-helpers-set-on-a-project`, `nix-program-set-on-a-project`).
It checks that each Project's search path takes the program of its own
Runtime, under the name spindrift runs and alone in its directory, with
Katabatic's `podman` and docker client by default and no helpers
(`runtime-programs-default-to-katabatics`), that a Runtime no enabled Project
uses changes nothing (`unused-runtime-programs-change-nothing`), and that a
`rancher` program given as a location links only itself
(`rancher-program-given-as-host-location-links-only-it`). A Project on
`rancher` with no `runtimes.rancher.program` fails naming the option, whether
the Runtime is its own or the host's, and before its Consumer flake is read
(`rancher-program-missing-for-host-runtime`,
`rancher-program-missing-for-project-runtime`,
`rancher-program-missing-before-consumer`), while an unused `rancher` with none
builds (`unused-rancher-without-location-builds`).
It checks
that each options error above names what to fix, that unusable Project names fail,
that the host timing and limit settings' defaults reach the description, that
changing one leaves the others at their defaults, and that a mistyped, zero or
negative value, or one set on a Project entry, fails naming the setting, that
`logRemoval`, `eventsRemoval` and `childrenRemoval` do the same, a mistyped
switch or a zero, negative or mistyped `days` failing naming the option
(`logRemoval-days-zero`, `-days-negative`, `-days-wrong-type`,
`-enable-wrong-type`, and the same for `eventsRemoval` and
`childrenRemoval`), that a
`checkInterval` below `probe.baseInterval` fails naming both and an equal one
builds, and
that the host Secrets file reaches the description and a relative, Nix path,
Nix store or mistyped one fails naming `secretsFile`
(`secrets-file-store-path` for the store). It checks that the extra variables
reach the description, `{}` when none (`configuration-extra-vars`), that a
name that is a spindrift setting fails naming it and the ways through
(`extra-var-spindrift-setting`), and that names the launcher always sets, or
that are not valid variable names, fail naming every one of them
(`extra-var-base-name`). It checks that a Project's own Secrets file
reaches the description as its location only, for a file that does not exist,
and is absent when unset (`configuration-project-secrets-file`), that a Nix
path value for it fails naming `projects.demo.secretsFile`
(`project-secrets-file-path-literal`), that so does a path under the Nix
store (`project-secrets-file-store-path`), and that `extraVars` set on a Project
entry fails as an unknown option (`extra-vars-per-project`). It checks that a
Project's `weight`, `cap`, `modelAccount`, `probe.idleCeiling` and
`awakeWindow`, and the host's `awakeWindow` and `timeZone`, reach the
description as set and with their defaults (`configuration-project-claims-default`,
`configuration-project-claims-set`, `configuration-project-idle-ceiling-default`,
`configuration-project-idle-ceiling-set`, `configuration-awake-window-default`,
`configuration-awake-window-set`, which has a span crossing midnight and one
with no `days`). A zero or negative `weight` or `cap`
(`project-weight-zero`, `project-weight-negative`, `project-cap-zero`,
`project-cap-negative`), a zero `probe.idleCeiling` (`project-idle-ceiling-zero`),
an empty `timeZone` (`time-zone-empty`), a `timeZone` that is not shaped like a name (`time-zone-not-a-name`) and an `awakeWindow` with a time of day
that is not `HH:MM` (`project-awake-window-start-past-the-day`,
`host-awake-window-end-without-leading-zero`,
`host-awake-window-start-not-a-time`), a day that is not a weekday
(`host-awake-window-day-not-a-weekday`) or an empty `days`
(`project-awake-window-days-empty`) fail naming the setting. A Project's idle
ceiling shorter than the host's fails naming the Project and the setting
(`project-idle-ceiling-shorter-than-host`), and builds when longer or equal; a
disabled Project's is not checked
(`configuration-disabled-project-idle-ceiling-not-checked`). An `awakeWindow`
with no `timeZone` fails on the host or an enabled Project
(`host-awake-window-without-time-zone`,
`project-awake-window-without-time-zone`), and a disabled Project's does not
(`configuration-disabled-project-awake-window-needs-no-time-zone`). It checks that the result holds a
git configuration with exactly the declared name and email, even ones that
need quoting, that the description names it, and that a missing `git.name` or
`git.email` fails naming the setting, also when a Consumer's flake would throw
first. It starts the fixture Consumer's launcher, which sets no identity, with
a home directory holding only an address rewrite, and checks that its own
`doctor` checks for a git name and email pass with the two git variables and
fail without them. It
checks that each Consumer failure above names the Project and the ways
through. Those failures are no export, `drivers` missing or not an attribute
set (`driver-named-no-drivers`, `driver-drivers-not-attrs`), no
`defaultDriver`, a `defaultDriver` missing from `drivers`, a throwing harness,
throwing outputs or export, credential names that throw, and a named Driver
that is not declared. The last is checked both in a spindrift-built Consumer
(`driver-named-undeclared-consumer`) and with Driver values that throw if read
(`driver-named-undeclared`). A disabled Project's Consumer flake is not
evaluated and the description lists it as disabled (`disabled-project-is-not-evaluated`,
`disabled-project-in-description`). A Consumer flake that names spindrift's local
backend as its Issue Tracker or its Code Forge fails the build
(`consumer-local-issue-tracker`, `consumer-local-code-forge`), and the same
Projects build once disabled (`local-backend-disabled-builds`). A Consumer
flake that sets `infra.registryProxyRoutesFile`, `forge.remoteURL` to a value
that starts with `-` or `ext::`, `git.baseBranch` to a value that starts with
`-`, or `nixBuilderImage` under an oci Runtime, fails the build too
(`consumer-registry-routes-file`, `consumer-forge-remote-url`,
`consumer-base-branch`, `consumer-nix-builder-image`, which also checks that
under bwrap the build succeeds and lists it). The same Consumer
builds with an empty routes file (`consumer-empty-registry-routes-file-builds`).
A Consumer flake with several Drivers runs its default one when `driver` is
unset (`driver-default-of-several`), a single Driver needs no name
(`driver-single-form`), a named Driver is the one built (`driver-named`), and a
broken Driver nobody runs does not fail the build
(`driver-unrun-broken-builds`). A Consumer flake that sets each kind of ignored
setting builds with each listed, the butler ones as not run and the Security
ones absent (`ignored-settings-recorded`), and its Project keeps the host's
Runtime and Pool size (`ignored-settings-not-honoured`); one that sets none
lists nothing (`ignored-settings-none`, and under an oci Runtime
`ignored-settings-none-oci`), and the Daemon app names spindrift writes for a
non-default Driver are not listed (`driver-named`), while a Consumer's own
Daemon app on its default Driver is listed
(`ignored-settings-default-driver-daemon-app`). A Project that names its own
Runtime builds on it while the host's stays in `host.runtime`
(`runtime-named`), and an unknown Runtime fails at the host or on a Project
(`runtime-mistyped`, `project-runtime-mistyped`), including on a disabled
Project (`disabled-project-runtime-mistyped`). A `bwrap` Project whose Consumer
flake sets `extraClosures` builds and lists it in `ignoredSettings`, as does
an oci Project that sets a bwrap-only knob, and a Project whose own Runtime
does not honour a setting (`unhonoured-setting-consumer`,
`unhonoured-setting-oci-consumer`, `unhonoured-setting-own-runtime`). One that
sets a network mode its Runtime does not honour or finds invalid fails, naming
the Project, the setting, the Runtime and the fit ways through, and the same
Project builds on its own Runtime (`unhonoured-network-mode-consumer`,
`invalid-network-mode-consumer`, `invalid-network-mode-own-runtime`), and a
network mode that is not a string
fails naming the Project (`non-string-network-mode-consumer`), as does a
remote URL or base branch that is not a string
(`non-string-forge-settings-consumer`). On a Darwin
system `bwrap` as the host's Runtime fails (`bwrap-runtime-on-darwin`), and an
enabled Project whose Runtime is `bwrap` fails
(`project-bwrap-runtime-on-darwin`), as does a rancher Project with no
program set (`project-rancher-runtime-on-darwin`). An enabled Project on podman
and one on docker evaluate there (`projects-on-darwin-evaluate`), as does one
on rancher with its program set to a location
(`rancher-project-on-darwin-evaluates`), and a non-`bwrap` host Runtime with
no enabled Project builds
(`podman-runtime-on-darwin-evaluates`). On Darwin a mistyped
`runtimes.bwrap.program` still fails (`bwrap-program-mistyped-on-darwin`), and a
bad Project name is reported before the Darwin failure
(`bad-project-name-before-darwin-check`). Two enabled Projects build a harness each
(`two-projects-build`), one Consumer flake under two names, both enabled,
fails naming both (`one-consumer-under-two-names`) and builds with one disabled
(`one-consumer-under-two-names-one-disabled`), and one failing Project fails
the whole build (`one-failing-project-fails-the-build`). Two enabled Projects on
one Issue Tracker scope fail when their Issue routes are identical
(`issue-route-identical`), name every clashing pair in one failure when three
overlap (`issue-route-every-pair-named`), fail when one route is empty
(`issue-route-one-empty`),
when one contains the other (`issue-route-contains-other`), or when the scopes
differ only in letter case (`issue-route-scope-case`). They also fail when
their Forgejo base URLs name one instance however spelled: in letter case or
with an unset one (`issue-route-same-instance-fails`), with the scheme's
default port (`issue-route-default-port-fails`), or with a trailing slash on a
URL that has no scheme (`issue-route-schemeless-slash-fails`). They build
when neither route contains the other (`issue-route-disjoint-builds`), when the
scopes differ (`issue-route-other-scope-builds`), when the Jira sites differ
(`issue-route-other-site-builds`), when the Forgejo paths differ in letter case
(`issue-route-other-path-builds`), or when one Project is disabled
(`issue-route-disabled-builds`). A Consumer reference that is
not a commit fails naming the Project and `projects.<name>.flake`, whether a
`path:` input (`consumer-not-a-commit-path`), a git tree with uncommitted
changes (`consumer-not-a-commit-dirty-git`) or a `rev` that is not a string
(`consumer-not-a-commit-null-rev`). An input at a commit builds with that
commit as the Pin, which `configuration-builds` asserts of the description's
`projects.demo.pin`. Moving one Project's Pin changes that Project's Pin in the
description and no other's (`pin-moves-with-its-own-commit`). A Consumer
flake with no export (`consumer-without-export`) or an export with no
`spindriftVersion` (`consumer-export-without-version`) fails as too old to be
managed, one outside the series fails naming the side that has to move, whether
older (`consumer-spindrift-older-series`) or newer
(`consumer-spindrift-newer-series`), and one newer within the series builds,
with its version in `consumerSpindriftVersion`
(`newer-spindrift-in-series-builds`). A driver argument or a `defaults` key
that Katabatic's spindrift does not take fails (`consumer-unknown-setting`,
`consumer-unknown-default-setting`). The home-manager module's unit is built
from real home-manager configurations with no Configuration flake build and no
Katabatic package in reach. Each check asserts every property above exactly
once, for the default State root, one following `xdg.stateHome` and one set
with a space (`home-manager-default-state-root`, `home-manager-xdg-state-home`,
`home-manager-state-root-with-space`); a stop that would signal anything but
Katabatic's own process, a stop time limit or a stop command fails them. A
root containing `%` must reach the unit as `%%`
(`home-manager-state-root-with-percent`), and one containing `"`, `\`, `$` or
a line break must fail the configuration
(`home-manager-state-root-rejects-systemd-syntax`).
The macOS agent is built from an aarch64-darwin home-manager configuration
evaluated on Linux, as no check has a darwin builder. The agent's arguments
are run as launchd would run them, against a temporary State root: without the
Applied-build link they must exit 0 and run nothing, and with it they must
leave one process that is Katabatic, run as `run --state-root <root>`, for a
plain root and for one with a space, a quote and a `%`
(`home-manager-launchd-agent-runs-through-link`,
`home-manager-launchd-agent-state-root-with-space`). The plist home-manager
renders is parsed and must hold exactly the keys above, with the label and the
`gui` domain, and a wrong, a missing or an extra key fails it. Its one store
path must be home-manager's certificate wrapper, which must `exec` exactly the
module's arguments (`home-manager-launchd-agent-plist`). The darwin
configuration defines no systemd unit and the Linux one no agent
(`home-manager-launchd-agent-only-on-darwin`). The flake exports nothing that
defines a launch daemon, and the darwin configuration writes nothing under
`LaunchDaemons` (`home-manager-no-launch-daemon`).
The plain systemd unit, with `%h` expanded to the check home, must be
byte-identical to the module's unit and pass the same property assertions
(`plain-systemd-unit`). Every key of the plain plist must equal
the module's installed plist, and its arguments must be the module's installed
arguments less the certificate wrapper, with `$HOME` expanded. Its script is
also run under `/bin/sh`, once for a plain home and once for a home with a
space, a quote and a `%`. Without the Applied-build link it exits 0. With the link,
it execs Katabatic in place of the launched process, with the arguments
`run --state-root $HOME/.local/state/katabatic` (`plain-launchd-agent`). Neither check runs a supervisor.
The starter template is checked: filled in, it builds
(`template-filled-in-builds`); unfilled, it fails naming `pool.size`
(`template-unfilled-names-pool-size`); and it carries exactly one comment
(`template-has-one-comment`). One Configuration flake is evaluated for Linux
with `bwrap` and for `aarch64-darwin` with `podman`, its Project enabled in
both (`configuration-evaluates-for-linux-and-macos`).
Every Nix file in
the repository must be formatted with nixfmt (`nix-format`); `nix fmt` formats
them all. Every Nix file must also be free of statix and deadnix findings
(`nix-lint`). CI runs the flake check as the `flake-check` job, which
reports on every pull request. The `macos` job runs only on a push to `main`.
It builds the program and its Dashboard on aarch64-darwin with
`nix build .#katabatic`, lints it with clippy and runs `cargo test`, without
the flake checks.

A pull request that changes only documentation, meaning files under `docs/`
and files ending in `.md` outside `nix/`, `src/`, `tests/`, `examples/` and
`.github/`, gets a `flake-check` run that passes without running
`nix flake check`. Other extensions, such as `.markdown`, run the full
check. The job cannot be path-filtered away, because the merge
gate would then wait for a required check that never reports.

A pull request that changes only the program, meaning files under `src/`
other than Nix files (which run the full check), Rust tests (`.rs`) under
`tests/` but not under `tests/fixtures/`, the Dashboard browser test
driver `nix/checks/browser/driver.py`, and documentation, builds only
the `program-checks` group
(`nix build .#checks.x86_64-linux.program-checks`), which skips
`nix flake check` and the evaluation of the other systems. The fixtures run
the full check, because two checks compare them with the builder's output.
The group, defined at the end of `nix/checks/default.nix`, holds
`configuration-builds`,
`result-holds-the-program`, `result-holds-the-dashboard`,
`result-applies-and-reports-like-the-program`,
`program-refuses-an-unreadable-description`, `launcher-base-vars-in-step`,
`dashboard-in-a-browser`, `dashboard-app-wording` and `dashboard-api-schema`.
Building the group builds the package, which catches a crate that builds
under cargo but not under Nix. A new check that runs the build's program or
Dashboard, or reads the crate's sources or `nix/checks/browser/driver.py`,
belongs in that group.

Any other change runs the full check: a Nix file, `flake.lock`, `Cargo.toml`,
`Cargo.lock`, the test fixtures, the examples, and `.github/`, classifiers
included. So does every push to `main`. The base branch's copies of
`.github/ci/docs-only` and `.github/ci/program-only` decide which case
applies, and `ci-docs-only` and `ci-program-only` pin their rules.

In the full case the job runs `nix flake check` on x86_64-linux, which builds
the checks, and then evaluates, without building, the packages, apps, dev
shells and formatter of aarch64-linux and aarch64-darwin with
`nix/eval-other-systems.nix`. A change that stops any of those from evaluating
fails the pull request, though this job builds only x86_64-linux. The aarch64-linux
checks are not evaluated, so a check broken only on aarch64-linux does not fail
the job; the checks are defined only on Linux, and the darwin rules of the
Configuration have their own checks on x86_64-linux. The Home Manager module and
the Configuration library are not per-system, so the x86_64-linux checks
exercise them. As with `nix flake check`, the contents of `legacyPackages` are
not evaluated. The same evaluation runs locally from the repository root and
needs no prior build:

```sh
nix eval --json --impure --expr 'import ./nix/eval-other-systems.nix (builtins.getFlake (toString ./.))' > /dev/null
```

`dashboard-in-a-browser`, on Linux only, starts the Dashboard over fixture State
roots and drives it in headless Chromium with Playwright, both from nixpkgs. On
the Ledger it checks that the page loads at 320 pixels wide with reduced motion
and has one top-level heading and named sections there, that a Slot taken
between refreshes shows without a reload, that focus on a link survives a
timed refresh, that a refresh leaves unchanged cards and rows alone while their
siblings change, that a Child starting or finishing inserts or removes only its
own Running card, that a Slot taken and freed replaces only its own card, that
a Slot card crossfades in place as a Child takes or leaves its Slot while a
change of work alone does not fade it, that nothing fades on the first draw or
on a return to the Ledger, that with reduced motion a Slot card swaps at once,
that a Running card whose log changes does not fade, that a Running card's link
covers its line and not its peek, that an open Running card's peek is
hidden until its logs are gone, that History loads older Children as the
reader scrolls, that a
Running card opens its Child's logs beneath it without a reload and `Close` or
the card's link shuts them, that opening and closing them draw like a shade
while a refresh, a move off the Ledger, a page loaded with a Child open or
reduced motion draws none, that closing a Running card with a peek draws its
logs down into it without the card dipping or jumping, its log view's edge
and `Close` link holding still, its lines landing on the peek's and
crossfading with them when they differ, that opening one grows the peek into
its logs without the card dipping, its log view's edges and tabs landing where
they rest, a close partway through starting from where the open got to, and a
History row or a card with no peek opening as a shade does, that a Slot
card's click glides the page to the open
Child's Running card, its top at the window's top, and focuses the open logs,
that with reduced motion it jumps, that a reader's
scroll before the logs arrive cancels it, that opening from a Running card
keeps the scroll where it was, that the open log follows its file as it grows,
that a bookmarked `open` opens its Child while an unknown one opens nothing,
and that loading the Ledger with `open` does not scroll.
With actions off it checks that the Ledger offers no control and carries no
token. With actions on it checks that Abort opens its dialog modally and sends
nothing until `Abort this Child` is pressed, that Escape and `Cancel` return
focus to the glyph, that a timed refresh leaves an open dialog open with focus
inside it, that a Child finishing takes its dialog with its card, that the glyph
is reached, opened and confirmed by keyboard and stays at the end of a wrapped
run line at 320 pixels, and that the card's mark is announced and follows the
Request: pending at once with the glyph unavailable, then taken up, refused with
its reason or stale, with a failed ask's reason shown too, while Katabatic is
not running included.

On narrow screens it checks that History and Events do not scroll sideways at
320 pixels and that History and Events wrap their cells instead of cutting text off (at 320 and
1280 pixels, under the text spacing of WCAG 1.4.12). It also checks that every
header control on the Ledger, Events and Projects pages is reachable at 320
pixels, with and without a status file.

On the Events page it checks that a filter link moves the
page without a reload, that Events loads older events as the reader scrolls, that Back and Forward show a still-current page at once
and hold one whose list version has moved until its fresh copy arrives, that a
quick Back and Forward leaves the page where it is, that the scroll position
comes back on Back and after a reload, that a link is fetched ahead of its
click on a resting pointer, on focus and on press, that the progress bar shows
only after 300 ms and pulses only without reduced motion, that focus lands on
the heading after a change and the page is usable by keyboard alone, and that a
modified click on a Look link is left to the browser.
On the Projects page it checks that moving between Projects
and Events is in place and that Back and Forward follow, that a pause written
to a Project shows without a reload, that the page has one top-level heading
and named sections at 320 pixels, and that a settings block's `Copy` puts its
flake text on the clipboard and says so for a moment. With actions on it also
checks that a check now and a try again show their mark at once, announced, then
taken up, refused with its reason or stale, and that a pause with a typed length
and a resume show the new state as the answer arrives, that a bad length, a
page out of date and a pause that cannot be written say so in place, that
keyboard focus stays on a waiting control, that a half-typed length survives
the page's updates, and that a disabled Project offers neither pause nor resume.
On a Child's page it checks that following a Child's link from the Events page
is in place and that its open log follows appended lines, that a Pass log read
as rows appends a row as the log grows, that the page has one top-level heading
and named sections at 320 pixels, and that a Child the Dashboard has no record
of is answered `404` with the app's `Not found` page.
It also checks that an address with no page is answered `404` with the app's
`Not found` page, which asks for no Events list, and that its Look links stay on
the host.
It is not part of `cargo test`. Run it on its own with:

```sh
nix build .#checks.x86_64-linux.dashboard-in-a-browser -L
```

The check runs its tests in parallel across worker processes, each with its own
Chromium. Each test still prints its own `ok:` or `FAILED:` line, a failure with
its traceback, whole as the test finishes, so the lines come in the order the
tests finish, not the order of the list. The check fails if any test fails, and
a test whose worker process dies is reported `FAILED` and the worker replaced.
A worker that dies before it is given any test is not replaced, and tests left
with no worker to run them are reported `FAILED`.
What a test's Dashboards and browsers write is printed with that test's report.
With four workers a full run takes about two minutes once the package is built.
The check first runs the scheduler's own self-tests, `driver.py
--check-scheduler`, which need no browser.

The worker count is `KATABATIC_BROWSER_JOBS` when it is set. Otherwise it is
the build's cores, `NIX_BUILD_CORES` or, when that is unset or 0, the machine's
CPU count, capped at 8. It is never more than the tests selected, and
`KATABATIC_BROWSER_JOBS=1` runs them one at a time. The `run` script below
reads the same variable.

A new test is a `test_...(harness)` function in `nix/checks/browser/driver.py`,
added to its `TESTS` list. Because tests run at the same time and in any order,
a test must not depend on another's state or on running alone. Each gets its own
Harness, scratch directory and Dashboard on a free port. The check always runs
the whole list.

To iterate on one test, run `bash nix/checks/browser/run` from the flake's dev
shell (`nix develop`, or the `ci` shell) with the names of the tests to run,
each an exact test function name. It goes through `bash` because the script's
`/usr/bin/env` shebang does not resolve where there is no `/usr/bin`, such as
inside a Box:

```sh
bash nix/checks/browser/run test_the_ledger_loads_at_320_pixels_with_reduced_motion
```

It builds the Dashboard with `cargo build --bin katabatic-dashboard`, so
`build.rs` type-checks the app's TypeScript as the package build does, and after
a one-line Dashboard edit only the crate recompiles, so the first test starts
within seconds. It prints the same `ok:` and `FAILED:` lines as the
full run and exits 1 when any test fails. A name that matches no test is
reported as `unknown test: <name>`, and a run with no names prints its usage;
both exit 2 before any test runs. The driver's Python, Playwright and Chromium
are the check's own, from `nix/checks/browser/environment.nix`, and `nix build`
fetches them on first use, so nothing is added to the dev shells. `run` is for
iterating and does not replace the check.

The job caches the Nix store, keyed on the runner OS and a hash of
`flake.lock` and every `.nix` file. When the key misses, the job restores the
newest cache with the same OS prefix, searching the run's own ref first and
then the base branch, so a pull request's first run restores the one `main`
saved, and builds only what changed. A change to `flake.lock`, such as moving
the spindrift pin, or to any `.nix` file therefore misses the key. Before
saving, the job collects every store path the run did not root. It roots
the checks it built (only the `program-checks` group in a program-only run)
and the flake inputs, while `keep-outputs` keeps the outputs they
were built from, so an entry holds only what the current pins need rather than
every earlier pin's closures. A run that hits the key skips the rooting, since
it saves nothing. Any successful run whose key missed saves a cache scoped to
its ref, and every run deletes that ref's older caches. A pin move therefore
rebuilds spindrift on the pull request's first run, its next run restores that
cache, and `main` builds once more after the merge. Nothing deletes a pull
request's cache once it merges or closes; GitHub evicts it after 7 days
unused, or sooner, least recently used first, if the repository nears its 10
GB limit. A change to the Rust sources does not change the key, so the checks
built from the crate are rebuilt on every run. A documentation-only run
neither restores, saves nor deletes a cache.

The Preact advisories workflow, `.github/workflows/preact-advisories.yml`,
stands apart from CI. It runs daily and on demand, reads the flake's
Preact version with `nix eval --raw .#preact.version`, and runs
`.github/ci/preact-advisories` on it. The script asks GitHub's advisory
database about that version and exits 1 when a published advisory covers it,
and 3 when `gh` cannot answer, so an outage is not read as "no
advisories". A manual run can name another version in its `version` input;
10.26.5, covered by GHSA-36hm-qxxp-pg3m, shows the failure.
`ci-preact-advisories` pins the script's answers.
