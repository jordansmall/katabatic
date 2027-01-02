# What the browser driver runs in: a Python with Playwright, and the variables that point it at
# the nixpkgs-pinned Chromium. Shared by the check and by `run`, so both drive the same browser.
{ pkgs }:
{
  python = pkgs.python3.withPackages (ps: [ ps.playwright ]);
  variables = {
    # The nixpkgs-pinned browser, so Playwright downloads nothing and does not check the host's
    # distribution for the libraries it would otherwise expect.
    PLAYWRIGHT_BROWSERS_PATH = pkgs.playwright-driver.browsers-chromium;
    PLAYWRIGHT_SKIP_VALIDATE_HOST_REQUIREMENTS = "true";
  };
}
