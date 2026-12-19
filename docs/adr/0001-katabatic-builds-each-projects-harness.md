---
status: accepted
---

# Katabatic builds each Project's harness itself

A spindrift Consumer flake builds its own launcher, so running a Project the
way spindrift's Daemon does would put Consumer-derived programs on the host
with that Project's credentials. Katabatic instead takes each Project's
Consumer flake as an input to its own configuration flake and calls spindrift's
`mkHarness` itself, with the one spindrift version Katabatic pins and the
settings the Consumer flake exports. The launcher, Connector host, Box and
input document for a Project are therefore fixed by one build, and the programs
that run unconfined on the host come only from Katabatic's own closure.

The rule this protects:

- Programs that run unconfined on the host come only from Katabatic's closure.
  The one exception is a Box runtime's program that the operator's
  configuration names by its location on the host, because some runtimes
  cannot be supplied from a build. It is the operator's choice and never a
  Consumer's.
- Consumer-authored code runs in exactly four places: a Box, Nix evaluation,
  the Nix build sandbox, and spindrift's Connector sandbox.
- All Nix evaluation, and the building of every program that runs on the
  host, happens when Katabatic's configuration is built. A Project's Box is
  the one thing built later: on the host, after Apply, from the recipe that
  build fixed, by Katabatic and never by a Child.
- A Consumer setting that would make the host run a Consumer-named program
  fails the configuration build. It is not silently ignored.

## Considered Options

- **Run the Consumer flake's own launcher, confined to a per-Project OS user
  and an operator-accepted commit.** Cheapest to build and free of version
  skew, but the code holding a Project's credentials would be whatever the
  Consumer flake built, and every Consumer commit would need accepting.
- **Carry one Katabatic launcher and feed it each Consumer flake's rendered
  input document at run time.** Keeps the rule, but joins a program from one
  build to a data file from another. The document would have to become a
  versioned contract, and every Child would mix two spindrift versions.
- **Import spindrift's scheduling code as a Go library, or reimplement the host
  side.** Nothing in spindrift is importable today, and a reimplementation
  drifts from the launcher.

## Consequences

- A Project's Box is built with Katabatic's spindrift version, not the one its
  Consumer flake pins, so a standalone run of the same flake can differ.
- A Consumer flake whose spindrift version is separated from Katabatic's by a
  contract-breaking release fails an explicit check when Katabatic's
  configuration is built, before anything runs. The failure names the Project
  and both versions.
- Every Consumer flake change, including a prompt edit, reaches a Project only
  through an update of Katabatic's lock file and a rebuild. The lock file is
  the record of which commit the operator accepted.
- The Box is left out of the configuration build so that the build stays
  quick however many Projects there are, and so that a Box which cannot be
  built stops only its own Project. Building it with the configuration would
  have shown a broken Box before Apply, but one broken Box would then block
  every Project's changes, and a first start would wait on every Box.
- Spindrift has to let a caller supply the nixpkgs for host-side programs
  separately from the Box's, and has to publish each Consumer's resolved
  harness arguments as a flake output.
