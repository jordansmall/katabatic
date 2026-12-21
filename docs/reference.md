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
- Katabatic never deletes a state directory and does not touch any directory
  under `projects/` that matches no Project.
- A Project name must be a single path component (not empty, `.` or `..`,
  and without `/`), and the launcher must be an absolute path. Anything else
  is refused before anything is created.

### The environment

A launcher inherits nothing from Katabatic's own process environment. It gets
exactly:

| Variable          | Value                                                              |
| ----------------- | ------------------------------------------------------------------ |
| `PATH`            | the Runtime program's directory, then each helper program's directory, then Katabatic's own program directories, in that order |
| `HOME`            | the home directory of the account Katabatic runs as, from the account database |
| `USER`            | that account's login name                                          |
| `XDG_RUNTIME_DIR` | `/run/user/<uid>`                                                  |
| `TMPDIR`          | `/tmp`                                                             |
| `LANG`            | `C.UTF-8`                                                          |

The host-wide extra non-secret variables are added on top. An extra variable
that would replace one of the names above, whose name is empty or contains
`=` or NUL, or whose value contains NUL, is refused before anything is
created. There are no per-Project variables. The Project's credentials (see
[Credentials](#credentials)) are added last, after the extra variables. Two
starts with the same inputs and the same Secrets files get the same
environment.

The launcher is started by its absolute path; nothing is looked up on the
host by name, and starting it evaluates no Nix and builds nothing.

### Credentials

Credentials reach a launcher only from Secrets files. A start is given up to
two: the host-wide one (`Host.secrets_file`), offered to every Project, and the
Project's own (`Project.secrets_file`). Both are optional. A Project declares
the names it needs (`Project.credential_names`); only those names are passed.
A name a file holds that the Project does not declare is dropped without
error. When both files hold a declared name, the Project's own value wins.
A declared name outside `[A-Za-z_][A-Za-z0-9_]*`, or one of the base
variables above, is refused before anything is created.

A Secrets file is `NAME=value` lines read as data. Nothing is sourced as
shell and there is no command form.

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
reaches only the next start.

#### The Hold

After validation, every start checks its credentials. If a configured file
is absent, unreadable, readable by other or malformed, or a declared name is
supplied by no usable file, the Project is Held for that start. Katabatic
sends `Report::Held { project, missing, files }` on the reports channel,
where `missing` is the declared names no usable file supplied and `files` is
each unusable file's path with its problem. Nothing is started and no state
directory is created, and `start` returns `Ok`.

Every configured file is checked even when the Project declares no names, so
a bad file Holds the Project before it needs anything from it. The Hold ends
at the next start once the cause is fixed, with no other step. It affects only
that start: other Projects and already running launchers are untouched. A
report or error carries names, paths and line numbers, never a value.

### Ending a run

A launcher runs in its own process group with no standard input or output.
When it exits, the module reports `Exited` with its exit code or signal. A
run still going at its time limit has its whole process group killed and is
reported as `TimedOut` instead. A time limit too large to represent (such as
`Duration::MAX`) never times out.

## The stand-in launcher

`examples/stand_in.rs` is a test fixture, never part of a build an operator
Applies. It writes a JSON record of its working directory, arguments,
environment, open descriptors and process id to the file named by
`STAND_IN_RECORD`, and, when `STAND_IN_TREE` names a directory, every file
and directory under it. `STAND_IN_EXIT` sets its exit code, and
`STAND_IN_HANG=1` makes it hang after writing the record. Tests hand it
these variables as host-wide extra variables.

`cargo test` builds it. A narrower run needs it built first:
`cargo build --examples && cargo test --test launch`.
