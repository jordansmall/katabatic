---
status: accepted
---

# Katabatic never moves a Pin

Katabatic never moves a Pin. A Project runs at the commit of its Consumer flake
that the lock file of the Configuration flake records, and only the operator
changes it, by updating the lock file. Katabatic has no notion of a Project's
tip: it contains nothing that updates a lock file, looks for a newer commit or
evaluates Consumer code unprompted. A Consumer flake reference that is not a
commit, such as a `path:` input or a git tree with uncommitted changes, fails
the build.

The lock file is the record of what the operator accepted. Katabatic never
changes its own configuration and never evaluates Consumer code unprompted, so
reading a newer Consumer flake is the operator's act, not Katabatic's. A
reference that is not a commit would let a Project run at something no lock
file records, and the Applied build would no longer say what is running. Each
Project's Pin is its own input's commit, so moving one is one lock update and
leaves every other Project's Pin where it was.

## Considered Options

- **Check for newer upstream commits, or follow a Consumer flake's tip.** A
  Project would pick up its Consumer flake's changes without the operator
  doing anything. But a build would depend on what the upstream repository
  holds that day rather than on the lock file, Katabatic would evaluate
  Consumer code nobody asked it to, and a change the operator never looked at
  would reach the host through an Apply.

## Consequences

- A Consumer flake change, including a prompt edit, does nothing until its Pin
  is moved. This is the cost accepted.
- A Consumer flake still being worked on must be committed before a Project can
  use it. A repository on the same disk is accepted at a commit, for example
  by `git+file:`, and its commit is the Pin.
- A disabled Project's Consumer flake is never read, so its reference is not
  checked.
