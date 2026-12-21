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
created. There are no per-Project variables. Two starts with the same inputs
get the same environment.

The launcher is started by its absolute path; nothing is looked up on the
host by name, and starting it evaluates no Nix and builds nothing.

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
