# The Dashboard in a real browser: the program is started over fixture State roots and driven in
# headless Chromium through Playwright, both from nixpkgs. Not part of `cargo test`.
{ pkgs, katabatic }:
pkgs.runCommand "dashboard-in-a-browser"
  {
    nativeBuildInputs = [ (pkgs.python3.withPackages (ps: [ ps.playwright ])) ];
    KATABATIC_DASHBOARD = "${katabatic}/bin/katabatic-dashboard";
    # The description the pause tests apply: it names the Project `demo` and turns actions on.
    KATABATIC_DESCRIPTION = "${../../../tests/fixtures/description.json}";
    # The duration cases the server's and the app's wording tests also read.
    KATABATIC_DURATIONS = "${../../../tests/fixtures/durations.json}";
    # The nixpkgs-pinned browser, so Playwright downloads nothing and does not check the host's
    # distribution for the libraries it would otherwise expect.
    PLAYWRIGHT_BROWSERS_PATH = pkgs.playwright-driver.browsers-chromium;
    PLAYWRIGHT_SKIP_VALIDATE_HOST_REQUIREMENTS = "true";
  }
  ''
    # Chromium wants a writable home, which a build sandbox does not give.
    export HOME=$TMPDIR
    python3 ${./driver.py}
    touch $out
  ''
