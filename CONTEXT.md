# Katabatic

Katabatic schedules work across several Projects on one host. It borrows
spindrift's language wherever the concept is the same; this glossary holds
only what katabatic adds or narrows.

## Language

**Katabatic**:
The unattended driving loop one level above spindrift: one process on one
host that owns the only Slots there and fills them from every Project's work.
Complementary to spindrift's own Daemon, which stays the choice for a single
Consumer flake.
_Avoid_: super-daemon, meta-daemon, orchestrator (spindrift's in-box review
role), supervisor.

**Project**:
One named thing Katabatic manages: an entry in its configuration that points
at exactly one spindrift Consumer flake and carries whatever the host imposes
on it. The name is its identity, so one Consumer flake under two names is two
Projects. Distinct from the Consumer flake, which an operator writes and which
exists whether or not Katabatic manages it, and from the Target repo, of which
a Project may work several.
_Avoid_: Consumer, managed Consumer, tenant, repo, spindrift flake (reads as
spindrift's own flake), Jira project (a Tracker scope).

**Pin**:
The commit of a Project's Consumer flake that Katabatic's lock file records.
A Project runs at its Pin and nowhere else. Only the operator moves it, by
updating the lock file; Katabatic never follows a Consumer flake by itself.
_Avoid_: tip, revision (spindrift's stamp on a harness), version.

**Slot**:
One unit of host-wide dispatch concurrency, held by Katabatic and shared by
every Project. A busy Slot holds exactly one Child.
_Avoid_: worker, runner, per-project slot.

**Pool**:
All of Katabatic's Slots on the host, sized by one number the operator
declares. There is exactly one, and no Project owns any part of it.
_Avoid_: slot pool per project, fleet, capacity, `MAX_PARALLEL` (a Consumer
flake's setting for a standalone run, which Katabatic ignores).

**Weight**:
A Project's relative claim on the Pool while Projects compete for Slots. It
sets a share, never a reservation: an idle Project's share goes to the others.
_Avoid_: priority (spindrift's issue labels), tier, quota.

**Cap**:
The most Children a Project may have running at once, however free the Pool
is. Declared by the host operator, not by the Consumer flake.
_Avoid_: limit, quota, `MAX_PARALLEL`, reservation.

**Child**:
The single launcher invocation that fills a Slot, started on behalf of one
Project. Katabatic supervises it; it never runs a Box itself. The shorter
launcher invocations Katabatic makes for a Project without filling a Slot,
such as asking for its Demand, are not Children.
_Avoid_: runner (spindrift's Box isolation seam), job, worker.

**Secrets file**:
A file outside the Nix store, named in Katabatic's configuration, that holds
credential values as plain data. One is host-wide and offered to every
Project; a Project may name its own, whose values win. A Project receives
only the credentials its Consumer flake needs.
_Avoid_: `harness.env` (spindrift's sourced shell file, which Katabatic never
reads), env file, credential command.

**Held**:
The state of an enabled Project for which Katabatic starts nothing new
because something it needs is missing, such as a credential. Its running
Children continue, and the hold ends by itself once the cause is fixed.
Distinct from a disabled Project, which the operator declared.
_Avoid_: paused, disabled, broken, blocked (spindrift's issue state).

**Runtime override**:
The host operator's choice of Box runtime, imposed on a Project whose
Consumer flake declares a different one.
_Avoid_: runner override, runtime switch.
