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
Projects. A Project runs exactly one Driver: the Consumer flake's default,
unless the entry names another the flake declares. Distinct from the Consumer
flake, which an operator writes and which exists whether or not Katabatic
manages it, and from the Target repo, of which a Project may work several.
_Avoid_: Consumer, managed Consumer, tenant, repo, spindrift flake (reads as
spindrift's own flake), Jira project (a Tracker scope), per-Driver Project.

**Pin**:
The commit of a Project's Consumer flake that the Configuration flake's lock
file records.
A Project runs at its Pin and nowhere else. Only the operator moves it, by
updating the lock file; Katabatic never follows a Consumer flake by itself.
_Avoid_: tip, revision (spindrift's stamp on a harness), version.

**Configuration flake**:
The operator's own flake that declares the Pool, the Projects and every other
Katabatic setting, with each Project's Consumer flake as an input. It is the
only thing an operator edits; building it yields one build of Katabatic, its
Dashboard and their configuration together.
_Avoid_: config file, katabatic flake (reads as Katabatic's own source flake),
Consumer flake (a Project's, written for spindrift).

**Applied build**:
The one build of the Configuration flake the operator has accepted for this
host. A running Katabatic is, or is becoming, the Applied build, and a
Katabatic that starts from nothing starts as it. A build that has not been
applied changes nothing.
_Avoid_: current config, live config, generation, deployed version.

**Apply**:
The operator's act of accepting a build, making it the Applied build. It is
the only way a change to the Configuration flake reaches the host, and it
never costs a running Child.
_Avoid_: deploy, reload, switch, restart.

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
Project. Katabatic supervises it; it never runs a Box itself. It has a kind:
research, work, recover (takes up a Stranded claim) or security (sweeps the
first due Security source, which the launcher picks). An Errand fills no Slot
and is not a Child.
_Avoid_: runner (spindrift's Box isolation seam), job, worker.

**Errand**:
A short launcher invocation Katabatic makes for a Project that fills no
Slot: asking for its Demand, running its late-merge sweep, building its Box
or checking its Runtime. It ends within a time limit, keeps its output in a
log of its own (named as a Child's is), and is out until Katabatic has heard
its result. At most one of each kind runs for a Project at a time. Each
Errand gives its command, how to read its result, and whether a replacement
ends it early or waits for it. A Katabatic about to be replaced leaves no
Errand out: some it ends early, the rest it waits for.
_Avoid_: job, launcher job, task, probe (the one Errand that asks for
Demand), Child.

**Demand**:
The number of issues, per kind, that a Child started for a Project now would
take. An issue whose blocker is not yet satisfied is not Demand, whichever
repo the blocker is in. For security it is the number of Security sources
the launcher reports due; an unreadable source is not Demand, and an answer
with no security section means none.
_Avoid_: ready count, queue length, labelled issues (spindrift's standalone
count, which includes blocked issues).

**Security source state**:
What the Demand probe reads of one Security source: due, not due until an
instant (for example a spent daily budget's reset), not due until the tip
moves (only a move of the tip lifts it), or unreadable (with spindrift's
reason). After a probe that yielded no reading (failed, rate-limited, unable to
ask, or not started), each source is not known: the last reading's states are
not shown as current. Only a due source is Demand. The instant and the reason
are published for a person; nothing schedules on them.
_Avoid_: source status, source health.

**Handoff**:
The passing of every running Child from a Katabatic to the Applied build that
replaces it, so that the Children never notice the change. A Katabatic that
ends without one leaves its Children behind, and the next to start ends them
before it fills a Slot.
_Avoid_: restart, reload, re-adoption (taking up Children after no Handoff,
which Katabatic does not do), migration.

**Secrets file**:
A file outside the Nix store, named in Katabatic's configuration, that holds
credential values as plain data or, on a `<NAME>_CMD` line, the command that
prints one. One is host-wide and offered to every Project; a Project may name
its own, whose values win. A Project receives only the credentials its
Consumer flake names, required or optional, and a command runs only for one it
declares.
_Avoid_: `harness.env` (spindrift's sourced shell file, which Katabatic never
reads), env file.

**Held**:
The state of an enabled Project for which Katabatic starts nothing new,
either because something it needs is missing, such as a credential, a
Runtime the host cannot run or a Box that is not yet ready, or because
starting more would do harm, as with a Foreign claim or a limited Model
account. Its running Children continue, and the hold ends by itself once the
cause is fixed.
Distinct from a disabled Project, which the operator declared.
_Avoid_: disabled, broken, blocked (spindrift's issue state).

**Local trace**:
What a launcher run for a Project leaves behind for an issue it claimed,
kept where that Project's launchers run. Its presence is the only thing
that makes an in-progress issue the Project's own.
_Avoid_: Dispatch Record (spindrift's stored row, built later from the
trace), claim record, ownership.

**Foreign claim**:
An in-progress issue that a Project would have taken but that no Project
sharing its Tracker has a Local trace for, so something other than
Katabatic is working it. It makes the Project Held. An issue another
Project has traced is not foreign, only matched by both.
_Avoid_: double-drive (the situation, not the issue), conflict, stolen
issue, collision.

**Stranded claim**:
An in-progress issue that a Project has a Local trace for but that no
launcher is working, because the Child that claimed it died without
releasing it. It does not make the Project Held; a recover Child takes it
up. Distinct from a Foreign claim, which has no Local trace.
_Avoid_: orphan, stale claim, stuck issue, zombie.

**External blocker**:
An issue that blocks one of a Project's issues and is external to that
Project: its own Children will never work it, because it is in another repo
or outside the Project's route. It may belong to another Project or to none.
An issue waiting on one is not Demand, and Katabatic names both sides for the
operator. It does not make the Project Held: the Project's other issues carry
on.
_Avoid_: foreign blocker (too close to Foreign claim, which is about who is
working an issue), cross-Project dependency (the other side need not be a
Project), outside blocker, upstream.

**Backing off**:
The state of an enabled Project whose Children keep failing for a cause
Katabatic cannot name. It waits, starts one Trial Child, and waits longer
if that fails too; the state ends by itself when a Child completes its
issue. A security Child whose Box has started counts neither way.
Distinct from Held, where the cause is known and checked directly
and nothing is started at all.
_Avoid_: tripped, breaker (nothing has to be reset), Held, cooling off.

**Trial Child**:
The one Child a Project that is Backing off starts after each wait, to find
out whether its Children still fail. It is always a Child that takes up
fresh research or work, never a recover or security Child, whose result
says nothing about whether new work would succeed. It is an ordinary Child in every
other way and takes a Slot like any other.
_Avoid_: probe (asking a Project for its Demand, which fills no Slot),
canary, retry.

**Paused**:
The state of an enabled Project for which the operator has asked Katabatic
to start nothing, and to stop probing it, until a time at most the declared
longest pause away. Its running Children finish. It ends at that time or
when the operator resumes it, and it survives restarts and Applies.
Distinct from disabled, which is declared, and from Held, where Katabatic
finds the cause itself.
_Avoid_: suspended, parked, on hold (too close to Held), disabled.

**Model account**:
The named thing a Project's Children draw their model usage from, and
against which a model provider's rate and usage limits are counted. Every
Project draws on the host's one Model account unless its entry names
another. It is a name the operator declares, not a credential: two
credentials may belong to one Model account. It is limited while any Child
drawing on it is Waiting out a limit, and every Project on it is then Held.
_Avoid_: credential, API key, subscription, provider, Secrets file (where
credential values live).

**Waiting out a limit**:
What a Child is doing when its Model account has refused more work and the
Child sleeps, still in its Slot and still holding its issue, until it can
run its Box again.
_Avoid_: holding (spindrift's log word, too close to Held), Held (a
Project's state), Backing off, rate-limited (also said of a Tracker).

**Awake window**:
The spans of the week in which Katabatic acts for a Project. The operator
may declare one for the whole host and one for a single Project, and a
Project is awake only inside both. Outside it Katabatic does nothing for
the Project, though Children already running finish. A Consumer flake's own
awake setting is for a standalone run and is ignored.
_Avoid_: schedule, quiet hours, maintenance window, Held (an asleep Project
is missing nothing).

**Runtime**:
The Box runtime a Project's Children use. Katabatic's configuration declares
it, once for the host and optionally for a single Project; a Consumer flake's
own choice is not read.
_Avoid_: runtime override (nothing is overridden), runner, runner kind.

**State root**:
The one directory on the host under which Katabatic keeps everything it
writes: the record of the Applied build, its Published surfaces, and a state
directory for each Project. It is chosen before any configuration is read, so
the Configuration flake cannot name it.
_Avoid_: data dir, home, working directory, checkout (Katabatic never runs in
one).

**Events database**:
The one SQLite database on the host, `katabatic.db` at the State root, in
which Katabatic records every event it writes. Readers use its `events_v1`,
`children_v1` and `children_v2` views only; the tables beneath are internal.
Katabatic does not write, read or remove the Events files that earlier
versions kept.
_Avoid_: event log, history database.

**Read model**:
The one part of Katabatic's source that opens the Events database to read
it. It answers whole questions about Children, events and Requests in
Katabatic's own terms, so no reader pairs events or parses an event line
itself. The Dashboard and the commands that report a Request's answer read
through it; the scheduler never does.
_Avoid_: query layer, repository, API (what may later be served from it).

**Published surface**:
Data Katabatic writes for readers outside its own process and promises to
keep readable: its status file, its Events database (the `events_v1`, `children_v1` and `children_v2`
views), and the machine-readable forms of its status,
comparison and disk commands. Each carries its own schema integer or, for a
view, its version in its name, and is pinned by a fixture Katabatic's own writer
produces.
Anything else Katabatic writes is internal, however readable, and what a
Project's spindrift publishes stays spindrift's.
_Avoid_: API, output, per-project status.

**Child log**:
One Child's own output, the launcher's side of its work, written straight to
a file that Katabatic names and the Child's start event points at. The only
record of a Child that failed outside its Box.
_Avoid_: runner log, katabatic log, box log.

**Request**:
An operator's ask of a running Katabatic, made through a Katabatic command
or the Dashboard: abort a Child, probe a Project now, or bring a Trial Child
forward. Katabatic takes it up within the declared bound or refuses it, and
either way writes an event naming it.
_Avoid_: command (the verb that writes it), action (the Dashboard's word for
its button), order, signal.

**Dashboard**:
A view of Katabatic across every Project: the Slots and who holds
each, the state of each Project's work, the recent history, and each
Child's logs. It reads Published surfaces, every log file the Events
database names (Child logs, Pass logs, and the output files of Box builds,
probes and sweeps), the Applied build's description and the pause files,
and, when actions are turned on, may make Requests and pause or resume a
Project exactly as Katabatic's commands do, reading the lock first to tell
whether Katabatic is running to take a Request up. It never schedules
anything itself, and it reaches Katabatic only through the State root.
Distinct from spindrift's Dashboard, which views one Daemon.
_Avoid_: monitor, console, UI, status page.

**Ledger**:
The Dashboard's front page, read top to bottom at a glance: a sentence
saying how many of the Pool's Slots are in use, one card per Slot naming the
Project and work that holds it, every Project with one word for its
state, the last 24 hours of Slot usage by Project, and the Children running,
each a card, itself a link, with a peek at its log while its Child is not
open.
_Avoid_: home page, overview, front page.

**Live view**:
The part of the Dashboard every page shows and keeps current: whether the
status file could be read, the Pool's Slots and who holds each, the Children
running, every Project with its state, and the last 24 hours of Slot usage. It arrives
inside every page and is then asked for again about once a second while the
page is visible. Not a Published surface.
_Avoid_: snapshot, state, dashboard data, status.

**Panel**:
One named part of a Dashboard page, such as the Slots, the Children running,
the last 24 hours or the Events feed, drawn from values it is given. A page is
a list of Panels, so rearranging a page changes the list, not the Panels.
_Avoid_: widget, component (the code's word), card (one item within a
Panel), section.
