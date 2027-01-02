# The Dashboard in a real browser: the program is started over fixture State roots and driven in
# headless Chromium through Playwright, both from nixpkgs. Not part of `cargo test`.
{ pkgs, katabatic }:
let
  environment = import ./environment.nix { inherit pkgs; };
in
pkgs.runCommand "dashboard-in-a-browser"
  (
    {
      nativeBuildInputs = [ environment.python ];
      KATABATIC_DASHBOARD = "${katabatic}/bin/katabatic-dashboard";
      # The description the pause tests apply: it names the Project `demo` and turns actions on.
      KATABATIC_DESCRIPTION = "${../../../tests/fixtures/description.json}";
    }
    // environment.variables
  )
  ''
    # Chromium wants a writable home, which a build sandbox does not give.
    export HOME=$TMPDIR
    python3 ${./driver.py} --check-scheduler
    python3 ${./driver.py}
    touch $out
  ''
