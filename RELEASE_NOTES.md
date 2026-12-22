# Release notes

Katabatic runs spindrift work for several Projects on one host, filling a
single shared Pool of Slots. These notes are for operators who want to know
what each version changed without reading every commit. For the full
commit-level record, see [`CHANGELOG.md`](CHANGELOG.md).

A bullet tagged **⚠ Breaking** is a change that may need something changed on
your end, depending on how you use Katabatic. It won't affect everyone.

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
