{ pkgs, crate }:
let
  inherit (pkgs) lib;
  preact = import ./preact.nix { inherit pkgs; };
in
# Built from Katabatic's own nixpkgs, so the program that runs unconfined on
# the host is never one a Consumer chose. `crate` is passed in rather than
# reached for with `../..`, so this directory evaluates without the repo
# around it (the eval-failure checks copy only this directory).
pkgs.rustPlatform.buildRustPackage {
  pname = "katabatic";
  version = (lib.importTOML "${crate}/Cargo.toml").package.version;
  src = crate;
  cargoLock.lockFile = "${crate}/Cargo.lock";
  nativeBuildInputs = [
    pkgs.pkg-config
    pkgs.typescript
    pkgs.esbuild
  ];
  buildInputs = [ pkgs.sqlite ];
  # The shell secret commands run through. Its store path is embedded in the
  # binary, so it stays in the runtime closure.
  KATABATIC_SH = "${pkgs.dash}/bin/dash";
  KATABATIC_PREACT = "${preact}";
  # The tests need the stand-in example; CI's cargo job runs them.
  doCheck = false;
  meta.license = lib.licenses.mit;
}
