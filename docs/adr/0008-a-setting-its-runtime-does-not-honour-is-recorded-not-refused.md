---
status: accepted
---

# A setting its Runtime does not honour is recorded, not refused

A Consumer flake may set something its Project's Runtime does not honour.
spindrift declares, for each Runtime, the settings it ignores and the network
modes it accepts but cannot deliver. When the mismatch is one of those
settings, Katabatic builds the Project anyway: the description lists the
setting among the Consumer settings Katabatic ignores, and nothing the host
does changes. A network mode the Runtime does not honour, or one that is
invalid under it, still fails the build.

A Consumer flake is written for every host that runs it, not for this one, and
the Runtime is the operator's choice (ADR 0001). spindrift counts every other
Runtime's own knobs among the settings a Runtime ignores, so a Consumer flake
that sets a knob for each Runtime it supports fits none of them: spindrift's
own fails on bwrap for `extraClosures` and on podman for the bwrap-only
`hostPrebuild`. Ignoring such a setting loses nothing. It configures something
the Runtime does not have, or asks for what the Runtime gives anyway, as a
bwrap Box already sees the host store that `extraClosures` would add to. A
network mode is different. The Runtime would run the Box with weaker isolation
than the Consumer flake asked for, and that must never pass quietly.

## Considered Options

- **Refuse every setting the Runtime does not honour**, as #71 built. Every
  mismatch stays in front of the operator, but no Consumer flake that serves
  more than one Runtime can be built, and the way through is to change a
  Consumer flake for one host's sake.
- **Let the operator accept named settings for each Project.** Declarative,
  but each Pin that adds a knob for another Runtime fails until it is
  accepted, and accepting it guards nothing. A Project entry also overrides no
  Consumer setting.
- **Drop the check altogether.** Simplest, but a network mode the Runtime
  cannot deliver would then reach a Box with weaker isolation than asked for.

## Consequences

- Katabatic still keeps no list of its own. Which mismatches fail is
  spindrift's to declare, and today that is its network modes. A setting that
  would weaken a Box if ignored belongs in a declaration of its own in
  spindrift, and Katabatic fails on it once spindrift makes one.
- A setting the Runtime ignores shows in the description, not in a failed
  build. Showing it to the operator anywhere else is the Published surfaces
  spec's.
- A setting that would make the host run a Consumer-named program still fails
  the build, as ADR 0001 decides. This record does not touch that rule.
- One failing Project still fails the whole build (ADR 0004). Fewer Projects
  fail.
