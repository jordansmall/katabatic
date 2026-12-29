# Host prerequisites

What to have on a host before setting Katabatic up on it. The starter template
(`nix flake init -t github:jordansmall/katabatic`) points here. Detail is in
the [reference](reference.md).

Every host needs Nix, which builds the operator's Configuration flake (see
[The Configuration flake](reference.md#the-configuration-flake)); the build is
then made the Applied build with `katabatic apply` (see
[Apply](reference.md#apply)).

## Linux

- `bwrap` as the Runtime. It is the usual one, and the starter template has
  `runtime = "bwrap"` filled in (see
  [The starter template](reference.md#the-starter-template)).

`bwrap` needs no separate install: `runtimes.bwrap.program` defaults to
Katabatic's nixpkgs `bubblewrap`. The Runtime options, with the `podman`,
`docker` and `rancher` alternatives and what each needs, are in the table under
[The Configuration flake](reference.md#the-configuration-flake).

The template exposes `packages.x86_64-linux.default`. On another Linux
architecture, change `x86_64-linux` in both places it appears.

## macOS

- A Linux Nix builder, such as nix-darwin's `linux-builder`. spindrift builds
  each Box image for the Linux twin of the system (`aarch64-darwin` becomes
  `aarch64-linux`), and the builder-container fallback is off (see
  [What building does](reference.md#what-building-does)), so the builder is a
  prerequisite.
- A Runtime other than `bwrap`, which runs only on Linux: `podman`, `docker` or
  `rancher` (Rancher Desktop). Set `runtime` in the template to one of them.
- With `rancher`, the location of Rancher Desktop's `nerdctl`, such as
  `/Users/<you>/.rd/bin/nerdctl`, as `runtimes.rancher.program`. nixpkgs'
  `nerdctl` is Linux-only, and the option has no default, so the build fails
  until it is set.

The Configuration flake's `system` is the Darwin one, so change `x86_64-linux`
in both places the template has it (for example to `aarch64-darwin`), and have
each Project's Consumer flake list that system in its flake-parts `systems`.
The details are in
[The Configuration flake](reference.md#the-configuration-flake).

After the first Apply, start the launchd agent. The home-manager module sets it
up, but with no Applied build yet it starts and exits 0, and is not retried, so
the operator starts it with:

```
launchctl kickstart gui/$(id -u)/org.nix-community.home.katabatic
```

Otherwise it starts at the next login. See
[The home-manager module](reference.md#the-home-manager-module).

Once the host is set up, [A Runtime check](reference.md#a-runtime-check) is how
Katabatic asks whether it can run Boxes.
