---
status: accepted
---

# Every Apply replaces the running program in place

Applying a configuration change must never cost a running Child, and the
Katabatic program is pinned by the same Configuration flake as its settings, so
a build is one result holding both. Katabatic therefore takes in every Applied
build the same way: it finishes its current starting turn, then replaces itself
with the new build's program in the same process, passing its Children and
their report pipes across in a Handoff. A prompt edit, a new Project and an
upgrade of Katabatic itself all take this one path, and nothing is ever re-read
live.

Apply itself is a change to one fact on disk. It runs the new build's
self-check, which confirms the build can read its configuration and the Handoff
of the Katabatic now running, and only then moves the record of the Applied
build under the State root. The running Katabatic notices the record moved and
replaces itself; Apply sends it nothing. Rolling back is the same act pointed
at an earlier build.

## Considered Options

- **Re-read configuration live, and replace the program only when Katabatic
  itself changed.** Cheaper per Apply, but two paths to specify and test, the
  rarely used one being the dangerous one, and a running program can be handed
  a configuration written for a newer one.
- **Detach Children so any Katabatic can re-adopt them from state on disk.**
  Also survives a crash, but a new process cannot collect a detached Child's
  exit status or report pipe unless spindrift's launcher changes how it
  reports. Wanted eventually; ruled out of v1.
- **Have Apply message the running Katabatic over a socket or signal.** An
  immediate answer, at the price of a command channel into the unattended loop
  and a second behaviour when nothing is running.
- **Record the Applied build in the host's NixOS or nix-darwin configuration.**
  Has no form on other Linux hosts and makes the supervisor perform the Apply,
  which cuts against keeping Children across it. Wanted later as an addition,
  not a replacement.

## Consequences

- The Handoff is exercised on every Apply, not only on upgrades, and program
  and configuration can never be mismatched.
- Katabatic needs no supervisor to Apply and never detects one: the same
  mechanism works in a terminal, under systemd and under launchd.
- A Katabatic that dies without a Handoff loses its Children. The next start
  finds them from its own record and ends them cleanly before it fills a Slot,
  so a Child never runs uncounted against the Pool.
- The record of the Applied build protects only that build from garbage
  collection. Katabatic separately protects each older build that still has a
  running Child, until that build's last Child exits.
- The Dashboard comes from the same build and replaces itself when the Applied
  build changes, so the reader is never older than the writer.
