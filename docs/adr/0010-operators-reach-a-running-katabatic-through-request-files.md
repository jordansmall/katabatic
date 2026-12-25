---
status: accepted
---

# Operators reach a running Katabatic through Request files

An operator asks a running Katabatic for something by a Request file under
the State root. A Katabatic command or the Dashboard writes the file.
Katabatic takes the Request up within a declared bound or refuses it, and
either way writes an event naming it. Requests cover aborting a Child,
probing a Project now and bringing a Trial Child forward. Pausing and
resuming a Project are not Requests, but they too reach Katabatic only
through the State root.

Katabatic, the scheduler and the process that holds every credential, never
listens. That is the rule from issue
[#8](https://github.com/jordansmall/katabatic/issues/8), and a Request keeps
it. The Dashboard has a listener of its own, but it is a separate process and
it reaches Katabatic only through the State root, as a command does.

## Considered Options

- **A Unix socket.** A command could be answered in the same call, but
  Katabatic would then listen, even if only locally, reversing the rule from
  [#8](https://github.com/jordansmall/katabatic/issues/8). The socket is also
  gone whenever Katabatic is down.
- **Per-action signals.** No files to write or clear, but a signal cannot
  name a Child or a Project.

## Consequences

- Katabatic gains no listener and no new credential surface. Whatever can
  write to the State root can make a Request, so access to it is the
  operator's to control.
- A Request is answered asynchronously, by an event a couple of seconds
  later, not in the reply. This is the cost accepted.
- Every Request leaves an event, taken up or refused, so the Events database
  shows what was asked and what came of it.
