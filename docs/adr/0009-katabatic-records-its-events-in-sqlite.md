---
status: accepted
---

# Katabatic records its events in SQLite

Katabatic records every event, and every Child it started, in one SQLite
database for the host, the Events database, at the State root. It replaces the
Events files, which are retired: the new build never writes, reads or removes
them. The Events files were a JSON-lines file per UTC day, so a question about
months of work meant reading every file and pairing each `child-started` with
its `child-ended` by guesswork, and the Dashboard read all of them on every
request. Each event is still printed to stdout exactly as before. The status
file, Child records and logs stay files.

This is the dependency ADR 0003 asks a reason for. `rusqlite` is added with
default features off and without `bundled`, linked against SQLite from
Katabatic's own pinned nixpkgs, so the engine moves only when Katabatic's lock
does and gets nixpkgs' fixes. The operator reads the database with the
ordinary `sqlite3` tool, taken from the same nixpkgs.

The Published surface is two versioned views, `events_v1` and `children_v1`.
Their names, column names, types and meanings are promised. The tables
underneath are internal, and readers never use them. A breaking change adds
`_v2` views beside `_v1`. The engine's version is not part of the contract,
because SQLite keeps its file format compatible across versions.

A Child's identity is made by Katabatic before the Child is spawned, never by
the database, so a database problem cannot stop a Child from starting. The
database is write-only for Katabatic: no decision it makes reads the database,
and one that cannot be written never stops scheduling. Events wait in a
bounded queue, and a gap is recorded if any are dropped.

Katabatic's own readers read the views through one Read model, the only code
that opens the database to read it. It is part of Katabatic's library, so the
Dashboard and the commands that report a Request's answer share it. The
scheduler never calls it: that no decision reads the database is a rule the
code keeps, not one the split between programs enforces. The Read model is the
seam a later API would be served from. Katabatic itself never listens.

## Considered Options

- **Keep the Events files.** Nothing to add, but every reader must copy the
  rules for pairing events, and reading cost grows for as long as the host
  runs, since removing old files is off by default.
- **Link SQLite in with `bundled`.** Self-contained, but the engine would then
  move with the crate rather than with Katabatic's lock, and would miss
  nixpkgs' fixes.
- **Let readers query the tables.** Fewer objects to maintain, but then every
  change to the layout breaks a saved query. Views keep the tables free to
  change.
- **Let the database assign a Child's identity.** Simple, but a Child could
  not start while the database could not be written, and a Child's number
  restarts with every fresh run, so it cannot serve as one.
- **Move Child records into the database too.** They carry running Children
  across a Handoff, and ADR 0002 promises an Apply never costs a running
  Child, so they must not depend on the database.
- **Serve a JSON API from Katabatic.** Left out of this decision. The read
  model is where an API would later be served from.

## Consequences

- `rusqlite` joins `libc`, `serde` and `serde_json`, and the package and the
  dev shell gain `pkg-config` and `sqlite`. Tests run in the dev shell.
- The old Events files are left in place and not imported. Rolling back to an
  older build records events as files again, leaving a gap in the database.
- A saved query against a `_v1` view keeps working across upgrades. Old views
  are removed only in a later release, as a Breaking change.
- A failed write is reported on stderr and never costs work. Events still
  queued when the program is replaced in a Handoff are lost and counted.
- A later API is served by the Dashboard from the Read model, without a change
  to the scheduler.
