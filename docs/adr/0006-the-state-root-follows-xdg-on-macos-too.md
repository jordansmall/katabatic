---
status: accepted
---

# The State root follows XDG on macOS too

Katabatic chooses its State root by one rule on every host, Linux and macOS
alike: the `--state-root` setting when one is given, otherwise
`$XDG_STATE_HOME/katabatic` when that variable is set to an absolute path,
otherwise `$HOME/.local/state/katabatic`. On macOS it does not use the
platform's own convention under `~/Library`.

The State root holds the record of the Applied build, and Apply, the running
Katabatic, status, comparison between builds and disk-use checks must all land
on the same directory. One rule on both kinds of host means each of them agrees
with the others without a per-platform table, and a path written in a runbook or
a test is the same everywhere. The XDG Base Directory specification already
names a place for state of this kind, and following it, including its reading
of an empty or relative `XDG_STATE_HOME` as unset, is a standard to point at
rather than a convention of our own.

## Considered Options

- **Use the macOS convention under `~/Library` on macOS and XDG on Linux.**
  Fits what a Mac user expects of an application, at the price of two paths to
  document, test and keep every command agreeing on. The operator is a
  command-line user on both kinds of host and has no use for a Finder-visible
  location.
- **Make the State root a setting in the Configuration flake.** Each host could
  put it anywhere, but Apply and the running program need the State root to find
  the Applied build, so it cannot be read from a configuration that is only
  known once the Applied build is found.

## Consequences

- The State root is chosen before any configuration is read, so a Configuration
  flake cannot name it, and one Katabatic never depends on the build it is
  about to replace to find where builds are recorded.
- The operator can still give a setting for a State root of their choosing, on
  either kind of host. The setting is for a command line, not a file.
- A macOS user will not find Katabatic's files under `~/Library`. They are under
  `~/.local/state/katabatic` unless `XDG_STATE_HOME` or the setting says
  otherwise.
- With neither the setting, `XDG_STATE_HOME` nor `HOME` there is no State root
  to choose, and Katabatic exits with a message naming both variables rather
  than guessing a directory.
