# A check that a Configuration fails to build, and says why. `tryEval` cannot
# read a thrown message, so the evaluation runs inside the build, where its
# stderr can be captured and matched.
{
  pkgs,
  nixpkgs,
  system,
  spindrift,
  crate,
}:
{
  name,
  # Nix source for the arguments after `system`. A valid `git` is supplied
  # unless the source sets `git` itself (which replaces it whole), so a case
  # only has to spell out the setting it breaks.
  # Lazy: only the default `call` reads it, so a `call` case can leave it out.
  configuration ? throw "eval-fails: ${name} sets neither configuration nor call",
  # Nix source for a function of the builder, for a case that reaches it by
  # some other route than a plain call, such as a flake's own outputs.
  call ? "builder: builder ({ system = \"${system}\"; git = { name = \"Test Operator\"; email = \"operator@example.invalid\"; }; } // (${configuration}))",
  # Text the failure message must contain.
  expect,
  # Text the failure message must contain exactly once: a context stacked
  # twice reads as noise.
  once ? [ ],
}:
let
  # The flake export's builder, given store paths in place of flake inputs:
  # there is no flake inside the build.
  expression = pkgs.writeText "${name}.nix" ''
    let
      nixpkgs = {
        outPath = ${nixpkgs};
        lib = import ${nixpkgs}/lib;
        legacyPackages.${system} = import ${nixpkgs} { system = "${system}"; };
        # Lazy, so only a case that sets this system pays to evaluate it.
        legacyPackages.aarch64-darwin = import ${nixpkgs} { system = "aarch64-darwin"; };
      };
      spindrift = {
        outPath = "${spindrift}";
        lib = (import ${spindrift}/core).lib;
      };
      stubFlake = { outPath = "/stub"; rev = "0000000000000000000000000000000000000000"; };
    in
    (${call}) (import ${../configuration} { inherit nixpkgs spindrift; crate = "${crate}"; })
  '';
in
pkgs.runCommand name
  {
    nativeBuildInputs = [ pkgs.nix ];
    inherit expression;
    expected = pkgs.lib.concatStringsSep "\n" expect;
    expectedOnce = pkgs.lib.concatStringsSep "\n" once;
  }
  ''
    export HOME=$TMPDIR
    # The message is printed only when a check fails, ahead of the reason, so a
    # passing check leaves the build log quiet.
    reject() {
      cat stderr >&2
      echo "$1" >&2
      exit 1
    }
    if nix-instantiate --eval --strict --readonly-mode --store dummy:// \
      "$expression" -A drvPath 2> stderr >/dev/null; then
      reject "evaluation succeeded; expected it to fail"
    fi
    while IFS= read -r text; do
      grep -qF -- "$text" stderr || reject "message does not mention: $text"
    done <<< "$expected"
    while IFS= read -r text; do
      [ -n "$text" ] || continue
      count=$({ grep -oF -- "$text" stderr || :; } | wc -l)
      [ "$count" -eq 1 ] || reject "message mentions $text $count times, expected once"
    done <<< "$expectedOnce"
    touch $out
  ''
