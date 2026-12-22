---
status: accepted
---

# One failing Project fails the whole build

When a Project cannot be built, because its Consumer flake does not evaluate,
exports no harness arguments or sets something Katabatic refuses, building the
Configuration flake fails. No result is produced and no other Project's change
reaches the host in that build. The failure names the Project and the ways
through: fix the Consumer flake and move its Pin, put the Pin back, or disable
the Project.

What is running must always match one lock file, and a build is one result.
The Applied build is the one build the operator accepted, and the lock file
records which Pin of each Consumer flake went into it. A build that left one
Project out because it failed would hand the operator a result that matches no
lock file as written: the lock file would say one thing and the host would run
another, and a later successful build would bring the missing Project back
without anyone having chosen that.

## Considered Options

- **Set the failing Project aside and accept the others.** The other Projects
  would not wait on a Project they have nothing to do with. But the result
  would no longer be what the lock file describes, a Project would drop out of
  the host without the operator asking for it, and the build would have two
  outcomes, a result and a list of Projects left behind, that every Apply
  would have to read.

## Consequences

- One Project's unsupported setting can block an unrelated Project's change
  until the operator fixes it, adds a line to the Configuration flake or
  disables the Project with `enabled = false` on its entry. This is the cost
  accepted.
- Disabling is the operator's declaration, in the Configuration flake, and
  the description lists the Project by name as disabled. A Project left out
  because a build failed would be left out by accident and listed nowhere.
- A disabled Project's Consumer flake is never read, so a flake that does not
  build can be disabled without being fixed.
- Adding or removing a Project is an edit to the Configuration flake, like
  any other change, and takes effect by an Apply.
