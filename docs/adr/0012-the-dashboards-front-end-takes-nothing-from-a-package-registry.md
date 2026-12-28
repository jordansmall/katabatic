---
status: accepted
---

# The Dashboard's front end takes nothing from a package registry

The Dashboard's app (ADR 0011) is written in TypeScript and built with
TypeScript and esbuild from nixpkgs, which the flake already trusts. Its one
library is Preact. The flake fetches it from its published tarball at a pinned
hash, and nothing resolves or installs packages. A build script of the
Dashboard program type-checks and bundles the app, compresses it, and compiles
it into the program, so a build's program and its app cannot disagree. The app
is one bundle with no lazily loaded pieces.

Its tests take nothing from a registry either. Node's built-in test runner,
`check-jsonschema` and the existing Playwright browser check all come from
nixpkgs.

Preact's version is checked on a schedule against GitHub's advisory database.
A dependency bot cannot see a library pinned in the flake.

A second library, or any tool fetched from a package registry, needs its reason
stated in the change that adds it, as ADR 0003 asks of the program's crates.

## Considered Options

The same small app, two routes over typed JSON with a ticking time, was built
each way:

- **Rust compiled to WebAssembly, with Leptos.** One language, with the API's
  types shared directly. It took 147 crates where Katabatic has 21, about
  130 KB compressed to the browser and 58 seconds for a clean build. The
  WebAssembly tools must match the crates' versions exactly, which nixpkgs
  trails.
- **TypeScript with Preact, from npm with Vite.** 8 KB to the browser, but 139
  packages from the npm registry to build it.
- **TypeScript with Lit, vendored.** 7.4 KB, but six packages. Its components
  are custom elements whose properties TypeScript does not check. Its own
  features assume shadow DOM, which page-wide Looks and `aria-labelledby` do
  not cross.
- **Plain JavaScript with no library.** Nothing to fetch, but the app would
  have to keep focus, selection and typed text across updates itself, which is
  the work the old page script did. And it would have no types at the API
  boundary.
- **Generating the app's types.** `ts-rs` adds nine packages to Katabatic's
  lockfile even as a development dependency. The only OpenAPI-to-TypeScript
  generator in nixpkgs brings a 454 MB closure with a Java runtime, and
  generated types do not check responses at run time. Hand-written decoders,
  held to golden fixtures, were chosen instead.

The chosen build sends 6.3 KB to the browser and type-checks and bundles in a
tenth of a second.

## Consequences

- The app's supply chain is one small library, with no dependencies of its
  own, and tools already in nixpkgs.
- A plain build of the Dashboard program outside the development shell fails,
  naming the tools it needs.
- Things a registry would supply are written by hand: the app's router, its
  polling and page cache, and its decoders.
- Upgrading Preact is a version and a hash in the flake. Preact releases every
  two to four weeks, but upgrades are deliberate: security fixes promptly,
  others when wanted.
- Preact's files are minified, so an upgrade is reviewed in Preact's own
  history, not in this repository's.
