# The Dashboard's one front-end dependency, fetched from its published
# tarball (ADR 0012). Upgrading Preact is a version and a hash here.
{ pkgs }:
let
  version = "11.3.0";
  tarball = pkgs.fetchurl {
    url = "https://registry.npmjs.org/preact/-/preact-${version}.tgz";
    hash = "sha256-cdkiCyyrWfjDpn3afsoDKSBqFrQXzVChoGl0oyvQmnE=";
  };
in
# The registry tarball nests everything under `package/`.
pkgs.runCommand "preact-${version}" { passthru = { inherit version; }; } ''
  mkdir $out
  tar -xzf ${tarball} --strip-components=1 -C $out
''
