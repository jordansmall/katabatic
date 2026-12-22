# Connectors a fixture Consumer registers as data (`spindrift.connectorData`),
# each declaring a credential no default row names. Stub wasm: a check reads
# the description and never runs a Connector.
{ spindrift, lib }:
let
  stubWasm = pkgs: "${pkgs.writeText "stub.wasm" ""}";
in
{
  # A Driver row outside the core registry. Its credential must already be in
  # core's generated scrub set (mkHarness refuses any other), so it borrows
  # opencode's.
  driver = {
    name = "fixturedriver";
    driver = (spindrift.lib.driverEntries { inherit lib; }).claude // {
      name = "fixturedriver";
      module = stubWasm;
      credentials = [
        {
          env = [ "OPENCODE_AUTH_CONTENT" ];
          remedy = "set OPENCODE_AUTH_CONTENT";
        }
      ];
    };
  };

  # A third-party backend row: core derives FIXTURETRACKER_TOKEN from the name,
  # and the row's own secret knob carries it.
  tracker = {
    name = "fixturetracker";
    module = stubWasm;
    routes = [
      {
        method = "GET";
        host = "{base}";
        path = "/api/v1/repos/{repo}";
      }
    ];
    axes = [ "tracker" ];
    displayName = "Fixture tracker";
    # The three fragments a tracker-axis Connector owes (spindrift issue #7647).
    fragments = {
      name = "fixturetracker";
      dir = ./tracker-fragments;
      shipped = {
        "filer-dedup.md" = [ "fixturetracker" ];
        "pr-body-issue-ref.md" = [ "fixturetracker" ];
        "pr-body-no-issue-ref.md" = [ "fixturetracker" ];
      };
    };
    base = "fixtureTrackerBaseURL";
    knobs = {
      fixtureTrackerToken = {
        env = "FIXTURETRACKER_TOKEN";
        group = "dispatch";
        secret = true;
        doc = "API token of the fixture tracker Connector's backend row";
        flakeOption = false;
        boxEnv = false;
      };
      fixtureTrackerBaseURL = {
        env = "SPINDRIFT_FIXTURETRACKER_BASE_URL";
        group = "dispatch";
        doc = "https base URL of the fixture tracker";
        flakeOption = false;
        boxEnv = false;
      };
    };
  };

  # A third-party Code Forge row: no first-party row owns its name, so the
  # description must still say whether it has pull requests.
  forge = {
    name = "fixtureforge";
    module = stubWasm;
    routes = [
      {
        method = "GET";
        host = "fixtureforge.invalid";
        path = "/api/v1/repos/{repo}";
      }
    ];
    axes = [ "forge" ];
    displayName = "Fixture forge";
    gitRemote = "https://fixtureforge.invalid";
    fragments = {
      name = "fixtureforge";
      dir = ./forge-fragments;
      shipped = {
        "fix-ci-read.md" = [ "fixtureforge" ];
      };
    };
    knobs = {
      fixtureforgeToken = {
        env = "FIXTUREFORGE_TOKEN";
        group = "dispatch";
        secret = true;
        doc = "API token of the fixture forge Connector's backend row";
        flakeOption = false;
        boxEnv = false;
      };
    };
  };
}
