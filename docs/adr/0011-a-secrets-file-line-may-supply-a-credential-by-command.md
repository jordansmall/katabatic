---
status: accepted
---

# A Secrets file line may supply a credential by command

A line `<NAME>_CMD=<command>` in a Secrets file supplies the credential `NAME`
by running the command. Katabatic runs it at every start that reads the file,
a Demand probe, a sweep or a Child, and takes its output, less trailing
newlines, as the value. Nothing is cached. The launcher is given `NAME`, never
`NAME_CMD`. A Project that does not declare `NAME` never runs it.

This reverses a decision of issue
[#6](https://github.com/jordansmall/katabatic/issues/6), which put every
command form out of Katabatic: `<NAME>_CMD`, `SECRET_CMD`, a Connector row's
`_CMD` and `PI_MODELS_TOKEN_CMD`. Three things have changed since. Secrets
files are proven in production, and operators want a credential in a vault,
not in plain text on the host. spindrift's own `_CMD` lines have a contract,
and keeping to it lets the commands operators already have carry over
unchanged. And the read of a Secrets file now runs on the start's own thread
(issue [#527](https://github.com/jordansmall/katabatic/issues/527)), so a slow
or locked vault delays only that Project and never the core.

The command runs through Katabatic's own shell as `sh -c`, with no standard
input, its output to nobody and `/` as its working directory. Its environment
is the base variables a launcher gets, with a search path holding only
Katabatic's own programs, so the vault tool needs an absolute path. The host's
extra variables are not passed. It has a fixed limit of 10 seconds, covering
both its exit and the close of its output, and its process group is killed at
the limit. A command that fails, prints nothing or runs out of time Holds the
Project for that start, naming the file and the line, never the output. The
Hold ends on its own at a later start, once the vault is unlocked.

## Considered Options

- **Keep every command form out.** No command would ever run on the host, but
  every credential would sit as plain text, and an operator who keeps them in
  a vault would have to copy them out by hand and again at each rotation.
- **Cache the value for a while.** A slow vault would be asked less often, but
  a rotated or revoked credential would stay in use, and Katabatic would hold
  a secret it need not. A command is cheap beside a Child's run.
- **Run the command with the host's extra variables, or with a limit the
  operator sets.** More would work without edits, but each is another way for a
  command to depend on the host, and spindrift's lines carry neither.

## Consequences

- A command runs on the host with no confinement, as Katabatic's own identity.
  It is the operator's own command, in a file only they can write, and a file
  readable by other is still refused. Whoever can write to a Secrets file can
  run a command as Katabatic, so access to it is the operator's to control.
- A command that needs more than the base environment or more than 10 seconds
  cannot be used as it is. It has to be wrapped in a script that sets what it
  needs, with an absolute path to it.
- A start runs a command each time it reads the file, so a vault is asked at
  every probe, sweep and Child, and a vault that is down Holds the Project
  until it is back.
- `SECRET_CMD`, a Connector row's `_CMD` and `PI_MODELS_TOKEN_CMD` stay out,
  as issue [#6](https://github.com/jordansmall/katabatic/issues/6) had them.
  Only a Secrets file supplies a credential, and only to a Project that
  declares it.
