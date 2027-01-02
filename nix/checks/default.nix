{
  self,
  nixpkgs,
  home-manager,
  pkgs,
  system,
  fixtures,
  spindrift,
  crate,
}:
let
  # The pin's own version, read as spindrift's flake module reads it, so
  # moving the pin moves every fixture with it.
  pinnedVersion =
    (builtins.fromJSON (builtins.readFile "${spindrift}/.release-please-manifest.json")).".";
  # spindrift's series rule: same minor before 1.0, same major from 1.0.
  preOne = pkgs.lib.versions.major pinnedVersion == "0";
  seriesOf = if preOne then pkgs.lib.versions.majorMinor else pkgs.lib.versions.major;
  bumpSeries =
    delta:
    let
      part = pkgs.lib.toInt (
        if preOne then pkgs.lib.versions.minor pinnedVersion else pkgs.lib.versions.major pinnedVersion
      );
    in
    if preOne then "0.${toString (part + delta)}.0" else "${toString (part + delta)}.0.0";
  olderSeriesVersion = bumpSeries (-1);
  newerSeriesVersion = bumpSeries 1;
  newerSeries = seriesOf newerSeriesVersion;
  inSeriesNewerVersion = "${pkgs.lib.versions.majorMinor pinnedVersion}.${
    toString (pkgs.lib.toInt (pkgs.lib.versions.patch pinnedVersion) + 1)
  }";

  # `extra` is merged over the Consumer's spindrift options.
  mkDemoAtWith =
    rev: connectorData: extra:
    fixtures.mkConsumer {
      inherit connectorData;
      # The accepted baseline a third-party Connector needs is read from here.
      outPath = if connectorData == [ ] then ./fixtures/consumer else ./fixtures/consumer-with-connectors;
      inherit rev;
      perSystem = _: {
        spindrift = pkgs.lib.recursiveUpdate {
          forge.repoSlug = "example/demo";
          git.merge.policy = "immediate";
          infra.runtime = "bwrap";
        } extra;
      };
    };

  mkDemoWith = mkDemoAtWith "0123456789abcdef0123456789abcdef01234567";

  mkDemo = mkDemoWith [ ];

  # Built the way an operator builds one: as the default package of a
  # Configuration flake that takes its Projects as inputs.
  configurationFlakeWith =
    projectEntries: projects:
    fixtures.mkConfigurationFlake {
      inherit system projects projectEntries;
      katabatic = self;
      pool.size = 2;
      runtime = "bwrap";
    };

  configurationFlakeOf = configurationFlakeWith { };

  configurationOf = consumer: (configurationFlakeOf { demo = consumer; }).packages.${system}.default;

  configuration = configurationOf (mkDemo { });

  # A stand-in for a vault tool: only its store path matters here. It has no
  # `meta.mainProgram`, as only its `bin/` is used.
  revisionedVault = (pkgs.writeShellScriptBin "rbw" "exit 0").overrideAttrs (old: {
    meta = builtins.removeAttrs (old.meta or { }) [ "mainProgram" ];
  });

  revision = "fedcba9876543210fedcba9876543210fedcba98";
  revisioned =
    (fixtures.mkConfigurationFlake {
      inherit system revision;
      katabatic = self;
      projects.demo = mkDemo { dispatch.butler.chores = "bugs"; };
      # Named by location only: the file does not exist, so a build that read it would fail.
      projectEntries.demo = {
        secretsFile = "/srv/secrets/demo.env";
        weight = 3;
        cap = 2;
        modelAccount = "team-b";
        probe.idleCeiling = 900;
        awakeWindow = [
          {
            start = "09:00";
            end = "17:30";
            days = [
              "mon"
              "fri"
            ];
          }
          {
            start = "23:00";
            end = "02:00";
          }
        ];
      };
      pool.size = 2;
      runtime = "bwrap";
      hostSettings = {
        secretCommandPrograms = [
          revisionedVault
          "/opt/vault/bin/bw"
        ];
        probe = {
          baseInterval = 61;
          idleCeiling = 601;
          timeLimit = 121;
        };
        backingOff = {
          threshold = 4;
          firstWait = 301;
          ceiling = 3601;
        };
        lateMergeSweep = {
          interval = 602;
          timeLimit = 302;
        };
        child = {
          abortWait = 122;
          leftoverCheckInterval = 4;
          turnBound = 123;
        };
        boxBuild = {
          concurrency = 3;
          timeLimit = 7201;
        };
        runtimeCheck.timeLimit = 124;
        checkInterval = 303;
        appliedBuild.checkInterval = 3;
        appliedBuild.applyWait = 305;
        requests.maxAge = 31;
        pause.longest = 86401;
        dashboard.actions = {
          enable = true;
          behindAuthenticatingProxy = true;
        };
        logRemoval = {
          enable = true;
          days = 7;
        };
        eventsRemoval.days = 121;
        childrenRemoval.days = 121;
        secretsFile = "/run/secrets/katabatic.env";
        timeZone = "Europe/London";
        awakeWindow = [
          {
            start = "22:00";
            end = "06:00";
            days = [ "sat" ];
          }
        ];
        extraVars = {
          HTTPS_PROXY = "http://proxy.internal:3128";
          TZ = "UTC";
        };
      };
    }).packages.${system}.default;

  # spindrift's flake module never exports these image keys, so they are added
  # by hand over a real module export. `nixBuilderImage` is not among them: it is
  # a setting bwrap ignores, so `consumer-nix-builder-image` adds it itself.
  imageSettingsConsumer =
    let
      consumer = mkDemo { };
      export = consumer.legacyPackages.${system}.spindriftHarnessArguments;
    in
    consumer
    // {
      legacyPackages = consumer.legacyPackages // {
        ${system} = consumer.legacyPackages.${system} // {
          spindriftHarnessArguments = export // {
            drivers = export.drivers // {
              ${export.defaultDriver} = export.drivers.${export.defaultDriver} // {
                imageAttrName = "consumer-closure";
                builderFallback = true;
              };
            };
          };
        };
      };
    };

  # Spindrift's module only publishes its own version, so a Consumer on a
  # newer release of the series is the real export with its version replaced.
  newerInSeriesConsumer =
    let
      consumer = mkDemo { };
      export = consumer.legacyPackages.${system}.spindriftHarnessArguments;
    in
    consumer
    // {
      legacyPackages = consumer.legacyPackages // {
        ${system} = consumer.legacyPackages.${system} // {
          spindriftHarnessArguments = export // {
            spindriftVersion = "${inSeriesNewerVersion}";
          };
        };
      };
    };

  # A Project's name is an arbitrary attribute name, so it reaches the build
  # script with a space and shell syntax in it.
  awkwardName = "my app $(touch pwned)";
  awkwardlyNamed =
    (configurationFlakeOf {
      ${awkwardName} = mkDemo { };
    }).packages.${system}.default;

  markGoModule = _final: prev: {
    buildGoModule = args: prev.buildGoModule (args // { CONSUMER_OVERLAY_MARKER = "1"; });
  };
  overlaid = configurationOf (mkDemo {
    infra.overlays = [ markGoModule ];
  });

  evalFails = import ./eval-fails.nix {
    inherit
      pkgs
      nixpkgs
      system
      spindrift
      crate
      ;
  };

  # Runs `subject`'s own build script with its output in a file and its exit
  # status recorded, so the build itself always succeeds. `testBuildFailure`
  # would tee a failing subject's message into the build log, and a green CI
  # run must show no `error:` block from a rejection check.
  capture =
    subject:
    subject.overrideAttrs (old: {
      script = pkgs.writeText "${old.name}-script" old.buildCommand;
      buildCommand = ''
        # A separate shell with stdenv's own `-eu -o pipefail` and
        # `inherit_errexit`: errexit is ignored inside a subshell that is the
        # condition of `||` or `if`.
        # `out` points elsewhere so the script's own `touch $out` does not
        # clash with the directory below.
        status=0
        out=$TMPDIR/scratch bash -eu -o pipefail -O inherit_errexit "$script" > $TMPDIR/captured 2>&1 || status=$?
        mkdir $out
        mv $TMPDIR/captured $out/log
        echo "$status" > $out/status
      '';
    });

  # What a failing rejection check prints is the only trace of why it failed:
  # require `subject`, a build that must fail, to fail with a log holding each
  # of `wanted`.
  logHolds =
    name: subject: wanted:
    pkgs.runCommand name
      {
        captured = capture subject;
        wanted = pkgs.lib.concatStringsSep "\n" wanted;
      }
      ''
        [ "$(cat $captured/status)" != 0 ] || { echo "subject succeeded; expected it to fail" >&2; cat "$captured/log" >&2; exit 1; }
        while IFS= read -r text; do
          grep -qF -- "$text" "$captured/log" || { echo "log does not hold: $text" >&2; cat "$captured/log" >&2; exit 1; }
        done <<< "$wanted"
        touch $out
      '';
  failureLogHolds = name: case: logHolds name (evalFails (case // { name = "${name}-subject"; }));
  rejectedConfiguration = ''{ runtime = "bwrap"; }'';

  # What every refusal of a Consumer reference that is not a commit says.
  notACommit = {
    expect = [
      "myproj"
      "projects.myproj.flake"
      "not a commit"
      "fix the Consumer flake and move its Pin"
      "put the Pin back"
      "disable the Project"
    ];
    once = [ "Ways through" ];
  };

  # Each failure names what the operator must fix.
  failures = {
    pool-size-missing = {
      configuration = ''{ runtime = "bwrap"; }'';
      expect = [
        "pool.size"
        "has no value defined"
      ];
    };
    runtime-missing = {
      configuration = "{ pool.size = 2; }";
      expect = [
        "runtime"
        "has no value defined"
      ];
    };
    git-name-missing = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; git.email = "operator@example.invalid"; }'';
      expect = [
        "git.name"
        "has no value defined"
      ];
    };
    git-email-missing = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; git.name = "Test Operator"; }'';
      expect = [
        "git.email"
        "has no value defined"
      ];
    };
    dashboard-listen-address-malformed = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; git.name = "Test Operator"; git.email = "operator@example.invalid"; dashboard.listenAddress = "localhost"; }'';
      expect = [
        "dashboard.listenAddress"
        "string matching the pattern"
      ];
    };
    dashboard-listen-address-out-of-range = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; git.name = "Test Operator"; git.email = "operator@example.invalid"; dashboard.listenAddress = "999.1.1.1:99999"; }'';
      expect = [
        "dashboard.listenAddress"
        "string matching the pattern"
      ];
    };
    dashboard-look-unknown = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; git.name = "Test Operator"; git.email = "operator@example.invalid"; dashboard.look = "sepia"; }'';
      expect = [
        "dashboard.look"
        "one of"
      ];
    };
    git-name-empty = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; git.name = ""; git.email = "operator@example.invalid"; }'';
      expect = [
        "git.name"
        "non-empty string"
      ];
    };
    git-email-empty = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; git.name = "Test Operator"; git.email = ""; }'';
      expect = [
        "git.email"
        "non-empty string"
      ];
    };
    # The host's settings are reported even when the Consumer's own flake
    # would throw first.
    git-email-missing-before-consumer = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          git.name = "Test Operator";
          projects.myproj.flake = stubFlake // {
            legacyPackages = throw "the outputs are broken";
          };
        }
      '';
      expect = [
        "git.email"
        "has no value defined"
      ];
    };
    git-name-missing-before-consumer = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          git.email = "operator@example.invalid";
          projects.myproj.flake = stubFlake // {
            legacyPackages = throw "the outputs are broken";
          };
        }
      '';
      expect = [
        "git.name"
        "has no value defined"
      ];
    };
    host-awake-window-start-not-a-time-before-consumer = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          timeZone = "Europe/London";
          awakeWindow = [ { start = "noon"; end = "13:00"; } ];
          projects.myproj.flake = stubFlake // {
            legacyPackages = throw "the outputs are broken";
          };
        }
      '';
      expect = [
        "awakeWindow"
        "start"
        "time of day as HH:MM"
      ];
    };
    # The timeZone == null test also forces timeZone before any Consumer, so
    # this case passes even without timeZone in the forced list.
    time-zone-not-a-name-before-consumer = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          timeZone = "../zoneinfo";
          projects.myproj.flake = stubFlake // {
            legacyPackages = throw "the outputs are broken";
          };
        }
      '';
      expect = [
        "timeZone"
        "is not of type"
      ];
    };
    secrets-file-mistyped-before-consumer = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          secretsFile = 7;
          projects.myproj.flake = stubFlake // {
            legacyPackages = throw "the outputs are broken";
          };
        }
      '';
      expect = [
        "secretsFile"
        "is not of type"
      ];
    };
    extra-var-spindrift-setting-before-consumer = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          extraVars = { LABEL = "x"; };
          projects.myproj.flake = stubFlake // {
            legacyPackages = throw "the outputs are broken";
          };
        }
      '';
      expect = [
        "extraVars.LABEL"
        "spindrift setting"
      ];
    };
    pool-option-misspelled = {
      configuration = ''{ pool = { size = 2; sise = 2; }; runtime = "bwrap"; }'';
      expect = [
        "pool.sise"
        "does not exist"
      ];
    };
    project-option-misspelled = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.demo = { flake = stubFlake; flak = stubFlake; };
        }
      '';
      expect = [
        "projects.demo.flak"
        "does not exist"
      ];
    };
    # A package whose programs cannot be told apart: no `meta`, so nothing
    # names the one to run.
    bwrap-program-without-main-program = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          runtimes.bwrap.program = derivation { name = "nm"; builder = "/bin/sh"; system = "${system}"; };
        }
      '';
      expect = [
        "runtimes.bwrap.program"
        "meta.mainProgram"
      ];
    };
    # A Nix path value is not a package, even one that names an executable.
    bwrap-program-is-a-path = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; runtimes.bwrap.program = /bin/sh; }'';
      expect = [
        "runtimes.bwrap.program"
        "is not of type"
      ];
    };
    bwrap-program-is-a-relative-path-string = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; runtimes.bwrap.program = "bin/bwrap"; }'';
      expect = [
        "runtimes.bwrap.program"
        "is not of type"
      ];
    };
    # A location is an absolute string outside the store, naming a plain file.
    bwrap-program-is-a-store-path-string = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; runtimes.bwrap.program = "/nix/store/0000000000000000000000000000000a-bwrap/bin/bwrap"; }'';
      expect = [
        "runtimes.bwrap.program"
        "is not of type"
      ];
    };
    bwrap-program-is-a-string-with-store-context = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; runtimes.bwrap.program = "''${builtins.toFile "bwrap" ""}"; }'';
      expect = [
        "runtimes.bwrap.program"
        "is not of type"
      ];
    };
    bwrap-program-location-ends-in-a-slash = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; runtimes.bwrap.program = "/usr/bin/"; }'';
      expect = [
        "runtimes.bwrap.program"
        "is not of type"
      ];
    };
    bwrap-program-location-names-a-parent-directory = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; runtimes.bwrap.program = "/usr/bin/.."; }'';
      expect = [
        "runtimes.bwrap.program"
        "is not of type"
      ];
    };
    bwrap-program-location-has-an-empty-component = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; runtimes.bwrap.program = "/nix//store/0000000000000000000000000000000a-bwrap/bin/bwrap"; }'';
      expect = [
        "runtimes.bwrap.program"
        "is not of type"
      ];
    };
    bwrap-program-mistyped = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; runtimes.bwrap.program = 3; }'';
      expect = [
        "runtimes.bwrap.program"
        "is not of type"
      ];
    };
    podman-program-mistyped = {
      configuration = ''{ pool.size = 2; runtime = "podman"; runtimes.podman.program = 3; projects.demo = { flake = stubFlake; }; }'';
      expect = [
        "runtimes.podman.program"
        "is not of type"
      ];
    };
    docker-program-mistyped = {
      configuration = ''{ pool.size = 2; runtime = "docker"; runtimes.docker.program = 3; projects.demo = { flake = stubFlake; }; }'';
      expect = [
        "runtimes.docker.program"
        "is not of type"
      ];
    };
    nix-program-without-main-program = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          nixProgram = derivation { name = "nm"; builder = "/bin/sh"; system = "${system}"; };
        }
      '';
      expect = [
        "nixProgram"
        "meta.mainProgram"
      ];
    };
    nix-program-is-a-path = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; nixProgram = /bin/sh; }'';
      expect = [
        "nixProgram"
        "is not of type"
      ];
    };
    nix-program-is-a-relative-path-string = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; nixProgram = "bin/nix"; }'';
      expect = [
        "nixProgram"
        "is not of type"
      ];
    };
    nix-program-is-a-store-path-string = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; nixProgram = "/nix/store/0000000000000000000000000000000a-nix/bin/nix"; }'';
      expect = [
        "nixProgram"
        "is not of type"
      ];
    };
    nix-program-location-ends-in-a-slash = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; nixProgram = "/usr/bin/"; }'';
      expect = [
        "nixProgram"
        "is not of type"
      ];
    };
    nix-program-mistyped = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; nixProgram = 3; }'';
      expect = [
        "nixProgram"
        "is not of type"
      ];
    };
    nix-program-set-on-a-project = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.demo = { flake = stubFlake; nixProgram = 3; };
        }
      '';
      expect = [
        "projects.demo.nixProgram"
        "does not exist"
      ];
    };
    logRemoval-set-on-a-project = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.demo = { flake = stubFlake; logRemoval.enable = true; };
        }
      '';
      expect = [
        "projects.demo.logRemoval"
        "does not exist"
      ];
    };
    eventsRemoval-set-on-a-project = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.demo = { flake = stubFlake; eventsRemoval.enable = true; };
        }
      '';
      expect = [
        "projects.demo.eventsRemoval"
        "does not exist"
      ];
    };
    childrenRemoval-set-on-a-project = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.demo = { flake = stubFlake; childrenRemoval.enable = true; };
        }
      '';
      expect = [
        "projects.demo.childrenRemoval"
        "does not exist"
      ];
    };
    bwrap-helper-without-main-program = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          runtimes.bwrap.helperPrograms = [ (derivation { name = "nm"; builder = "/bin/sh"; system = "${system}"; }) ];
        }
      '';
      expect = [
        "runtimes.bwrap.helperPrograms"
        "meta.mainProgram"
      ];
    };
    bwrap-helper-mistyped = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; runtimes.bwrap.helperPrograms = [ "passt" ]; }'';
      expect = [
        "runtimes.bwrap.helperPrograms"
        "is not of type"
      ];
    };
    bwrap-helper-main-program-not-a-file-name = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          runtimes.bwrap.helperPrograms = [ ((derivation { name = "nm"; builder = "/bin/sh"; system = "${system}"; }) // { meta.mainProgram = "../x"; }) ];
        }
      '';
      expect = [
        "runtimes.bwrap.helperPrograms"
        "plain file name"
      ];
    };
    bwrap-helper-path-value = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; runtimes.bwrap.helperPrograms = [ /bin/sh ]; }'';
      expect = [
        "runtimes.bwrap.helperPrograms"
        "is not of type"
      ];
    };
    bwrap-helper-relative-path-string = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; runtimes.bwrap.helperPrograms = [ "bin/pasta" ]; }'';
      expect = [
        "runtimes.bwrap.helperPrograms"
        "is not of type"
      ];
    };
    bwrap-helper-is-a-store-path-string = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; runtimes.bwrap.helperPrograms = [ "/nix/store/0000000000000000000000000000000a-passt/bin/pasta" ]; }'';
      expect = [
        "runtimes.bwrap.helperPrograms"
        "is not of type"
      ];
    };
    bwrap-helper-location-ends-in-a-slash = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; runtimes.bwrap.helperPrograms = [ "/usr/bin/" ]; }'';
      expect = [
        "runtimes.bwrap.helperPrograms"
        "is not of type"
      ];
    };
    bwrap-helper-location-has-a-control-character = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; runtimes.bwrap.helperPrograms = [ "/usr/bin/pa\nsta" ]; }'';
      expect = [
        "runtimes.bwrap.helperPrograms"
        "is not of type"
      ];
    };
    bwrap-helper-not-a-list = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; runtimes.bwrap.helperPrograms = 3; }'';
      expect = [
        "runtimes.bwrap.helperPrograms"
        "is not of type"
      ];
    };
    bwrap-program-set-on-a-project = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.demo = { flake = stubFlake; runtimes.bwrap.program = 3; };
        }
      '';
      expect = [
        "projects.demo.runtimes"
        "does not exist"
      ];
    };
    bwrap-helpers-set-on-a-project = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.demo = { flake = stubFlake; runtimes.bwrap.helperPrograms = [ ]; };
        }
      '';
      expect = [
        "projects.demo.runtimes"
        "does not exist"
      ];
    };
    pool-size-mistyped = {
      configuration = ''{ pool.size = "four"; runtime = "bwrap"; }'';
      expect = [
        "pool.size"
        "is not of type"
      ];
    };
    runtime-mistyped = {
      configuration = ''{ pool.size = 2; runtime = "lxc"; }'';
      expect = [
        "runtime"
        "is not of type"
      ];
    };
    bwrap-runtime-on-darwin = {
      configuration = ''{ system = "aarch64-darwin"; pool.size = 2; runtime = "bwrap"; }'';
      expect = [
        "runtime"
        "bwrap runs only on Linux"
        "aarch64-darwin"
        "build this Configuration for a Linux system"
        "podman"
      ];
    };
    project-bwrap-runtime-on-darwin = {
      configuration = ''
        {
          system = "aarch64-darwin";
          pool.size = 2;
          runtime = "podman";
          projects.demo = { flake = stubFlake; runtime = "bwrap"; };
        }
      '';
      expect = [
        "Project 'demo'"
        "projects.demo.runtime"
        "bwrap runs only on Linux"
        "aarch64-darwin"
        "disable the Project"
      ];
    };
    # A Runtime with no package default has no program until the operator
    # points at one; the message names the setting however the Project came
    # to run on it.
    rancher-program-missing-for-host-runtime = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "rancher";
          projects.demo = { flake = stubFlake; };
        }
      '';
      expect = [
        "runtimes.rancher.program"
        "Project 'demo'"
        "nerdctl"
        "Ways through"
        "disable the Project"
      ];
    };
    rancher-program-missing-for-project-runtime = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.demo = { flake = stubFlake; runtime = "rancher"; };
        }
      '';
      expect = [
        "runtimes.rancher.program"
        "Project 'demo'"
        "projects.demo.runtime"
        "Ways through"
        "disable the Project"
      ];
    };
    rancher-program-missing-before-consumer = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "rancher";
          projects.demo.flake = stubFlake // {
            legacyPackages = throw "the outputs are broken";
          };
        }
      '';
      expect = [ "runtimes.rancher.program" ];
    };
    # The unset program is as much a refusal on Darwin as on Linux.
    project-rancher-runtime-on-darwin = {
      configuration = ''
        {
          system = "aarch64-darwin";
          pool.size = 2;
          runtime = "rancher";
          projects.demo = { flake = stubFlake; };
        }
      '';
      expect = [
        "Project 'demo'"
        "rancher"
        "runtimes.rancher.program"
      ];
    };
    bad-project-name-before-darwin-check = {
      configuration = ''
        {
          system = "aarch64-darwin";
          pool.size = 2;
          runtime = "podman";
          projects."a/b" = { flake = stubFlake; runtime = "bwrap"; };
        }
      '';
      expect = [
        "not a usable Project name"
        "a/b"
      ];
    };
    project-runtime-mistyped = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.demo = { flake = stubFlake; runtime = "lxc"; };
        }
      '';
      expect = [
        "projects.demo.runtime"
        "is not of type"
      ];
    };
    bwrap-program-mistyped-on-darwin = {
      configuration = ''{ system = "aarch64-darwin"; pool.size = 2; runtime = "podman"; runtimes.bwrap.program = 3; }'';
      expect = [
        "runtimes.bwrap.program"
        "is not of type"
      ];
    };
    disabled-project-runtime-mistyped = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.demo = { enabled = false; flake = stubFlake; runtime = "lxc"; };
        }
      '';
      expect = [
        "projects.demo.runtime"
        "is not of type"
        "lxc"
      ];
    };
    host-setting-mistyped = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; probe.baseInterval = "soon"; }'';
      expect = [
        "probe.baseInterval"
        "is not of type"
      ];
    };
    host-setting-zero = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; backingOff.firstWait = 0; }'';
      expect = [
        "backingOff.firstWait"
        "is not of type"
      ];
    };
    host-setting-negative = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; lateMergeSweep.interval = -5; }'';
      expect = [
        "lateMergeSweep.interval"
        "is not of type"
      ];
    };
    host-setting-negative-turn-bound = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; child.turnBound = -1; }'';
      expect = [
        "child.turnBound"
        "is not of type"
      ];
    };
    child-leftover-check-interval-zero = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; child.leftoverCheckInterval = 0; }'';
      expect = [
        "child.leftoverCheckInterval"
        "is not of type"
      ];
    };
    child-leftover-check-interval-negative = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; child.leftoverCheckInterval = -1; }'';
      expect = [
        "child.leftoverCheckInterval"
        "is not of type"
      ];
    };
    child-leftover-check-interval-wrong-type = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; child.leftoverCheckInterval = "fast"; }'';
      expect = [
        "child.leftoverCheckInterval"
        "is not of type"
      ];
    };
    applied-build-check-interval-zero = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; appliedBuild.checkInterval = 0; }'';
      expect = [
        "appliedBuild.checkInterval"
        "is not of type"
      ];
    };
    applied-build-check-interval-negative = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; appliedBuild.checkInterval = -1; }'';
      expect = [
        "appliedBuild.checkInterval"
        "is not of type"
      ];
    };
    applied-build-check-interval-wrong-type = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; appliedBuild.checkInterval = "fast"; }'';
      expect = [
        "appliedBuild.checkInterval"
        "is not of type"
      ];
    };
    applied-build-apply-wait-zero = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; appliedBuild.applyWait = 0; }'';
      expect = [
        "appliedBuild.applyWait"
        "is not of type"
      ];
    };
    applied-build-apply-wait-negative = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; appliedBuild.applyWait = -1; }'';
      expect = [
        "appliedBuild.applyWait"
        "is not of type"
      ];
    };
    applied-build-apply-wait-wrong-type = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; appliedBuild.applyWait = "fast"; }'';
      expect = [
        "appliedBuild.applyWait"
        "is not of type"
      ];
    };
    backing-off-threshold-zero = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; backingOff.threshold = 0; }'';
      expect = [
        "backingOff.threshold"
        "is not of type"
      ];
    };
    check-interval-below-base-interval = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; checkInterval = 30; }'';
      expect = [
        "checkInterval"
        "probe.baseInterval"
      ];
    };
    check-interval-below-base-before-consumer = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          checkInterval = 30;
          projects.myproj.flake = stubFlake // {
            legacyPackages = throw "the outputs are broken";
          };
        }
      '';
      expect = [
        "checkInterval"
        "probe.baseInterval"
      ];
    };
    check-interval-mistyped = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; checkInterval = "often"; }'';
      expect = [
        "checkInterval"
        "is not of type"
      ];
    };
    box-build-concurrency-zero = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; boxBuild.concurrency = 0; }'';
      expect = [
        "boxBuild.concurrency"
        "is not of type"
      ];
    };
    box-build-time-limit-negative = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; boxBuild.timeLimit = -1; }'';
      expect = [
        "boxBuild.timeLimit"
        "is not of type"
      ];
    };
    runtime-check-time-limit-mistyped = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; runtimeCheck.timeLimit = "slow"; }'';
      expect = [
        "runtimeCheck.timeLimit"
        "is not of type"
      ];
    };
    check-interval-per-project = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.demo = { flake = stubFlake; checkInterval = 600; };
        }
      '';
      expect = [
        "projects.demo.checkInterval"
        "does not exist"
      ];
    };
    box-build-per-project = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.demo = { flake = stubFlake; boxBuild.concurrency = 2; };
        }
      '';
      expect = [
        "projects.demo.boxBuild"
        "does not exist"
      ];
    };
    secrets-file-relative = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; secretsFile = "secrets/katabatic.env"; }'';
      expect = [
        "secretsFile"
        "is not of type"
      ];
    };
    # A Nix path literal would be copied into the store.
    secrets-file-path-literal = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; secretsFile = /run/secrets/katabatic.env; }'';
      expect = [
        "secretsFile"
        "is not of type"
      ];
    };
    secrets-file-store-path = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; secretsFile = "/nix/store/0000000000000000000000000000000a-katabatic.env"; }'';
      expect = [
        "secretsFile"
        "outside the Nix store"
      ];
    };
    secrets-file-mistyped = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; secretsFile = 7; }'';
      expect = [
        "secretsFile"
        "is not of type"
      ];
    };
    secret-command-programs-mistyped = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; secretCommandPrograms = [ 7 ]; }'';
      expect = [
        "secretCommandPrograms"
        "is not of type"
      ];
    };
    host-setting-per-project = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.demo = { flake = stubFlake; probe.baseInterval = 30; };
        }
      '';
      expect = [
        "projects.demo.probe"
        "does not exist"
      ];
    };
    extra-vars-per-project = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.demo = { flake = stubFlake; extraVars.TZ = "UTC"; };
        }
      '';
      expect = [
        "projects.demo.extraVars"
        "does not exist"
      ];
    };
    project-weight-zero = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.demo = { flake = stubFlake; weight = 0; };
        }
      '';
      expect = [
        "projects.demo.weight"
        "is not of type"
      ];
    };
    project-weight-negative = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.demo = { flake = stubFlake; weight = -1; };
        }
      '';
      expect = [
        "projects.demo.weight"
        "is not of type"
      ];
    };
    project-cap-zero = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.demo = { flake = stubFlake; cap = 0; };
        }
      '';
      expect = [
        "projects.demo.cap"
        "is not of type"
      ];
    };
    project-cap-negative = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.demo = { flake = stubFlake; cap = -2; };
        }
      '';
      expect = [
        "projects.demo.cap"
        "is not of type"
      ];
    };
    project-idle-ceiling-shorter-than-host = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          probe.idleCeiling = 600;
          projects.demo = { flake = stubFlake; probe.idleCeiling = 300; };
        }
      '';
      expect = [
        "Project 'demo' cannot be built"
        "projects.demo.probe.idleCeiling"
        "shorter than"
        "may only lengthen"
        "disable the Project"
      ];
    };
    project-idle-ceiling-zero = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.demo = { flake = stubFlake; probe.idleCeiling = 0; };
        }
      '';
      expect = [
        "projects.demo.probe.idleCeiling"
        "is not of type"
      ];
    };
    host-awake-window-without-time-zone = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          awakeWindow = [ { start = "22:00"; end = "06:00"; } ];
          projects.demo = { flake = stubFlake; };
        }
      '';
      expect = [
        "awakeWindow is declared but timeZone is not"
        "set timeZone"
        "remove awakeWindow"
      ];
    };
    project-awake-window-without-time-zone = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.demo = { flake = stubFlake; awakeWindow = [ { start = "09:00"; end = "17:00"; } ]; };
        }
      '';
      expect = [
        "Project 'demo' cannot be built"
        "projects.demo.awakeWindow is declared but timeZone is not"
        "set timeZone"
        "remove projects.demo.awakeWindow"
        "disable the Project"
      ];
    };
    project-awake-window-start-past-the-day = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          timeZone = "Europe/London";
          projects.demo = { flake = stubFlake; awakeWindow = [ { start = "24:00"; end = "06:00"; } ]; };
        }
      '';
      expect = [
        "projects.demo.awakeWindow"
        "start"
        "time of day as HH:MM"
      ];
    };
    host-awake-window-end-without-leading-zero = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          timeZone = "Europe/London";
          awakeWindow = [ { start = "22:00"; end = "7:00"; } ];
          projects.demo = { flake = stubFlake; };
        }
      '';
      expect = [
        "awakeWindow"
        "end"
        "time of day as HH:MM"
      ];
    };
    host-awake-window-start-not-a-time = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          timeZone = "Europe/London";
          awakeWindow = [ { start = "noon"; end = "13:00"; } ];
          projects.demo = { flake = stubFlake; };
        }
      '';
      expect = [
        "awakeWindow"
        "start"
        "time of day as HH:MM"
      ];
    };
    host-awake-window-day-not-a-weekday = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          timeZone = "Europe/London";
          awakeWindow = [ { start = "09:00"; end = "17:00"; days = [ "monday" ]; } ];
          projects.demo = { flake = stubFlake; };
        }
      '';
      expect = [
        "awakeWindow"
        "days"
        "is not of type"
      ];
    };
    project-awake-window-days-empty = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          timeZone = "Europe/London";
          projects.demo = { flake = stubFlake; awakeWindow = [ { start = "09:00"; end = "17:00"; days = [ ]; } ]; };
        }
      '';
      expect = [
        "projects.demo.awakeWindow"
        "days"
      ];
    };
    time-zone-not-a-name = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          timeZone = "../zoneinfo";
          projects.demo = { flake = stubFlake; };
        }
      '';
      expect = [
        "timeZone"
        "is not of type"
      ];
    };
    time-zone-empty = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          timeZone = "";
          projects.demo = { flake = stubFlake; };
        }
      '';
      expect = [
        "timeZone"
        "is not of type"
      ];
    };
    project-secrets-file-path-literal = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.demo = { flake = stubFlake; secretsFile = /run/secrets/demo.env; };
        }
      '';
      expect = [
        "projects.demo.secretsFile"
        "is not of type"
      ];
    };
    project-secrets-file-store-path = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.demo = { flake = stubFlake; secretsFile = "/nix/store/0000000000000000000000000000000a-demo.env"; };
        }
      '';
      expect = [
        "projects.demo.secretsFile"
        "outside the Nix store"
      ];
    };
    extra-var-spindrift-setting = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; extraVars = { LABEL = "x"; HARMLESS = "y"; }; }'';
      expect = [
        "extraVars.LABEL"
        "spindrift setting"
        "Ways through"
        "Consumer flake"
      ];
    };
    extra-var-base-name = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; extraVars = { LANG = "en_US.UTF-8"; TMPDIR = "/tmp"; "A=B" = "z"; HARMLESS = "y"; }; }'';
      expect = [
        "extraVars.LANG"
        "extraVars.TMPDIR"
        "extraVars.A=B"
        "launcher always sets"
        "Ways through"
      ];
    };
    state-root-absent = {
      configuration = ''{ pool.size = 2; runtime = "bwrap"; stateRoot = "/var/lib/katabatic"; }'';
      expect = [
        "stateRoot"
        "does not exist"
      ];
    };
    consumer-without-export = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.myproj.flake = stubFlake;
        }
      '';
      expect = [
        "myproj"
        "too old to be managed"
        "not a spindrift Consumer"
        "update its spindrift"
        "spindriftHarnessArguments"
        "fix the Consumer flake and move its Pin"
        "put the Pin back"
        "disable the Project"
      ];
      once = [ "Ways through" ];
    };
    # spindrift's flake module always publishes its version, so an export
    # without one predates what Katabatic can manage.
    consumer-export-without-version = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.myproj.flake = stubFlake // {
            legacyPackages.${system}.spindriftHarnessArguments = {
              defaultDriver = "claude";
              drivers.claude = { nixpkgs = nixpkgs; system = "${system}"; driver = "claude"; };
            };
          };
        }
      '';
      expect = [
        "myproj"
        "too old to be managed"
        "update its spindrift"
        "fix the Consumer flake and move its Pin"
      ];
      once = [ "Ways through" ];
    };
    # Hand-written: spindrift's own module never publishes a malformed version.
    consumer-export-malformed-version = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.myproj.flake = stubFlake // {
            legacyPackages.${system}.spindriftHarnessArguments = {
              spindriftVersion = "0";
              defaultDriver = "claude";
              drivers.claude = { nixpkgs = nixpkgs; system = "${system}"; driver = "claude"; };
            };
          };
        }
      '';
      expect = [
        "myproj"
        "spindriftVersion"
        "'0'"
        "not a spindrift version"
        "fix the Consumer flake and move its Pin"
      ];
      once = [ "Ways through" ];
    };
    # Hand-written: spindrift's own module only publishes its own version.
    consumer-spindrift-older-series = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.myproj.flake = stubFlake // {
            legacyPackages.${system}.spindriftHarnessArguments = {
              spindriftVersion = "${olderSeriesVersion}";
              defaultDriver = "claude";
              drivers.claude = { nixpkgs = nixpkgs; system = "${system}"; driver = "claude"; };
            };
          };
        }
      '';
      expect = [
        "myproj"
        "${olderSeriesVersion}"
        "${pinnedVersion}"
        "older than Katabatic's"
        "update its spindrift"
        "fix the Consumer flake and move its Pin"
      ];
      once = [ "Ways through" ];
    };
    consumer-spindrift-newer-series = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.myproj.flake = stubFlake // {
            legacyPackages.${system}.spindriftHarnessArguments = {
              spindriftVersion = "${newerSeriesVersion}";
              defaultDriver = "claude";
              drivers.claude = { nixpkgs = nixpkgs; system = "${system}"; driver = "claude"; };
            };
          };
        }
      '';
      expect = [
        "myproj"
        "${newerSeriesVersion}"
        "${pinnedVersion}"
        "newer than Katabatic's"
        "Katabatic's side has to move"
        "update Katabatic to one whose spindrift is in the ${newerSeries} series"
      ];
      once = [ "Ways through" ];
    };
    # A Consumer newer than Katabatic within the series may publish a driver
    # argument Katabatic's mkHarness does not take. Hand-written: spindrift's
    # flake module would refuse to publish an unknown argument.
    consumer-unknown-setting = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.myproj.flake = stubFlake // {
            legacyPackages.${system}.spindriftHarnessArguments = {
              spindriftVersion = "${inSeriesNewerVersion}";
              defaultDriver = "claude";
              drivers.claude = { nixpkgs = nixpkgs; system = "${system}"; driver = "claude"; noSuchSetting = true; };
            };
          };
        }
      '';
      expect = [
        "myproj"
        "noSuchSetting"
        "drivers.claude.noSuchSetting"
      ];
      once = [ "Ways through" ];
    };
    # The harness builder's `defaults` is a second place an argument can hide.
    consumer-unknown-default-setting = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.myproj.flake = stubFlake // {
            legacyPackages.${system}.spindriftHarnessArguments = {
              spindriftVersion = "${inSeriesNewerVersion}";
              defaultDriver = "claude";
              drivers.claude = { nixpkgs = nixpkgs; system = "${system}"; driver = "claude"; defaults.noSuchSetting = true; };
            };
          };
        }
      '';
      expect = [
        "myproj"
        "noSuchSetting"
      ];
      once = [ "Ways through" ];
    };
    # A `path:` input is a folder of uncommitted work: it has an outPath and no
    # rev. The stub has no export, so the commit check must come first.
    consumer-not-a-commit-path = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.myproj.flake = removeAttrs stubFlake [ "rev" ];
        }
      '';
      inherit (notACommit) expect once;
    };
    # A dirty git tree answers `dirtyRev` and no `rev`.
    consumer-not-a-commit-dirty-git = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.myproj.flake = removeAttrs stubFlake [ "rev" ] // {
            dirtyRev = "0000000000000000000000000000000000000000-dirty";
            dirtyShortRev = "0000000-dirty";
          };
        }
      '';
      inherit (notACommit) expect once;
    };
    # A `rev` that is present but not a string is not a commit either.
    consumer-not-a-commit-null-rev = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.myproj.flake = stubFlake // { rev = null; };
        }
      '';
      inherit (notACommit) expect once;
    };
    # Hand-written, since spindrift's own module would refuse to produce an
    # export whose driver cannot be built.
    consumer-harness-throws = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.myproj.flake = stubFlake // {
            legacyPackages.${system}.spindriftHarnessArguments = {
              spindriftVersion = "${pinnedVersion}";
              defaultDriver = "claude";
              drivers.claude = throw "the driver is broken";
            };
          };
        }
      '';
      expect = [
        "myproj"
        "the driver is broken"
        "fix the Consumer flake and move its Pin"
        "put the Pin back"
        "disable the Project"
      ];
      once = [ "Ways through" ];
    };
    # Hand-written, since spindrift's own module would refuse to produce an
    # export naming a driver that is not there. The helper fails before
    # mkHarness is reached, so the Project and the ways through must come from
    # the read's own context.
    consumer-credential-names-throw = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.myproj.flake = stubFlake // {
            legacyPackages.${system}.spindriftHarnessArguments = {
              spindriftVersion = "${pinnedVersion}";
              defaultDriver = "claude";
              drivers.claude = { nixpkgs = nixpkgs.legacyPackages.${system}; driver = "nope"; };
            };
          };
        }
      '';
      expect = [
        "myproj"
        "unknown driver 'nope'"
        "put the Pin back"
      ];
      once = [
        "Ways through"
        "while reading the flake of Project 'myproj'"
      ];
    };
    consumer-outputs-throw = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.myproj.flake = stubFlake // {
            legacyPackages = throw "the outputs are broken";
          };
        }
      '';
      expect = [
        "myproj"
        "the outputs are broken"
        "fix the Consumer flake and move its Pin"
        "put the Pin back"
        "disable the Project"
      ];
      once = [
        "Ways through"
        "while reading the flake of Project 'myproj'"
      ];
    };
    one-failing-project-fails-the-build = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.good.flake = stubFlake // {
            legacyPackages.${system}.spindriftHarnessArguments = {
              spindriftVersion = "${pinnedVersion}";
              defaultDriver = "claude";
              drivers.claude = { nixpkgs = nixpkgs; system = "${system}"; driver = "claude"; };
            };
          };
          projects.zbroken.flake = stubFlake // {
            legacyPackages = throw "the outputs are broken";
          };
        }
      '';
      expect = [
        "Project 'zbroken'"
        "the outputs are broken"
        "fix the Consumer flake and move its Pin"
        "put the Pin back"
        "disable the Project"
      ];
      once = [ "Ways through" ];
    };
    consumer-export-throws = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.myproj.flake = stubFlake // {
            legacyPackages.${system}.spindriftHarnessArguments = throw "the export is broken";
          };
        }
      '';
      expect = [
        "myproj"
        "the export is broken"
        "fix the Consumer flake and move its Pin"
        "put the Pin back"
        "disable the Project"
      ];
    };
    # Hand-written, since spindrift's own module would refuse to produce an
    # export with no default driver.
    consumer-without-default-driver = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.myproj.flake = stubFlake // {
            legacyPackages.${system}.spindriftHarnessArguments = { spindriftVersion = "${pinnedVersion}"; drivers = { }; };
          };
        }
      '';
      expect = [
        "myproj"
        "has no defaultDriver"
        "fix the Consumer flake and move its Pin"
        "put the Pin back"
        "disable the Project"
      ];
    };
    consumer-default-driver-undefined = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.myproj.flake = stubFlake // {
            legacyPackages.${system}.spindriftHarnessArguments = {
              spindriftVersion = "${pinnedVersion}";
              defaultDriver = "claude";
              drivers = { };
            };
          };
        }
      '';
      expect = [
        "myproj"
        "claude"
        "has no driver"
        "fix the Consumer flake and move its Pin"
        "put the Pin back"
        "disable the Project"
      ];
      once = [ "Ways through" ];
    };
    # Extra proof that only Driver names are read: the declared Drivers' values
    # are throws. `driver-named-undeclared-consumer` covers a real Consumer.
    driver-named-undeclared = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.myproj = {
            flake = stubFlake // {
              legacyPackages.${system}.spindriftHarnessArguments = {
                spindriftVersion = "${pinnedVersion}";
                defaultDriver = "claude";
                drivers = {
                  claude = throw "claude must not be read";
                  opencode = throw "opencode must not be read";
                };
              };
            };
            driver = "gemini";
          };
        }
      '';
      expect = [
        "myproj"
        "projects.myproj.driver"
        "'gemini'"
        "'claude', 'opencode'"
        "fix the Consumer flake and move its Pin"
        "put the Pin back"
        "disable the Project"
      ];
      once = [ "Ways through" ];
    };
    # Hand-written, since spindrift's own module always exports drivers.
    driver-named-no-drivers = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.myproj = {
            flake = stubFlake // {
              legacyPackages.${system}.spindriftHarnessArguments = {
                spindriftVersion = "${pinnedVersion}";
                defaultDriver = "claude";
              };
            };
            driver = "claude";
          };
        }
      '';
      expect = [
        "myproj"
        "has no drivers"
        "fix the Consumer flake and move its Pin"
        "put the Pin back"
        "disable the Project"
      ];
      once = [ "Ways through" ];
    };
    # Hand-written, since spindrift's own module always exports an attribute set.
    driver-drivers-not-attrs = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.myproj.flake = stubFlake // {
            legacyPackages.${system}.spindriftHarnessArguments = {
              spindriftVersion = "${pinnedVersion}";
              defaultDriver = "claude";
              drivers = [ ];
            };
          };
        }
      '';
      expect = [
        "myproj"
        "drivers is not an attribute set, so there is no driver to build the harness from"
        "fix the Consumer flake and move its Pin"
        "put the Pin back"
        "disable the Project"
      ];
      once = [ "Ways through" ];
    };
    project-name-dotdot = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.".." .flake = stubFlake;
        }
      '';
      expect = [
        "projects.\"..\""
        "Rename the entry"
      ];
    };
    project-name-with-slash = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects."a/." .flake = stubFlake;
        }
      '';
      expect = [
        "projects.\"a/.\""
        "Rename the entry"
      ];
    };
    project-name-empty = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects."".flake = stubFlake;
        }
      '';
      expect = [
        "projects.\"\""
        "Rename the entry"
      ];
    };
    project-name-dot = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.".".flake = stubFlake;
        }
      '';
      expect = [
        "projects.\".\""
        "Rename the entry"
      ];
    };
    project-flake-mistyped = {
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.demo.flake = "github:example/demo";
        }
      '';
      expect = [
        "projects.demo.flake"
        "is not of type"
      ];
    };
  }
  # Every removal setting refuses a mistyped switch and a zero, negative or
  # mistyped number of days, naming the setting.
  // builtins.listToAttrs (
    builtins.concatMap
      (
        setting:
        map
          (case: {
            name = "${setting}-${case.name}";
            value = {
              configuration = ''{ pool.size = 2; runtime = "bwrap"; ${setting}.${case.option} = ${case.value}; }'';
              expect = [
                "${setting}.${case.option}"
                "is not of type"
              ];
            };
          })
          [
            {
              name = "days-zero";
              option = "days";
              value = "0";
            }
            {
              name = "days-negative";
              option = "days";
              value = "-1";
            }
            {
              name = "days-wrong-type";
              option = "days";
              value = ''"60"'';
            }
            {
              name = "enable-wrong-type";
              option = "enable";
              value = ''"yes"'';
            }
          ]
      )
      [
        "logRemoval"
        "eventsRemoval"
        "childrenRemoval"
      ]
  )
  # A bad host setting must be reported even when the Consumer's own flake
  # would throw first.
  // builtins.listToAttrs (
    map
      (path: {
        name = "host-setting-before-consumer-${builtins.replaceStrings [ "." ] [ "-" ] path}";
        value = {
          configuration = ''
            {
              pool.size = 2;
              runtime = "bwrap";
              ${path} = 0;
              projects.myproj.flake = stubFlake // {
                legacyPackages = throw "the outputs are broken";
              };
            }
          '';
          expect = [
            path
            "is not of type"
          ];
        };
      })
      [
        "probe.baseInterval"
        "backingOff.firstWait"
        "lateMergeSweep.interval"
        "child.abortWait"
        "child.leftoverCheckInterval"
        "child.turnBound"
        "boxBuild.concurrency"
        "boxBuild.timeLimit"
        "runtimeCheck.timeLimit"
        "checkInterval"
        "appliedBuild.checkInterval"
        "appliedBuild.applyWait"
        "requests.maxAge"
        "pause.longest"
        "logRemoval.days"
        "eventsRemoval.days"
        "childrenRemoval.days"
      ]
  );

  # Shell function: prints the launcher's run input file (the --input it
  # passes to spindrift).
  runInputFn = ''
    input() {
      sed -n 's|.*--input \([^ ]*\).*|\1|p' "$1/projects/demo/launcher"
    }
  '';

  # Shell function: prints the search path the program gives the launcher of
  # the Project `demo` in the Configuration `$1`: runtime, helpers, then
  # Katabatic's own directory, without the Box build's Nix program. It mirrors
  # the program's order, which tests/description.rs and tests/box_build.rs pin.
  launcherPathFn = ''
    launcherPath() {
      jq -r '.projects.demo.runtimeProgram, .projects.demo.helperPrograms[], .katabatic' "$1/description.json" |
        while read -r p; do dirname "$p"; done | paste -sd:
    }
    # What `command -v` finds on the search path `$1`.
    findOn() { (PATH=$1; command -v "$2"); }
  '';

  customBwrap = pkgs.writeShellScriptBin "custom-bwrap" "exit 0";
  # Written out of alphabetical order: the list keeps the order declared.
  customHelperB = pkgs.writeShellScriptBin "custom-helper-b" "exit 0";
  customHelperA = pkgs.writeShellScriptBin "custom-helper-a" "exit 0";

  # Named by location only: none of them exists, so a build that read one
  # would fail.
  located =
    (fixtures.mkConfigurationFlake {
      inherit system;
      katabatic = self;
      projects.demo = mkDemo { };
      pool.size = 2;
      runtime = "bwrap";
      hostSettings.nixProgram = "/nonexistent-host/nix-bin/nix";
      hostSettings.runtimes.bwrap = {
        program = "/nonexistent-host/bwrap-bin/bwrap";
        helperPrograms = [
          customHelperA
          "/nonexistent-host/usr/bin/newuidmap"
        ];
      };
    }).packages.${system}.default;

  # Every attribute but `_type` throws, so a build that succeeds proves the
  # disabled Project was never read. The option type only tests
  # `isAttrs x && x ? outPath`, and `?` does not force the value.
  brokenConsumer = {
    _type = "flake";
    rev = throw "the disabled Consumer's rev was read";
    outPath = throw "the disabled Consumer's outPath was read";
    legacyPackages = throw "the outputs are broken";
  };
  withEnabled =
    (fixtures.mkConfigurationFlake {
      inherit system;
      katabatic = self;
      projects.demo = mkDemo { };
      projects.broken = brokenConsumer;
      pool.size = 2;
      runtime = "bwrap";
    }).packages.${system}.default;
  withDisabled =
    (fixtures.mkConfigurationFlake {
      inherit system;
      katabatic = self;
      projects.demo = mkDemo { };
      disabledProjects.broken = brokenConsumer;
      pool.size = 2;
      runtime = "bwrap";
    }).packages.${system}.default;

  twoProjects =
    (configurationFlakeOf {
      alpha = mkDemo { };
      beta = mkDemo { forge.repoSlug = "example/other"; };
    }).packages.${system}.default;

  # Two Projects whose Consumers sit at the given commits.
  pinnedProjects =
    alphaRev: betaRev:
    (configurationFlakeOf {
      alpha = mkDemoAtWith alphaRev [ ] { };
      beta = mkDemoAtWith betaRev [ ] { forge.repoSlug = "example/other"; };
    }).packages.${system}.default;

  # One Consumer flake under two names: an Issue route and a scope are not
  # Driver-valued and a Project entry cannot override them, so both names draw
  # from one queue. It builds only once the second name is disabled.
  oneConsumerTwice =
    let
      consumer = mkDemo { };
    in
    (configurationFlakeWith { second.enabled = false; } {
      first = consumer;
      second = consumer;
    }).packages.${system}.default;

  # Only Nix files, so edits to anything else do not rerun the Nix checks.
  nixSrc = pkgs.lib.fileset.toSource {
    root = ../..;
    fileset = pkgs.lib.fileset.fileFilter (file: file.hasExt "nix") ../..;
  };

  # `twoDriverConsumer` with `extraDrivers` merged over its two Drivers.
  twoDriverConsumerWith =
    extraDrivers:
    let
      connectors =
        with import ./fixtures/connectors.nix {
          inherit spindrift;
          inherit (pkgs) lib;
        }; [ driver ];
    in
    mkDemoWith connectors {
      agents = {
        drivers = {
          fixturedriver = { };
          claude = { };
        }
        // extraDrivers;
        defaultDriver = "fixturedriver";
      };
    };

  # Two Drivers declared by the Consumer flake: `fixturedriver` is its default
  # and `claude` carries a different credential row.
  twoDriverConsumer = twoDriverConsumerWith { };

  # One setting of each kind Katabatic ignores. Its Runtime and Pool size
  # differ from the host's (bwrap, 2), so a build that honoured them shows.
  ignoringConsumer = mkDemo {
    infra.runtime = "podman";
    dispatch = {
      maxParallel = 5;
      maxJobs = 4;
      researchReservation = 1;
      daemonAwakeWindow = "22:00-06:00 Europe/London";
      daemonIdleFloor = "10m";
      continuous.enable = true;
      butler.chores = "bugs";
      security.sources = "dependency";
      security.maxSweepsPerDay = 3;
    };
  };

  # `twoDriverConsumer` with one Driver whose model setting throws. The
  # throw sits in that Driver's own arguments, which only a Project running
  # that Driver forces.
  twoDriverConsumerBreaking =
    broken:
    twoDriverConsumerWith {
      ${broken}.models.default = throw "the ${broken} driver is broken";
    };

  # Runs each jq expression against the built Configuration's description.
  descriptionHolds =
    name: built: expressions:
    pkgs.runCommand name
      {
        nativeBuildInputs = [ pkgs.jq ];
        inherit built;
      }
      ''
        d=$built/description.json
        check() { jq -e "$1" "$d" >/dev/null || { echo "description.json: expected $1" >&2; cat "$d" >&2; exit 1; }; }
        ${builtins.concatStringsSep "\n" (map (e: "check ${pkgs.lib.escapeShellArg e}") expressions)}
        touch $out
      '';

  # The settings that name spindrift's local backend. The failure checks and
  # the disabled-builds check take them from here so they build the same Project.
  localIssueTracker.issues.tracker = "local";
  localCodeForge.forge.backend = "local";

  # A Consumer flake that names spindrift's local backend for `role` fails.
  # The real Consumer is tried for the failure. An eval-fails build has no
  # flake to import, so it gets the export's `key` default spliced in as text.
  localBackendRefused =
    {
      name,
      role,
      key,
      option,
    }:
    let
      consumer = mkDemo option;
      export = consumer.legacyPackages.${system}.spindriftHarnessArguments;
      published = export.drivers.${export.defaultDriver}.defaults.${key};
      evaluated =
        builtins.tryEval
          (configurationFlakeOf { demo = consumer; }).packages.${system}.default.drvPath;
      messaged = evalFails {
        name = "${name}-message";
        configuration = ''
          {
            pool.size = 2;
            runtime = "bwrap";
            projects.myproj.flake = stubFlake // {
              legacyPackages.${system}.spindriftHarnessArguments = {
                spindriftVersion = "${pinnedVersion}";
                defaultDriver = "${export.defaultDriver}";
                drivers.${export.defaultDriver} = {
                  nixpkgs = nixpkgs;
                  system = "${system}";
                  driver = "${export.defaultDriver}";
                  defaults.${key} = "${published}";
                };
              };
            };
          }
        '';
        expect = [
          "myproj"
          role
          "run spindrift from a checkout"
          "fix the Consumer flake and move its Pin"
          "put the Pin back"
          "disable the Project"
        ];
        once = [ "Ways through" ];
      };
    in
    assert
      !evaluated.success || throw "a Configuration whose Consumer names the local ${role} evaluated";
    pkgs.linkFarm name { inherit messaged; };

  # One Project of a clash: a Consumer on the Issue Tracker scope `scope` (a
  # GitHub repository, a Jira project key when `jira`, or a Forgejo repository
  # when `forgejo`) with an Issue `route` (an attrset keyed by kind, or null
  # for none). With a null `baseURL`, Jira falls back to a fixed site and
  # Forgejo to its default host.
  routeSide =
    {
      scope ? "example/demo",
      route ? null,
      jira ? false,
      forgejo ? false,
      baseURL ? null,
    }:
    {
      inherit
        scope
        route
        jira
        forgejo
        baseURL
        ;
      consumer = mkDemo {
        issues =
          pkgs.lib.optionalAttrs (route != null) { inherit route; }
          // pkgs.lib.optionalAttrs jira {
            tracker = "jira";
            jira = {
              baseURL = if baseURL == null then "https://example.invalid" else baseURL;
              projectKey = scope;
            };
          }
          // pkgs.lib.optionalAttrs forgejo {
            tracker = "forgejo";
            forgejo = pkgs.lib.optionalAttrs (baseURL != null) { inherit baseURL; };
          };
        forge.repoSlug = if jira then "example/demo" else scope;
      };
    };

  configurationOf2 =
    alpha: beta:
    (configurationFlakeOf {
      alpha = alpha.consumer;
      beta = beta.consumer;
    }).packages.${system}.default;

  bothEnabled = [
    ".projects.alpha.enabled == true"
    ".projects.beta.enabled == true"
  ];

  # The real Consumers are tried for the failure; the message is matched in an
  # eval-fails build, where there is no flake to import.
  routeClashFails =
    {
      name,
      alpha,
      beta,
      gamma ? null,
      expect,
      sides ? [
        alpha
        beta
      ]
      ++ pkgs.lib.optional (gamma != null) gamma,
      names ? pkgs.lib.take (builtins.length sides) [
        "alpha"
        "beta"
        "gamma"
      ],
    }:
    let
      sidesByName = pkgs.lib.listToAttrs (pkgs.lib.zipListsWith pkgs.lib.nameValuePair names sides);
      export = alpha.consumer.legacyPackages.${system}.spindriftHarnessArguments;
      literal =
        v:
        if builtins.isAttrs v then
          "builtins.fromJSON ${builtins.toJSON (builtins.toJSON v)}"
        else
          builtins.toJSON v;
      defaultsOf =
        side:
        (
          if side.jira then
            {
              issueTracker = "jira";
              jiraBaseURL = if side.baseURL == null then "https://example.invalid" else side.baseURL;
              jiraProjectKey = side.scope;
            }
          else if side.forgejo then
            {
              issueTracker = "forgejo";
              repoSlug = side.scope;
            }
            // pkgs.lib.optionalAttrs (side.baseURL != null) { forgejoBaseURL = side.baseURL; }
          else
            {
              repoSlug = side.scope;
            }
        )
        // pkgs.lib.optionalAttrs (side.route != null) { issueRoute = side.route; };
      projectText = side: ''
        {
          flake = stubFlake // {
            legacyPackages.${system}.spindriftHarnessArguments = {
              spindriftVersion = "${pinnedVersion}";
              defaultDriver = "${export.defaultDriver}";
              drivers.${export.defaultDriver} = {
                nixpkgs = nixpkgs;
                system = "${system}";
                driver = "${export.defaultDriver}";
                ${pkgs.lib.concatStrings (
                  pkgs.lib.mapAttrsToList (k: v: "defaults.${k} = ${literal v};\n") (defaultsOf side)
                )}
              };
            };
          };
        }
      '';
    in
    assert
      !(builtins.tryEval
        (configurationFlakeOf (pkgs.lib.mapAttrs (_: side: side.consumer) sidesByName))
        .packages.${system}.default.drvPath
      ).success
      || throw "a Configuration whose Projects share a queue evaluated";
    evalFails {
      inherit name;
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          ${pkgs.lib.concatStrings (
            pkgs.lib.mapAttrsToList (n: side: "projects.${n} = ${projectText side};\n") sidesByName
          )}
        }
      '';
      expect =
        names
        ++ [
          "Issue route"
          "issues.route"
          "fix the Consumer flake and move its Pin"
          "put the Pin back"
          "disable the Project"
        ]
        ++ expect;
      once = [ "Ways through" ];
    };

  # Store hashes are zeroed because they change with every input, not with the
  # description's shape. Katabatic's own version is masked too, as every release
  # bumps it, and so is tzdata's; other versions count. Reads $katabaticVersion.
  normaliseDescription = pkgs.writeShellScript "normalise-description" ''
    ${pkgs.gnused}/bin/sed -E \
      -e 's|/nix/store/[a-z0-9]{32}-|/nix/store/00000000000000000000000000000000-|g' \
      -e "s|/nix/store/[a-z0-9]{32}-katabatic-$katabaticVersion/|/nix/store/00000000000000000000000000000000-katabatic-VERSION/|g" \
      -e 's|/nix/store/([a-z0-9]{32})-tzdata-[^/]+/|/nix/store/\1-tzdata-VERSION/|g' \
      "$1" | ${pkgs.jq}/bin/jq -S .
  '';

  # The builds `katabatic compare` is tested against, one per file under
  # tests/fixtures/comparison-builds/. Each is the base build with one respect
  # changed, so a comparison of it with the base shows exactly that.
  comparisonPinMoved = "89abcdef0123456789abcdef0123456789abcdef";
  comparisonBuild =
    {
      rev ? "0123456789abcdef0123456789abcdef01234567",
      consumer ? { },
      entry ? { },
      hostSettings ? { },
      # `demo` is the one the other arguments shape. Each other Project gets
      # its own repo slug, as the builder rejects two sharing an Issue route.
      projects ? [ "demo" ],
      disabled ? [ ],
      consumers ? { },
      poolSize ? 2,
      movedSpindrift ? false,
      revision ? null,
    }:
    let
      flakeOf =
        name:
        mkDemoAtWith rev [ ] (
          pkgs.lib.recursiveUpdate (
            if name == "demo" then consumer else { forge.repoSlug = "example/${name}"; }
          ) (consumers.${name} or { })
        );
      entryOf =
        name:
        {
          # Named by location only: the file does not exist.
          secretsFile = "/srv/secrets/${name}.env";
        }
        // pkgs.lib.optionalAttrs (name == "demo") entry;
    in
    (fixtures.mkConfigurationFlake {
      inherit system hostSettings revision;
      katabatic =
        if movedSpindrift then
          self
          // {
            lib = self.lib // {
              mkConfiguration = import ../configuration {
                inherit nixpkgs spindrift crate;
                # Katabatic's own spindrift, one patch release on. The Consumers
                # keep the real pin, so the two versions differ within one
                # breaking series.
                spindriftVersion = inSeriesNewerVersion;
              };
            };
          }
        else
          self;
      projects = pkgs.lib.genAttrs (pkgs.lib.subtractLists disabled projects) flakeOf;
      disabledProjects = pkgs.lib.genAttrs disabled flakeOf;
      projectEntries = pkgs.lib.genAttrs projects entryOf;
      pool.size = poolSize;
      runtime = "bwrap";
    }).packages.${system}.default;

  comparisonBoxOnly = {
    rev = comparisonPinMoved;
    consumer.agents.lint.enable = true;
  };

  comparisonOpencode = {
    # opencode takes `<provider>/<model>` ids, so the Consumer flake that declares it names them.
    consumer.agents.drivers.opencode.models = {
      default = "anthropic/claude-sonnet-5-5";
      scout = "anthropic/claude-haiku-5-5";
      review = "anthropic/claude-opus-5-5";
    };
    entry.driver = "opencode";
  };

  comparisonBuilds = {
    "base.json" = { };
    "box-only.json" = comparisonBoxOnly;
    "changed.json" = comparisonBoxOnly // {
      consumer = comparisonBoxOnly.consumer // {
        git.merge.policy = "manual";
      };
    };
    "issue-tracker.json".consumer.issues.tracker = "forgejo";
    # A Tracker scope is the repo slug, or the project key on Jira, so it
    # cannot move alone: this one moves with the Issue Tracker's name.
    "scope.json".consumer.issues = {
      tracker = "jira";
      jira = {
        baseURL = "https://example.invalid";
        projectKey = "ENG";
      };
    };
    "target-repo.json".consumer.forge.repoSlug = "example/other";
    "landing.json".consumer.git.merge.policy = "manual";
    "credentials.json".consumer.forge.backend = "forgejo";
    "model.json".consumer.agents.models.default = "claude-opus-4-5";
    "dispatch.json".consumer.dispatch.continuous.enable = true;
    "runtime.json".entry.runtime = "podman";
    # A different package behind `bwrap`, so the Runtime program is another store path.
    "runtime-program.json".hostSettings.runtimes.bwrap.program =
      pkgs.writeShellScriptBin "bwrap" ''exec ${pkgs.bubblewrap}/bin/bwrap "$@"'';
    # A program the host's secret commands may run by bare name.
    "secret-command-programs.json".hostSettings.secretCommandPrograms = [
      (pkgs.writeShellScriptBin "jq" "exit 0")
    ];
    "driver.json" = comparisonOpencode;
    # The same Driver with only the review tier moved onto a prefix a credential rule is gated on.
    "tier.json" = comparisonOpencode // {
      consumer.agents.drivers.opencode.models =
        comparisonOpencode.consumer.agents.drivers.opencode.models
        // {
          review = "github-copilot/gpt-5";
        };
    };
    "no-secrets-file.json".entry.secretsFile = null;
    "weight.json".entry.weight = 3;
    "cap.json".entry.cap = 2;
    "model-account.json".entry.modelAccount = "team-b";
    # Only a longer ceiling than the host's 600 is allowed.
    "probe-idle-ceiling.json".entry.probe.idleCeiling = 1200;
    # Projects that come, go, wake and sleep between two builds, on a host with
    # a larger Pool and a Katabatic whose spindrift is a patch release on.
    "projects-before.json" = {
      projects = [
        "demo"
        "gone"
        "sleeper"
        "waking"
      ];
      disabled = [ "waking" ];
    };
    "projects-after.json" = {
      projects = [
        "demo"
        "fresh"
        "sleeper"
        "waking"
      ];
      disabled = [ "sleeper" ];
      # A setting bwrap does not honour, so `fresh` lists it as ignored.
      consumers.fresh.infra.image.extraClosures = _: [ ];
      poolSize = 3;
      movedSpindrift = true;
    };
    "awake-window.json" = {
      entry.awakeWindow = [
        {
          start = "09:00";
          end = "17:00";
          days = [
            "mon"
            "tue"
          ];
        }
      ];
      hostSettings.timeZone = "Europe/London";
    };
    "host-settings.json" = {
      hostSettings = {
        extraVars = {
          EXTRA_ONE = "1";
          EXTRA_TWO = "2";
        };
        probe.baseInterval = 30;
        secretsFile = "/srv/secrets/host.env";
      };
      revision = "fedcba9876543210fedcba9876543210fedcba98";
    };
  };

in
{
  nix-format = pkgs.runCommand "nix-format" { nativeBuildInputs = [ pkgs.nixfmt ]; } ''
    cd ${nixSrc}
    find . -type f -name '*.nix' -print0 | sort -z | xargs -0 nixfmt --check
    touch $out
  '';

  katabatic-license-is-mit =
    assert
      self.packages.${system}.katabatic.meta.license.spdxId == "MIT"
      || throw "the flake's katabatic package does not report MIT as its license";
    pkgs.runCommand "katabatic-license-is-mit" { } "touch $out";

  # The preact-advisories workflow checks the flake's pinned version, so it
  # must be the Preact the build and the dev shells actually use.
  preact-version-is-what-builds =
    let
      preact = self.packages.${system}.preact;
      preactPath = "${preact}";
    in
    assert
      (builtins.isString preact.version && preact.version != "")
      || throw "the flake's preact package carries no version";
    assert
      (
        self.devShells.${system}.ci.KATABATIC_PREACT == preactPath
        && self.devShells.${system}.default.KATABATIC_PREACT == preactPath
        && self.packages.${system}.katabatic.KATABATIC_PREACT == preactPath
      )
      || throw "the flake's preact package is not the Preact the build uses";
    pkgs.runCommand "preact-version-is-what-builds" { } "touch $out";

  ci-docs-only = pkgs.runCommand "ci-docs-only" { nativeBuildInputs = [ pkgs.git ]; } ''
    status=0
    expect() {
      want=$1
      got=0
      printf '%s' "$2" | bash ${../../.github/ci/docs-only} || got=$?
      if [ "$got" -ne "$want" ]; then
        echo "misclassified (want exit $want, got $got): $2" >&2
        status=1
      fi
    }

    expect 0 $'docs/reference.md\nCHANGELOG.md\ndocs/adr/0001-x.md'
    for path in \
      flake.nix \
      flake.lock \
      nix/checks/default.nix \
      Cargo.toml \
      Cargo.lock \
      src/main.rs \
      tests/fixtures/description.json \
      nix/checks/fixtures/tracker-fragments/fixturetracker/filer-dedup.md \
      examples/stand_in.rs \
      .github/workflows/ci.yml \
      .github/ci/docs-only \
      .github/ci/program-only; do
      expect 1 "$path"
    done
    expect 1 $'docs/reference.md\nsrc/main.rs'
    expect 1 ""

    # The workflow passes a base and head, so these pin what git reports for them.
    export HOME=$TMPDIR GIT_CONFIG_NOSYSTEM=1
    git init -q repo
    cd repo
    git config user.name ci
    git config user.email ci@example.invalid
    mkdir src nix docs
    echo 'fn main() {}' > src/lib.rs
    echo '{ }' > nix/f.nix
    git add .
    git commit -qm base
    expect_range() {
      want=$1
      got=0
      bash ${../../.github/ci/docs-only} HEAD^1 HEAD || got=$?
      if [ "$got" -ne "$want" ]; then
        echo "misclassified range (want exit $want, got $got): $2" >&2
        status=1
      fi
    }

    echo '# x' > docs/x.md
    git add .
    git commit -qm docs
    expect_range 0 "docs/x.md added"

    # Identical content, so git's rename detection fires and would list only docs/lib.rs.
    git mv src/lib.rs docs/lib.rs
    git commit -qm rename
    expect_range 1 "src/lib.rs renamed into docs/"
    cd ..

    [ "$status" -eq 0 ]
    touch $out
  '';

  ci-preact-advisories = pkgs.runCommand "ci-preact-advisories" { } ''
    status=0
    mkdir bin
    # Stands in for `gh api ... --jq`, which prints the already-filtered lines.
    cat > bin/gh <<'EOF'
    #!${pkgs.runtimeShell}
    echo "$*" >> "$GH_LOG"
    [ -z "''${FAKE_GH_FAIL:-}" ] || { echo "gh: HTTP 502" >&2; exit 1; }
    printf '%s' "''${FAKE_GH_OUT:-}"
    EOF
    chmod +x bin/gh
    export PATH=$PWD/bin:$PATH GH_LOG=$PWD/gh.log

    expect() {
      want=$1
      shift
      got=0
      : > "$GH_LOG"
      bash ${../../.github/ci/preact-advisories} "$@" > out.txt 2> err.txt || got=$?
      if [ "$got" -ne "$want" ]; then
        echo "wrong exit (want $want, got $got): $*" >&2
        cat out.txt err.txt >&2
        status=1
      fi
    }
    expect_called() {
      if ! grep -qF -- "$1" "$GH_LOG"; then
        echo "gh was not called with: $1" >&2
        cat "$GH_LOG" >&2
        status=1
      fi
    }
    expect_not_called() {
      if [ -s "$GH_LOG" ]; then
        echo "gh was called for an invalid version: $1" >&2
        status=1
      fi
    }

    expect 0 11.3.0
    expect_called "--method GET"
    expect_called "ecosystem=npm"
    expect_called "affects=preact@11.3.0"
    grep -q 'no published advisory covers preact@11.3.0' out.txt || { echo "missing all-clear line" >&2; status=1; }

    FAKE_GH_OUT=$'GHSA-36hm-qxxp-pg3m\thigh\tJSON VNode Injection\thttps://github.com/advisories/GHSA-36hm-qxxp-pg3m\n' \
      expect 1 10.26.5
    expect_called "affects=preact@10.26.5"
    grep -q GHSA-36hm-qxxp-pg3m out.txt || { echo "advisory not reported" >&2; status=1; }

    FAKE_GH_FAIL=1 expect 3 11.3.0
    ! grep -q 'no published advisory' out.txt err.txt || { echo "gh failure read as clean" >&2; status=1; }

    for bad in "" "^11.3.0" "11.3" "latest" "11.3.0 --foo" "v11.3.0" "11.3.0;x"; do
      expect 2 "$bad"
      expect_not_called "$bad"
    done
    expect 2
    expect_not_called "no argument"
    expect 2 11.3.0 extra
    expect_not_called "extra argument"
    expect 0 11.4.0-rc.1+build.5

    [ "$status" -eq 0 ]
    touch $out
  '';

  ci-program-only = pkgs.runCommand "ci-program-only" { nativeBuildInputs = [ pkgs.git ]; } ''
    status=0
    expect() {
      want=$1
      got=0
      printf '%s' "$2" | bash ${../../.github/ci}/program-only || got=$?
      if [ "$got" -ne "$want" ]; then
        echo "misclassified (want exit $want, got $got): $2" >&2
        status=1
      fi
    }

    for path in src/main.rs tests/cli.rs tests/common/mod.rs; do
      expect 0 "$path"
    done
    expect 0 $'docs/reference.md\nsrc/main.rs\ntests/cli.rs'
    expect 0 $'docs/reference.md\nCHANGELOG.md'
    expect 0 $'nix/checks/browser/driver.py'
    expect 0 $'nix/checks/browser/driver.py\nsrc/main.rs'
    expect 0 $'docs/reference.md\nnix/checks/browser/driver.py\nsrc/main.rs'
    expect 1 $'nix/checks/browser/driver.py\nnix/checks/browser/default.nix'
    expect 1 $'nix/checks/browser/driver.py\ntests/fixtures/description.json'
    expect 1 $'nix/checks/browser/driver.py\nflake.nix'
    for path in \
      flake.nix \
      flake.lock \
      nix/checks/default.nix \
      Cargo.toml \
      Cargo.lock \
      tests/fixtures/description.json \
      tests/fixtures/x.rs \
      examples/stand_in.rs \
      .github/workflows/ci.yml \
      .github/ci/docs-only \
      .github/ci/program-only \
      src/foo.nix \
      src/sub/default.nix; do
      expect 1 "$path"
    done
    expect 1 $'src/main.rs\nCargo.toml'
    expect 1 ""

    export HOME=$TMPDIR GIT_CONFIG_NOSYSTEM=1
    git init -q repo
    cd repo
    git config user.name ci
    git config user.email ci@example.invalid
    mkdir src tests
    echo 'fn main() {}' > src/lib.rs
    mkdir tests/fixtures
    echo '{}' > tests/fixtures/f.json
    git add .
    git commit -qm base
    expect_range() {
      want=$1
      got=0
      bash ${../../.github/ci}/program-only HEAD^1 HEAD || got=$?
      if [ "$got" -ne "$want" ]; then
        echo "misclassified range (want exit $want, got $got): $2" >&2
        status=1
      fi
    }

    echo '// x' >> src/lib.rs
    git commit -qam src
    expect_range 0 "src/lib.rs edited"

    mkdir -p nix/checks/browser
    echo '# x' > nix/checks/browser/driver.py
    git add nix/checks/browser/driver.py
    git commit -qm driver
    expect_range 0 "nix/checks/browser/driver.py added"

    echo '[]' > tests/fixtures/f.json
    git commit -qam fixture
    expect_range 1 "tests/fixtures/f.json edited"

    git mv src/lib.rs src/lib.nix
    git commit -qm nix
    expect_range 1 "src/lib.rs renamed to src/lib.nix"

    git mv tests/fixtures/f.json tests/f.rs
    git commit -qm fixture-rename
    expect_range 1 "tests/fixtures/f.json renamed to tests/f.rs"
    cd ..

    [ "$status" -eq 0 ]
    touch $out
  '';

  nix-lint =
    pkgs.runCommand "nix-lint"
      {
        nativeBuildInputs = [
          pkgs.statix
          pkgs.deadnix
        ];
      }
      ''
        cd ${nixSrc}
        # Run both linters so one build reports every finding, then fail if either did.
        status=0
        statix check . || status=1
        deadnix --fail . || status=1
        [ "$status" -eq 0 ]
        touch $out
      '';

  rejection-failure-reports-missing-text =
    failureLogHolds "rejection-failure-reports-missing-text"
      {
        configuration = rejectedConfiguration;
        expect = [ "text the message cannot contain" ];
      }
      [
        "message does not mention: text the message cannot contain"
        "pool.size"
      ];
  # Even a valid Configuration fails to evaluate against the helper's dummy
  # store, so the accepted branch is reached through a stand-in expression.
  rejection-failure-reports-acceptance =
    logHolds "rejection-failure-reports-acceptance"
      (
        (evalFails {
          name = "rejection-failure-reports-acceptance-subject";
          configuration = rejectedConfiguration;
          expect = [ ];
        }).overrideAttrs
          {
            expression = pkgs.writeText "accepted.nix" ''builtins.trace "stand-in stderr" { drvPath = "accepted"; }'';
          }
      )
      [
        "evaluation succeeded; expected it to fail"
        "stand-in stderr"
      ];
  # A passing rejection check leaves nothing in the build log: the message it
  # matched belongs there only when a match fails.
  rejection-pass-is-quiet =
    let
      passing = capture (evalFails {
        name = "rejection-pass-is-quiet-subject";
        configuration = rejectedConfiguration;
        expect = [ "pool.size" ];
      });
    in
    pkgs.runCommand "rejection-pass-is-quiet" { inherit passing; } ''
      [ "$(cat $passing/status)" = 0 ] || { echo "passing check failed" >&2; cat "$passing/log" >&2; exit 1; }
      for text in pool.size error:; do
        ! grep -qF -- "$text" "$passing/log" || { echo "passing check logged: $text" >&2; cat "$passing/log" >&2; exit 1; }
      done
      touch $out
    '';
  # The stand-in keeps the repeat count off Nix's own message layout; the
  # message is concatenated so the source excerpt Nix prints does not repeat it.
  rejection-failure-reports-repeated-text =
    logHolds "rejection-failure-reports-repeated-text"
      (
        (evalFails {
          name = "rejection-failure-reports-repeated-text-subject";
          configuration = rejectedConfiguration;
          expect = [ "twice" ];
          once = [ "twice" ];
        }).overrideAttrs
          {
            expression = pkgs.writeText "repeated.nix" ''throw ("tw" + "ice " + "tw" + "ice")'';
          }
      )
      [
        "message mentions twice 2 times, expected once"
        "twice twice"
      ];
  rejection-failure-reports-absent-once-text =
    failureLogHolds "rejection-failure-reports-absent-once-text"
      {
        configuration = rejectedConfiguration;
        expect = [ "pool.size" ];
        once = [ "text the message cannot contain" ];
      }
      [
        "message mentions text the message cannot contain 0 times, expected once"
        "pool.size"
      ];

  disabled-project-is-not-evaluated =
    assert !(builtins.tryEval withEnabled.drvPath).success;
    pkgs.runCommand "disabled-project-is-not-evaluated" {
      inherit withDisabled;
    } "[ -x $withDisabled/projects/demo/launcher ] && touch $out";

  # The Projects the two consumer-local-* checks refuse build once disabled.
  local-backend-disabled-builds =
    let
      built =
        (fixtures.mkConfigurationFlake {
          inherit system;
          katabatic = self;
          projects.demo = mkDemo { };
          disabledProjects.local-issue-tracker = mkDemo localIssueTracker;
          disabledProjects.local-code-forge = mkDemo localCodeForge;
          pool.size = 2;
          runtime = "bwrap";
        }).packages.${system}.default;
    in
    pkgs.runCommand "local-backend-disabled-builds" { inherit built; } ''
      [ -x $built/projects/demo/launcher ] || { echo "no harness for the enabled Project" >&2; exit 1; }
      for p in local-issue-tracker local-code-forge; do
        [ ! -e "$built/projects/$p" ] || { echo "the result holds a harness for the disabled Project $p" >&2; exit 1; }
      done
      touch $out
    '';

  disabled-project-in-description =
    pkgs.runCommand "disabled-project-in-description"
      {
        nativeBuildInputs = [ pkgs.jq ];
        inherit withDisabled;
      }
      ''
        d=$withDisabled/description.json
        check() { jq -e "$1" "$d" >/dev/null || { echo "description.json: expected $1" >&2; cat "$d" >&2; exit 1; }; }
        check '.projects | keys == ["broken", "demo"]'
        check '.projects.broken == {enabled: false}'
        check '.projects.demo.enabled == true'
        [ -x "$withDisabled/projects/demo/launcher" ] || { echo "no harness for the enabled Project" >&2; exit 1; }
        [ ! -e "$withDisabled/projects/broken" ] || {
          echo "the result holds a harness for the disabled Project" >&2
          ls "$withDisabled/projects" >&2
          exit 1
        }
        touch $out
      '';

  two-projects-build =
    pkgs.runCommand "two-projects-build"
      {
        nativeBuildInputs = [ pkgs.jq ];
        inherit twoProjects;
      }
      ''
        d=$twoProjects/description.json
        check() { jq -e "$1" "$d" >/dev/null || { echo "description.json: expected $1" >&2; cat "$d" >&2; exit 1; }; }
        check '.projects | keys == ["alpha", "beta"]'
        check '.projects.alpha.enabled == true'
        check '.projects.beta.enabled == true'
        for n in alpha beta; do
          [ -x "$twoProjects/projects/$n/launcher" ] || { echo "no harness for Project $n" >&2; exit 1; }
        done
        touch $out
      '';

  # The two names are two Projects, so with both enabled they draw from one queue
  # and the build fails naming both.
  one-consumer-under-two-names =
    let
      side = routeSide { };
    in
    routeClashFails {
      name = "one-consumer-under-two-names";
      names = [
        "first"
        "second"
      ];
      alpha = side;
      beta = side;
      expect = [ "no Issue route" ];
    };

  # Disabling one name leaves the other with its harness.
  one-consumer-under-two-names-one-disabled =
    pkgs.runCommand "one-consumer-under-two-names-one-disabled"
      {
        nativeBuildInputs = [ pkgs.jq ];
        inherit oneConsumerTwice;
      }
      ''
        d=$oneConsumerTwice/description.json
        check() { jq -e "$1" "$d" >/dev/null || { echo "description.json: expected $1" >&2; cat "$d" >&2; exit 1; }; }
        check '.projects | keys == ["first", "second"]'
        check '.projects.first.enabled == true'
        check '.projects.second.enabled == false'
        [ -x "$oneConsumerTwice/projects/first/launcher" ] || { echo "no harness for Project first" >&2; exit 1; }
        [ ! -e "$oneConsumerTwice/projects/second" ] || { echo "the result holds a harness for the disabled Project second" >&2; exit 1; }
        touch $out
      '';

  # Moving one Consumer's commit changes only that Project's Pin.
  pin-moves-with-its-own-commit =
    let
      commitA = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
      commitB = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
      commitC = "cccccccccccccccccccccccccccccccccccccccc";
      before = pinnedProjects commitA commitC;
      after = pinnedProjects commitB commitC;
    in
    pkgs.runCommand "pin-moves-with-its-own-commit"
      {
        nativeBuildInputs = [ pkgs.jq ];
        inherit before after;
      }
      ''
        pin() { jq -r ".projects.$2.pin" "$1/description.json"; }
        expect() {
          [ "$1" = "$2" ] || { echo "expected $3 to be $2, got $1" >&2; exit 1; }
        }
        expect "$(pin $before alpha)" ${commitA} "alpha's Pin before"
        expect "$(pin $after alpha)" ${commitB} "alpha's Pin after"
        expect "$(pin $before beta)" ${commitC} "beta's Pin before"
        expect "$(pin $after beta)" ${commitC} "beta's Pin after"
        touch $out
      '';

  configuration-builds =
    pkgs.runCommand "configuration-builds"
      {
        nativeBuildInputs = [ pkgs.jq ];
        inherit configuration;
        inherit (pkgs)
          bubblewrap
          passt
          dash
          nix
          ;
      }
      ''
        d=$configuration/description.json
        # What the pinned spindrift's own binary reports, not the manifest the builder reads.
        spindriftVersion=$("$configuration/projects/demo/launcher" --version | sed -n 's/^spindrift \([^ ]*\) .*/\1/p')
        [ -n "$spindriftVersion" ] || { echo "the launcher reports no spindrift version" >&2; exit 1; }
        check() { jq -e "$1" "$d" >/dev/null || { echo "description.json: expected $1" >&2; cat "$d" >&2; exit 1; }; }
        check '.host.pool.size == 2'
        check '.host.runtime == "bwrap"'
        check 'has("revision") | not'
        check '.host | has("secretsFile") | not'
        check '.spindriftVersion == "'"$spindriftVersion"'"'
        check '.projects | keys == ["demo"]'
        check '.projects.demo.pin == "0123456789abcdef0123456789abcdef01234567"'
        check '.projects.demo.driver == "claude"'
        check '.projects.demo.runtime == "bwrap"'
        check '.projects.demo.enabled == true'
        check '.projects.demo.spindriftVersion == "'"$spindriftVersion"'"'
        check '.projects.demo.helperPrograms | length == 2'
        # Each program is alone in its directory, under its own name, and is
        # Katabatic's own build.
        program=$(jq -r .projects.demo.runtimeProgram "$d")
        pasta=$(jq -r '.projects.demo.helperPrograms[0]' "$d")
        for p in "$program" "$pasta"; do
          [ "$(ls "$(dirname "$p")")" = "$(basename "$p")" ] || {
            echo "description.json: '$p' is not alone in its directory" >&2
            exit 1
          }
        done
        [ "$(basename "$program")" = bwrap ] && [ "$(readlink -f "$program")" = "$(readlink -f "$bubblewrap/bin/bwrap")" ] || {
          echo "description.json: the runtime program '$program' is not Katabatic's bwrap" >&2
          exit 1
        }
        [ "$(basename "$pasta")" = pasta ] && [ "$(readlink -f "$pasta")" = "$(readlink -f "$passt/bin/pasta")" ] || {
          echo "description.json: the first helper '$pasta' is not Katabatic's pasta" >&2
          exit 1
        }
        # The Nix program is the Box build's, so it is host-wide, alone in its
        # directory, and Katabatic's own build.
        nixProgram=$(jq -r .host.nixProgram "$d")
        [ "$(basename "$nixProgram")" = nix ] && [ "$(ls "$(dirname "$nixProgram")")" = nix ] || {
          echo "description.json: the Nix program '$nixProgram' is not alone in its directory" >&2
          exit 1
        }
        [ "$(readlink -f "$nixProgram")" = "$(readlink -f "$nix/bin/nix")" ] || {
          echo "description.json: the Nix program '$nixProgram' is not Katabatic's nix" >&2
          exit 1
        }
        # The launcher's pasta runs `sh` by bare name, so the shell is a helper
        # too, alone in its directory so nothing else lands on the search path.
        sh=$(jq -r '.projects.demo.helperPrograms[] | select(endswith("/bin/sh"))' "$d")
        [ "$(basename "$sh")" = sh ] && [ "$(ls "$(dirname "$sh")")" = sh ] || {
          echo "description.json: the shell helper '$sh' is not alone in its directory" >&2
          exit 1
        }
        [ "$(readlink -f "$sh")" = "$dash/bin/dash" ] || {
          echo "description.json: the shell helper '$sh' is not Katabatic's dash" >&2
          exit 1
        }
        # The real program, not the wrapper the result's bin/ holds.
        program=$(grep -o '/nix/store/[^ ]*/bin/katabatic' "$configuration/bin/katabatic")
        check '.katabatic == "'"$program"'"'
        check '.projects.demo.settings.REPO_SLUG == "example/demo"'
        check '.projects.demo.settings.ISSUE_TRACKER == "github"'
        check '.projects.demo.issueTracker == {name: "github", scope: "example/demo", route: ""}'
        check '.projects.demo.hasPullRequests == true'
        # The default claude Driver's one rule, alternatives kept together, then
        # the backend the harness uses as tracker and forge (GitHub). Forgejo is
        # registered but unused, so its credential is not needed.
        check '.projects.demo.credentials == [{anyOf: ["CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_API_KEY"]}, {anyOf: ["GH_TOKEN"]}]'
        check '.projects.demo | has("credentialNames") | not'
        launcher=$(jq -r .projects.demo.launcher "$d")
        [ -x "$launcher" ] || { echo "launcher $launcher is not an executable" >&2; exit 1; }
        # Spindrift's own program, not a Katabatic script: the launcher's
        # search path comes only from the program.
        [ "$(basename "$launcher")" = spindrift ] || { echo "launcher $launcher is not spindrift's program" >&2; exit 1; }
        # It runs spindrift's launcher binary itself, not a further script.
        grep -qE '^exec /nix/store/[^/ ]*-spindrift-launcher-[^/ ]*/bin/launcher ' "$launcher" || {
          echo "launcher $launcher does not exec spindrift's launcher binary" >&2
          exit 1
        }
        [ "$(readlink "$configuration/projects/demo/launcher")" = "$launcher" ] || {
          echo "projects/demo/launcher does not link to the description's launcher" >&2
          exit 1
        }
        # Only the program builds the launcher's search path: spindrift's own
        # wrapper adds its tools, never the runtime's or a helper's directory.
        for p in $(jq -r '.projects.demo | .runtimeProgram, .helperPrograms[]' "$d"); do
          if grep -qF "$(dirname "$p")" "$launcher"; then
            echo "launcher $launcher puts $(dirname "$p") on PATH" >&2
            exit 1
          fi
        done
        touch $out
      '';

  # A declared helper list replaces the default one, so the default pasta and
  # shell are absent; each program reaches the description under its own name.
  declared-programs-in-description =
    let
      customNix = pkgs.writeShellScriptBin "nix-wrapped" "exit 0";
      declared =
        (fixtures.mkConfigurationFlake {
          inherit system;
          katabatic = self;
          projects.demo = mkDemo { };
          pool.size = 2;
          runtime = "bwrap";
          hostSettings.nixProgram = customNix;
          hostSettings.runtimes.bwrap = {
            program = customBwrap;
            helperPrograms = [
              customHelperB
              customHelperA
            ];
          };
        }).packages.${system}.default;
    in
    pkgs.runCommand "declared-programs-in-description"
      {
        nativeBuildInputs = [ pkgs.jq ];
        inherit
          declared
          customBwrap
          customHelperA
          customHelperB
          customNix
          ;
      }
      ''
        d=$declared/description.json
        jq -e '.projects.demo.helperPrograms | length == 2' "$d" >/dev/null || {
          echo "description.json: expected exactly the two declared helpers" >&2
          jq .projects.demo.helperPrograms "$d" >&2
          exit 1
        }
        program=$(jq -r .projects.demo.runtimeProgram "$d")
        helperB=$(jq -r '.projects.demo.helperPrograms[0]' "$d")
        helperA=$(jq -r '.projects.demo.helperPrograms[1]' "$d")
        # Each program is alone in its directory. The bwrap and Nix programs
        # are named `bwrap` and `nix` whatever their package calls them.
        [ "$(basename "$program")" = bwrap ] && [ "$(ls "$(dirname "$program")")" = bwrap ] || {
          echo "the bwrap program '$program' is not alone in its directory" >&2
          exit 1
        }
        [ "$(basename "$helperB")" = custom-helper-b ] && [ "$(ls "$(dirname "$helperB")")" = custom-helper-b ] || {
          echo "the helper '$helperB' is not alone in its directory" >&2
          exit 1
        }
        [ "$(basename "$helperA")" = custom-helper-a ] && [ "$(ls "$(dirname "$helperA")")" = custom-helper-a ] || {
          echo "the helper '$helperA' is not alone in its directory" >&2
          exit 1
        }
        [ "$(readlink -f "$program")" = "$customBwrap/bin/custom-bwrap" ] || {
          echo "the bwrap program is not the declared one" >&2
          exit 1
        }
        [ "$(readlink -f "$helperB")" = "$customHelperB/bin/custom-helper-b" ] || {
          echo "the first helper is not the declared one" >&2
          exit 1
        }
        [ "$(readlink -f "$helperA")" = "$customHelperA/bin/custom-helper-a" ] || {
          echo "the second helper is not the declared one" >&2
          exit 1
        }
        nixProgram=$(jq -r .host.nixProgram "$d")
        [ "$(basename "$nixProgram")" = nix ] && [ "$(ls "$(dirname "$nixProgram")")" = nix ] || {
          echo "the Nix program '$nixProgram' is not alone in its directory" >&2
          exit 1
        }
        [ "$(readlink -f "$nixProgram")" = "$customNix/bin/nix-wrapped" ] || {
          echo "the Nix program is not the declared one" >&2
          exit 1
        }
        touch $out
      '';

  # An empty environment has no PATH, so the program can find no `nix` or
  # other program: it has only its own build's description.
  result-holds-the-program = pkgs.runCommand "result-holds-the-program" { inherit configuration; } ''
    p=$configuration/bin/katabatic
    [ -x "$p" ] || { echo "$p is not an executable" >&2; exit 1; }
    env -i "$p" || { echo "the program did not read its own build's description" >&2; exit 1; }
    touch $out
  '';

  # The build's Dashboard reads its own build's description too, so it needs no flag but the
  # State root. A bad flag is refused with the usage, which proves the wrapper reaches the program.
  result-holds-the-dashboard =
    pkgs.runCommand "result-holds-the-dashboard" { inherit configuration; }
      ''
        p=$configuration/bin/katabatic-dashboard
        [ -x "$p" ] || { echo "$p is not an executable" >&2; exit 1; }
        grep -qF -- "--description $configuration/description.json" "$p" || {
          echo "the Dashboard wrapper does not name its own build's description" >&2
          exit 1
        }
        code=0
        env -i "$p" --no-such-flag 2> err || code=$?
        cat err >&2
        [ "$code" = 2 ] || { echo "a bad flag exits $code, not 2" >&2; exit 1; }
        grep -qF 'usage: katabatic-dashboard' err || { echo "the Dashboard did not print its usage" >&2; exit 1; }
        touch $out
      '';

  # The build's own program passes `--description` first, and Apply and status must still run as
  # they do on the bare program. Applied from a copy: a build in the store is registered as a
  # garbage-collector root, which a build sandbox has no Nix store to do.
  result-applies-and-reports-like-the-program =
    pkgs.runCommand "result-applies-and-reports-like-the-program"
      {
        inherit configuration;
        nativeBuildInputs = [ pkgs.jq ];
      }
      ''
        real=$(grep -o '/nix/store/[^ ]*/bin/katabatic' "$configuration/bin/katabatic")
        cp -r "$configuration" build
        build=$(realpath build)
        mkdir wrapped bare
        # Output with the paths that differ between the two runs made alike.
        alike() { sed -e "s|$build|BUILD|g" -e "s|$PWD/wrapped|ROOT|g" -e "s|$PWD/bare|ROOT|g" "$1"; }

        code=0
        build/bin/katabatic apply build --state-root "$PWD/wrapped" > wrapped.out 2> wrapped.err || code=$?
        bareCode=0
        "$real" apply build --state-root "$PWD/bare" > bare.out 2> bare.err || bareCode=$?
        cat wrapped.out wrapped.err >&2
        [ "$code" = 0 ] || { echo "the build's program failed to apply (exit $code)" >&2; exit 1; }
        [ "$bareCode" = 0 ] || { echo "the bare program failed to apply (exit $bareCode)" >&2; exit 1; }
        [ "$(readlink -f wrapped/applied)" = "$build" ] || { echo "the build's program did not make the build Applied" >&2; exit 1; }
        [ "$(alike wrapped.out)" = "$(alike bare.out)" ] && [ "$(alike wrapped.err)" = "$(alike bare.err)" ] || {
          echo "the build's program applies differently from the bare program" >&2
          exit 1
        }

        echo '{"schema": 1, "at": "2024-01-01T00:00:00Z"}' > wrapped/status.json
        # `ageSeconds` is the one field that moves between runs.
        shown() { "$@" --json --state-root "$PWD/wrapped" | jq -S 'del(.ageSeconds)'; }
        [ "$(shown build/bin/katabatic status)" = "$(shown "$real" status)" ] || {
          echo "the build's program reports a different status from the bare program" >&2
          exit 1
        }
        [ "$(shown wrapped/applied/bin/katabatic status)" = "$(shown "$real" status)" ] || {
          echo "the Applied build's program reports a different status from the bare program" >&2
          exit 1
        }
        "$real" status --state-root "$PWD/wrapped" > bare-human.out
        build/bin/katabatic status --state-root "$PWD/wrapped" > human.out || { echo "the build's program failed to report the status" >&2; exit 1; }
        wrapped/applied/bin/katabatic status --state-root "$PWD/wrapped" > applied.out || { echo "the Applied build's program failed to report the status" >&2; exit 1; }
        aged() { sed 's/^\(Status written .*\), .* ago\.$/\1, AGE ago./' "$1"; }
        [ "$(aged human.out)" = "$(aged bare-human.out)" ] && [ "$(aged applied.out)" = "$(aged bare-human.out)" ] || {
          echo "the build's program words the status differently from the bare program" >&2
          exit 1
        }

        # A mistaken use must refuse as the bare program does, not read the flags as something else.
        code=0
        build/bin/katabatic status > /dev/null 2>&1 || code=$?
        bareCode=0
        "$real" status > /dev/null 2>&1 || bareCode=$?
        [ "$code" = "$bareCode" ] && [ "$code" != 0 ] || {
          echo "status without a State root exits $code in the build's program, $bareCode in the bare program" >&2
          exit 1
        }
        chmod -R u+w build
        touch $out
      '';

  program-refuses-an-unreadable-description =
    pkgs.runCommand "program-refuses-an-unreadable-description" { inherit configuration; }
      ''
        real=$(grep -o '/nix/store/[^ ]*/bin/katabatic' "$configuration/bin/katabatic")
        mkdir copy
        head -c 20 "$configuration/description.json" > copy/description.json
        if "$real" --description copy/description.json 2> err; then
          echo "the program accepted a truncated description" >&2
          exit 1
        fi
        cat err >&2
        grep -qF 'cannot read the description of the build at copy: EOF while parsing' err || {
          echo "the refusal does not name the build and the reason" >&2
          exit 1
        }
        touch $out
      '';

  # The Issue route and the Tracker scope the operator sees are the harness's own
  # resolved ones, whichever tracker the Consumer picks.
  issue-tracker-scope-and-route =
    let
      routed = configurationOf (mkDemo {
        issues.route = {
          label = "orders-api";
        };
      });
      onJira = configurationOf (mkDemo {
        issues = {
          tracker = "jira";
          route = {
            label = "orders-api";
            component = "billing";
          };
          jira = {
            baseURL = "https://example.invalid";
            projectKey = "ENG";
          };
        };
      });
      # A Connector's tracker has no first-party row to name its scope knob.
      onConnector = configurationOf (
        mkDemoWith (
          with import ./fixtures/connectors.nix {
            inherit spindrift;
            inherit (pkgs) lib;
          }; [ tracker ]) { issues.tracker = "fixturetracker"; }
      );
    in
    pkgs.runCommand "issue-tracker-scope-and-route"
      {
        nativeBuildInputs = [ pkgs.jq ];
        inherit routed onJira onConnector;
      }
      ''
        check() { jq -e "$2" "$1/description.json" >/dev/null || { echo "description.json: expected $2" >&2; cat "$1/description.json" >&2; exit 1; }; }
        check $routed '.projects.demo.issueTracker == {name: "github", scope: "example/demo", route: "label=orders-api"}'
        check $onJira '.projects.demo.issueTracker == {name: "jira", scope: "ENG", route: "component=billing,label=orders-api"}'
        check $onConnector '.projects.demo.issueTracker == {name: "fixturetracker", scope: "example/demo", route: ""}'
        touch $out
      '';

  # Whether a Project's Code Forge has pull requests is spindrift's own fact
  # for the forge it runs: GitHub has them, a bare git remote does not.
  code-forge-pull-requests =
    let
      onGithub = configurationOf (mkDemo { });
      onGit = configurationOf (mkDemoWith [ ] { forge.backend = "git"; });
      onConnector = configurationOf (
        mkDemoWith (
          with import ./fixtures/connectors.nix {
            inherit spindrift;
            inherit (pkgs) lib;
          }; [ forge ]) { forge.backend = "fixtureforge"; }
      );
    in
    pkgs.runCommand "code-forge-pull-requests"
      {
        nativeBuildInputs = [ pkgs.jq ];
        inherit onGithub onGit onConnector;
      }
      ''
        check() { jq -e "$2" "$1/description.json" >/dev/null || { echo "description.json: expected $2" >&2; cat "$1/description.json" >&2; exit 1; }; }
        check $onGithub '.projects.demo.hasPullRequests == true'
        check $onGit '.projects.demo.hasPullRequests == false'
        check $onConnector '.projects.demo.hasPullRequests == true'
        touch $out
      '';

  # A bwrap Project needs cgroup v2 delegation only when it sets a limit other
  # than spindrift's default, which every Project carries in its settings.
  cgroup-delegation-requirement =
    let
      withLimits = limits: configurationOf (mkDemoWith [ ] { infra.limits = limits; });
      withMemory = withLimits { memory = "2g"; };
      withPids = withLimits { pids = "512"; };
      withNeither = configurationOf (mkDemo { });
      withBothDisabled = withLimits {
        memory = "";
        pids = "";
      };
      withDefaultsStated = withLimits {
        memory = "5g";
        pids = "2048";
      };
      onPodman =
        (configurationFlakeWith { demo.runtime = "podman"; } {
          demo = mkDemoWith [ ] { infra.limits.memory = "2g"; };
        }).packages.${system}.default;
    in
    pkgs.runCommand "cgroup-delegation-requirement"
      {
        nativeBuildInputs = [ pkgs.jq ];
        inherit
          withMemory
          withPids
          withNeither
          withBothDisabled
          withDefaultsStated
          onPodman
          ;
      }
      ''
        check() { jq -e "$2" "$1/description.json" >/dev/null || { echo "description.json: expected $2" >&2; cat "$1/description.json" >&2; exit 1; }; }
        check $withMemory '.projects.demo.requiresCgroupDelegation == true'
        check $withPids '.projects.demo.requiresCgroupDelegation == true'
        check $withNeither '.projects.demo.requiresCgroupDelegation == false'
        check $withBothDisabled '.projects.demo.requiresCgroupDelegation == false'
        check $withDefaultsStated '.projects.demo.requiresCgroupDelegation == false'
        check $onPodman '.projects.demo.runtime == "podman" and .projects.demo.requiresCgroupDelegation == false'
        touch $out
      '';

  # Host-wide timing and limit settings: an operator who sets none gets the
  # defaults, and each setting reaches the description under its own name.
  host-settings-default =
    pkgs.runCommand "host-settings-default"
      {
        nativeBuildInputs = [ pkgs.jq ];
        inherit configuration;
      }
      ''
        jq -e '.host | del(.pool, .runtime, .gitConfig, .nixProgram) == {
          probe: {baseInterval: 60, idleCeiling: 600, timeLimit: 120},
          backingOff: {threshold: 3, firstWait: 300, ceiling: 3600},
          lateMergeSweep: {interval: 600, timeLimit: 300},
          child: {abortWait: 120, leftoverCheckInterval: 5, turnBound: 120},
          boxBuild: {concurrency: 1, timeLimit: 7200},
          runtimeCheck: {timeLimit: 120},
          dashboard: {actions: {enable: false, behindAuthenticatingProxy: false}, listenAddress: "127.0.0.1:8098", look: "ledger"},
          checkInterval: 300,
          appliedBuild: {checkInterval: 2, applyWait: 300},
          requests: {maxAge: 30},
          pause: {longest: 86400},
          logRemoval: {enable: false, days: 60},
          eventsRemoval: {enable: false, days: 120},
          childrenRemoval: {enable: false, days: 120},
          extraVars: {},
          secretCommandPrograms: [],
          awakeWindow: [],
          timeZone: null,
          programLocations: {}
        }' $configuration/description.json >/dev/null || {
          echo "description.json: expected the default host settings" >&2
          jq .host $configuration/description.json >&2
          exit 1
        }
        touch $out
      '';

  # The fixture Consumer sets no identity, so the launcher's own git-user-name
  # and git-user-email rows can only pass from the Configuration's gitconfig,
  # reached through the base environment Katabatic gives a launcher. The HOME
  # holds no identity, only an address rewrite, which must not apply.
  launcher-git-identity-from-configuration =
    pkgs.runCommand "launcher-git-identity-from-configuration"
      {
        nativeBuildInputs = [ pkgs.jq ];
        inherit configuration;
      }
      ''
        mkdir home tmp
        printf '%s\n' '[url "ssh://git@github.com/"]' '	insteadOf = https://github.com/' > home/.gitconfig
        gitConfig=$(jq -r .host.gitConfig "$configuration/description.json")
        launcher="$configuration/projects/demo/launcher"
        # Offline, the credential and connectivity rows fail whatever the
        # identity; only the two git rows are asserted on.
        doctor() {
          log=$1
          home=$2
          shift 2
          env -i HOME=$PWD/$home PATH=/nonexistent USER=builder TMPDIR=$PWD/tmp LANG=C.UTF-8 \
            "$@" ${pkgs.coreutils}/bin/timeout 120 "$launcher" doctor > "$log" 2>&1 || true
          grep -qF 'GH_TOKEN' "$log" || {
            echo "doctor did not reach the credential rows" >&2
            cat "$log" >&2
            exit 1
          }
        }

        # Without the git variables, to show the rows can fail.
        doctor without.log home
        for k in name email; do
          grep -qF "configure git user.$k on the host" without.log || {
            echo "without the Configuration's gitconfig the git-user-$k row should fail; the check would prove nothing" >&2
            cat without.log >&2
            exit 1
          }
        done

        doctor with.log home GIT_CONFIG_GLOBAL="$gitConfig" GIT_CONFIG_NOSYSTEM=1
        # doctor prints failing rows in declaration order and nothing for a
        # passing one, so the gh-token row, declared after the two git rows,
        # coming first shows they passed.
        head -n1 with.log | grep -q '^set GH_TOKEN' || {
          echo "the git-user-name and git-user-email rows should pass, leaving the gh-token row as the first failure" >&2
          cat with.log >&2
          exit 1
        }
        for k in name email; do
          if grep -qF "configure git user.$k on the host" with.log; then
            echo "the launcher found no git user.$k from the Configuration's gitconfig" >&2
            cat with.log >&2
            exit 1
          fi
        done
        url=https://github.com/example/demo
        rewritten() {
          env -i HOME=$PWD/home PATH=/nonexistent "$@" ${pkgs.git}/bin/git ls-remote --get-url $url
        }
        [ "$(rewritten)" = ssh://git@github.com/example/demo ] || {
          echo "without the variables the home rewrite should apply; the check would prove nothing" >&2
          exit 1
        }
        got=$(rewritten GIT_CONFIG_GLOBAL="$gitConfig" GIT_CONFIG_NOSYSTEM=1)
        [ "$got" = "$url" ] || {
          echo "with the Configuration's variables the home rewrite applied: $got" >&2
          exit 1
        }
        touch $out
      '';

  # The operator's git identity is written into the result, holding exactly
  # the two values, however awkward they are to quote.
  git-config-in-result =
    let
      gitName = ''Ada "The \ Countess" Lovelace'';
      gitEmail = "ada+ops@example.invalid";
      awkward =
        (fixtures.mkConfigurationFlake {
          inherit system;
          katabatic = self;
          projects.demo = mkDemo { };
          pool.size = 2;
          runtime = "bwrap";
          git = {
            name = gitName;
            email = gitEmail;
          };
        }).packages.${system}.default;
    in
    pkgs.runCommand "git-config-in-result"
      {
        nativeBuildInputs = [
          pkgs.jq
          pkgs.git
        ];
        inherit
          awkward
          configuration
          gitName
          gitEmail
          ;
      }
      ''
        file=$(jq -r .host.gitConfig "$awkward/description.json")
        [ "$file" != null ] && [ -f "$file" ] || { echo "description.json: .host.gitConfig names no file: $file" >&2; exit 1; }
        [ "$(readlink -f "$awkward/gitconfig")" = "$(readlink -f "$file")" ] || {
          echo "the result's gitconfig is not the file the description names" >&2
          exit 1
        }
        # `--list` shows exactly the entries the file holds (sorted by key in the file).
        printf '%s\n' "user.email=$gitEmail" "user.name=$gitName" > expected
        git config --file "$file" --list > actual
        diff expected actual || { echo "the git configuration holds other than the two values" >&2; cat "$file" >&2; exit 1; }
        # The default Configuration names a store file of its own too, not one under the result.
        jq -e '.host.gitConfig | test("^/nix/store/[a-z0-9]{32}-katabatic-gitconfig$")' "$configuration/description.json" >/dev/null
        touch $out
      '';

  host-setting-changed =
    let
      tuned =
        (fixtures.mkConfigurationFlake {
          inherit system;
          katabatic = self;
          projects.demo = mkDemo { };
          pool.size = 2;
          runtime = "bwrap";
          hostSettings = {
            probe.timeLimit = 90;
            checkInterval = 450;
            boxBuild.concurrency = 3;
          };
        }).packages.${system}.default;
    in
    pkgs.runCommand "host-setting-changed"
      {
        nativeBuildInputs = [ pkgs.jq ];
        inherit tuned;
      }
      ''
        jq -e '.host | del(.pool, .runtime, .gitConfig, .nixProgram) == {
          probe: {baseInterval: 60, idleCeiling: 600, timeLimit: 90},
          backingOff: {threshold: 3, firstWait: 300, ceiling: 3600},
          lateMergeSweep: {interval: 600, timeLimit: 300},
          child: {abortWait: 120, leftoverCheckInterval: 5, turnBound: 120},
          boxBuild: {concurrency: 3, timeLimit: 7200},
          runtimeCheck: {timeLimit: 120},
          dashboard: {actions: {enable: false, behindAuthenticatingProxy: false}, listenAddress: "127.0.0.1:8098", look: "ledger"},
          checkInterval: 450,
          appliedBuild: {checkInterval: 2, applyWait: 300},
          requests: {maxAge: 30},
          pause: {longest: 86400},
          logRemoval: {enable: false, days: 60},
          eventsRemoval: {enable: false, days: 120},
          childrenRemoval: {enable: false, days: 120},
          extraVars: {},
          secretCommandPrograms: [],
          awakeWindow: [],
          timeZone: null,
          programLocations: {}
        }' $tuned/description.json >/dev/null || {
          echo "description.json: expected only probe.timeLimit (90), checkInterval (450) and boxBuild.concurrency (3) changed" >&2
          jq .host $tuned/description.json >&2
          exit 1
        }
        touch $out
      '';

  removal-enabled-without-days =
    let
      enabled =
        (fixtures.mkConfigurationFlake {
          inherit system;
          katabatic = self;
          projects.demo = mkDemo { };
          pool.size = 2;
          runtime = "bwrap";
          hostSettings = {
            logRemoval.enable = true;
            eventsRemoval.enable = true;
            childrenRemoval.enable = true;
          };
        }).packages.${system}.default;
    in
    pkgs.runCommand "removal-enabled-without-days"
      {
        nativeBuildInputs = [ pkgs.jq ];
        inherit enabled;
      }
      ''
        jq -e '.host | .logRemoval == {enable: true, days: 60} and .eventsRemoval == {enable: true, days: 120} and .childrenRemoval == {enable: true, days: 120}' $enabled/description.json >/dev/null || {
          echo "description.json: expected logRemoval, eventsRemoval and childrenRemoval enabled at their default ages (60, 120 and 120 days)" >&2
          jq .host $enabled/description.json >&2
          exit 1
        }
        touch $out
      '';

  launcher-base-vars-in-step =
    let
      nixNames = pkgs.lib.concatStringsSep "\n" (
        pkgs.lib.sort (a: b: a < b) (import ../configuration/launcher-base-vars.nix)
      );
    in
    pkgs.runCommand "launcher-base-vars-in-step" { inherit nixNames; } ''
      rustNames=$(sed -n '/^const BASE_VARS/,/^];/p' ${crate}/src/launch.rs | grep -o '"[^"]*"' | tr -d '"' | sort)
      if [ "$rustNames" != "$nixNames" ]; then
        echo "BASE_VARS in src/launch.rs and nix/configuration/launcher-base-vars.nix differ" >&2
        echo "src/launch.rs:" >&2
        echo "$rustNames" >&2
        echo "launcher-base-vars.nix:" >&2
        echo "$nixNames" >&2
        exit 1
      fi
      touch $out
    '';

  check-interval-equals-base-interval =
    let
      equal =
        (fixtures.mkConfigurationFlake {
          inherit system;
          katabatic = self;
          projects.demo = mkDemo { };
          pool.size = 2;
          runtime = "bwrap";
          hostSettings.checkInterval = 60;
        }).packages.${system}.default;
    in
    pkgs.runCommand "check-interval-equals-base-interval"
      {
        nativeBuildInputs = [ pkgs.jq ];
        inherit equal;
      }
      ''
        jq -e '.host | .checkInterval == 60 and .probe.baseInterval == 60' $equal/description.json >/dev/null
        touch $out
      '';

  configuration-revision =
    let
      withRevision = revisioned;
    in
    pkgs.runCommand "configuration-revision"
      {
        nativeBuildInputs = [ pkgs.jq ];
        inherit withRevision revision;
      }
      ''
        jq -e --arg r "$revision" '.revision == $r' $withRevision/description.json >/dev/null || {
          echo "description.json: expected .revision == $revision" >&2
          cat $withRevision/description.json >&2
          exit 1
        }
        touch $out
      '';

  configuration-secrets-file =
    pkgs.runCommand "configuration-secrets-file"
      {
        nativeBuildInputs = [ pkgs.jq ];
        inherit revisioned;
      }
      ''
        jq -e '.host.secretsFile == "/run/secrets/katabatic.env"' $revisioned/description.json >/dev/null || {
          echo "description.json: expected .host.secretsFile == /run/secrets/katabatic.env" >&2
          jq .host $revisioned/description.json >&2
          exit 1
        }
        touch $out
      '';

  configuration-project-secrets-file =
    pkgs.runCommand "configuration-project-secrets-file"
      {
        nativeBuildInputs = [ pkgs.jq ];
        inherit revisioned configuration;
      }
      ''
        d=$revisioned/description.json
        jq -e '.host.secretsFile == "/run/secrets/katabatic.env"
          and .host.extraVars.TZ == "UTC"
          and .projects.demo.secretsFile == "/srv/secrets/demo.env"' $d >/dev/null || {
          echo "description.json: expected the host and the Project's Secrets files and the extra variables" >&2
          jq . $d >&2
          exit 1
        }
        # Only the location is carried, never a copy or the contents.
        jq -e '[.. | strings | select(test("demo[.]env"))] == ["/srv/secrets/demo.env"]' $d >/dev/null || {
          echo "description.json: expected the Project's Secrets file only as its location" >&2
          exit 1
        }
        [ -z "$(find $revisioned -name '*.env')" ] || {
          echo "the result holds a Secrets file" >&2
          exit 1
        }
        jq -e '.projects.demo | has("secretsFile") | not' $configuration/description.json >/dev/null || {
          echo "description.json: expected no .projects.demo.secretsFile when none is set" >&2
          exit 1
        }
        touch $out
      '';

  configuration-extra-vars =
    pkgs.runCommand "configuration-extra-vars"
      {
        nativeBuildInputs = [ pkgs.jq ];
        inherit revisioned configuration;
      }
      ''
        jq -e '.host.extraVars == { HTTPS_PROXY: "http://proxy.internal:3128", TZ: "UTC" }' $revisioned/description.json >/dev/null || {
          echo "description.json: expected .host.extraVars to carry the two extra variables" >&2
          jq .host $revisioned/description.json >&2
          exit 1
        }
        jq -e '.host.extraVars == {}' $configuration/description.json >/dev/null || {
          echo "description.json: expected .host.extraVars == {} when none are set" >&2
          jq .host $configuration/description.json >&2
          exit 1
        }
        touch $out
      '';

  configuration-secret-command-programs =
    pkgs.runCommand "configuration-secret-command-programs"
      {
        nativeBuildInputs = [ pkgs.jq ];
        inherit revisioned configuration;
        vaultBin = "${revisionedVault}/bin";
      }
      ''
        jq -e --arg vault "$vaultBin" '.host.secretCommandPrograms | length == 2 and .[0] == $vault' $revisioned/description.json >/dev/null || {
          echo "description.json: expected .host.secretCommandPrograms to open with the declared package's bin directory" >&2
          jq .host.secretCommandPrograms $revisioned/description.json >&2
          exit 1
        }
        # A location puts one program on the path, not its directory.
        location=$(jq -r '.host.secretCommandPrograms[1]' $revisioned/description.json)
        [ "$(readlink "$location/bw")" = /opt/vault/bin/bw ] && [ "$(ls "$location")" = bw ] || {
          echo "description.json: expected the location entry to be a directory holding only bw -> /opt/vault/bin/bw" >&2
          ls -l "$location" >&2
          exit 1
        }
        jq -e '.host.secretCommandPrograms == []' $configuration/description.json >/dev/null || {
          echo "description.json: expected .host.secretCommandPrograms == [] when none are set" >&2
          jq .host $configuration/description.json >&2
          exit 1
        }
        touch $out
      '';

  configuration-project-claims-default =
    descriptionHolds "configuration-project-claims-default" configuration
      [
        ''.projects.demo | .weight == 1 and has("cap") and .cap == null and has("modelAccount") and .modelAccount == null''
      ];

  configuration-project-claims-set =
    descriptionHolds "configuration-project-claims-set"
      (configurationFlakeWith {
        demo = {
          weight = 3;
          cap = 2;
          modelAccount = "team-b";
        };
      } { demo = mkDemo { }; }).packages.${system}.default
      [
        ''.projects.demo | .weight == 3 and .cap == 2 and .modelAccount == "team-b"''
      ];

  configuration-project-idle-ceiling-default =
    descriptionHolds "configuration-project-idle-ceiling-default" configuration
      [
        ''.projects.demo | has("probeIdleCeiling") and .probeIdleCeiling == null''
      ];

  # The host's is 600 by default, so both a longer and an equal one are accepted.
  configuration-project-idle-ceiling-set =
    let
      builds =
        name: ceiling:
        descriptionHolds name
          (configurationFlakeWith { demo.probe.idleCeiling = ceiling; } {
            demo = mkDemo { };
          }).packages.${system}.default
          [ ".projects.demo.probeIdleCeiling == ${toString ceiling}" ];
    in
    pkgs.linkFarm "configuration-project-idle-ceiling-set" {
      longer = builds "configuration-project-idle-ceiling-longer" 1200;
      equal = builds "configuration-project-idle-ceiling-equal" 600;
    };

  # A disabled Project is never built, so its too-short ceiling fails nothing.
  configuration-disabled-project-idle-ceiling-not-checked =
    descriptionHolds "configuration-disabled-project-idle-ceiling-not-checked"
      (fixtures.mkConfigurationFlake {
        inherit system;
        katabatic = self;
        projects.demo = mkDemo { };
        disabledProjects.other = brokenConsumer;
        projectEntries.other.probe.idleCeiling = 30;
        pool.size = 2;
        runtime = "bwrap";
      }).packages.${system}.default
      [ ".projects.demo.probeIdleCeiling == null" ];

  configuration-awake-window-default =
    descriptionHolds "configuration-awake-window-default" configuration
      [
        ''.host | has("awakeWindow") and .awakeWindow == [] and has("timeZone") and .timeZone == null''
        ''.projects.demo | has("awakeWindow") and .awakeWindow == []''
      ];

  # An `end` earlier than `start` crosses midnight and is accepted as written;
  # a span without `days` starts on every day.
  configuration-awake-window-set =
    descriptionHolds "configuration-awake-window-set"
      (fixtures.mkConfigurationFlake {
        inherit system;
        katabatic = self;
        projects.demo = mkDemo { };
        projectEntries.demo.awakeWindow = [
          {
            start = "09:00";
            end = "17:30";
            days = [
              "mon"
              "fri"
            ];
          }
          {
            start = "23:00";
            end = "02:00";
          }
        ];
        pool.size = 2;
        runtime = "bwrap";
        hostSettings = {
          timeZone = "Europe/London";
          awakeWindow = [
            {
              start = "22:00";
              end = "06:00";
              days = [ "sat" ];
            }
          ];
        };
      }).packages.${system}.default
      [
        ''.host.timeZone == "Europe/London"''
        ''.host.awakeWindow == [{ start: "22:00", end: "06:00", days: ["sat"] }]''
        ''.projects.demo.awakeWindow == [{ start: "09:00", end: "17:30", days: ["mon", "fri"] }, { start: "23:00", end: "02:00", days: null }]''
      ];

  # The program reads no zone data from the host, so the description names the
  # zone's TZif file in the build's closure, and names none without a timeZone.
  configuration-time-zone-file =
    let
      zoned =
        (fixtures.mkConfigurationFlake {
          inherit system;
          katabatic = self;
          projects.demo = mkDemo { };
          pool.size = 2;
          runtime = "bwrap";
          hostSettings.timeZone = "Europe/London";
        }).packages.${system}.default;
    in
    pkgs.runCommand "configuration-time-zone-file"
      {
        nativeBuildInputs = [ pkgs.jq ];
        inherit zoned configuration;
      }
      ''
        file=$(jq -r .host.timeZoneFile "$zoned/description.json")
        [ -f "$file" ] || { echo "description.json: .host.timeZoneFile names no file: $file" >&2; exit 1; }
        [ "$(head -c 4 "$file")" = TZif ] || { echo "$file is not a TZif file" >&2; exit 1; }
        case $file in
          */share/zoneinfo/Europe/London) ;;
          *) echo "$file is not the Europe/London zone" >&2; exit 1 ;;
        esac
        jq -e '.host | has("timeZoneFile") | not' "$configuration/description.json" >/dev/null || {
          echo "description.json: a host without timeZone must name no timeZoneFile" >&2
          exit 1
        }
        touch $out
      '';

  # A disabled Project's window is never read, so it needs no time zone.
  configuration-disabled-project-awake-window-needs-no-time-zone =
    descriptionHolds "configuration-disabled-project-awake-window-needs-no-time-zone"
      (fixtures.mkConfigurationFlake {
        inherit system;
        katabatic = self;
        projects.demo = mkDemo { };
        disabledProjects.other = brokenConsumer;
        projectEntries.other.awakeWindow = [
          {
            start = "09:00";
            end = "17:00";
          }
        ];
        pool.size = 2;
        runtime = "bwrap";
      }).packages.${system}.default
      [ ".host.timeZone == null" ];

  # The Rust reader's tests read tests/fixtures/description.json and
  # description-locations.json; this keeps them what the builder writes, after
  # `normaliseDescription`.
  description-fixture-in-step =
    pkgs.runCommand "description-fixture-in-step"
      {
        nativeBuildInputs = [ pkgs.jq ];
        inherit revisioned located;
        committedDir = "${self}/tests/fixtures";
        katabaticVersion = pkgs.lib.escapeRegex (pkgs.lib.importTOML "${crate}/Cargo.toml").package.version;
      }
      ''
        inStep() {
          ${normaliseDescription} "$1/description.json" > built.json
          jq -S . "$committedDir/$2" > committed.json
          cmp -s built.json committed.json || {
            echo "tests/fixtures/$2 is out of step with the builder's description." >&2
            echo "Replace it with the following:" >&2
            cat built.json >&2
            exit 1
          }
        }
        inStep "$revisioned" description.json
        inStep "$located" description-locations.json
        touch $out
      '';

  # `katabatic compare`'s tests read tests/fixtures/comparison-builds/; this
  # keeps each file what the builder writes for its case, and the directory
  # to the files this check produces. A store hash is zeroed, but a path name
  # seen with several hashes gets a placeholder for each, numbered in order of
  # first appearance (base.json first, then by file name).
  comparison-builds-in-step =
    let
      names = [ "base.json" ] ++ pkgs.lib.remove "base.json" (builtins.attrNames comparisonBuilds);
    in
    pkgs.runCommand "comparison-builds-in-step"
      {
        nativeBuildInputs = [ pkgs.jq ];
        committed = "${self}/tests/fixtures/comparison-builds";
        katabaticVersion = pkgs.lib.escapeRegex (pkgs.lib.importTOML "${crate}/Cargo.toml").package.version;
      }
      ''
        status=0
        mkdir raw built
        ${builtins.concatStringsSep "\n" (
          map (
            name:
            ''sed -E -e "s|/nix/store/[a-z0-9]{32}-katabatic-$katabaticVersion/|/nix/store/00000000000000000000000000000000-katabatic-VERSION/|g" -e "s|-tzdata-[^/]+/|-tzdata-VERSION/|g" ${
              comparisonBuild comparisonBuilds.${name}
            }/description.json | jq -S . > raw/${name}''
          ) names
        )}
        cd raw
        grep -hoE '/nix/store/[a-z0-9]{32}-[^/"]+' ${builtins.concatStringsSep " " names} \
          | awk '
              { hash = substr($0, 12, 32); name = substr($0, 45) }
              !(hash in seen) {
                seen[hash] = 1
                printf "s|/nix/store/%s-|/nix/store/%032d-|g\n", hash, count[name]++
              }' > ../placeholders.sed
        cd ..
        for f in raw/*; do
          sed -f placeholders.sed "$f" > built/$(basename "$f")
        done
        ${builtins.concatStringsSep "\n" (
          map (name: ''
            cmp -s built/${name} "$committed/${name}" || {
              echo "tests/fixtures/comparison-builds/${name} is out of step with the builder's description." >&2
              echo "Replace it with the following:" >&2
              cat built/${name} >&2
              status=1
            }
          '') names
        )}
        for f in "$committed"/*; do
          [ -e "built/$(basename "$f")" ] || {
            echo "tests/fixtures/comparison-builds/$(basename "$f") is not produced by comparison-builds-in-step; remove it." >&2
            status=1
          }
        done
        [ "$status" = 0 ] || exit 1
        touch $out
      '';

  # The Project's name is its identity, so it must come through verbatim.
  project-name-is-quoted =
    pkgs.runCommand "project-name-is-quoted"
      {
        nativeBuildInputs = [ pkgs.jq ];
        inherit awkwardlyNamed awkwardName;
      }
      ''
        d=$awkwardlyNamed/description.json
        jq -e --arg n "$awkwardName" '.projects | keys == [$n]' "$d" >/dev/null || {
          echo "description.json: expected the one Project named '$awkwardName'" >&2
          cat "$d" >&2
          exit 1
        }
        p="$awkwardlyNamed/projects/$awkwardName"
        [ -x "$p/launcher" ] || { echo "no executable launcher at '$p/launcher'" >&2; exit 1; }
        [ -n "$(ls "$p/box-recipes")" ] || { echo "no box recipes linked under '$p'" >&2; exit 1; }
        [ "$(ls "$awkwardlyNamed/projects" | wc -l)" = 1 ] || {
          echo "the Project's name was split into several entries" >&2
          ls "$awkwardlyNamed/projects" >&2
          exit 1
        }
        touch $out
      '';

  host-programs-ignore-consumer-overlay =
    pkgs.runCommand "host-programs-ignore-consumer-overlay" { inherit configuration overlaid; }
      ''
        # The result's launcher is spindrift's, which wraps the binary.
        binary() { grep -o '/nix/store/[^ ]*/bin/launcher' "$1/projects/demo/launcher"; }
        recipe() { readlink "$1/projects/demo/box-recipes/$2"; }

        # The overlay must reach the Box, or the comparisons below prove nothing.
        [ "$(recipe $configuration AGENT_ENV_DRV)" != "$(recipe $overlaid AGENT_ENV_DRV)" ] || {
          echo "the overlay did not change the Box: this check is vacuous" >&2
          exit 1
        }
        [ "$(binary $configuration)" = "$(binary $overlaid)" ] || {
          echo "the launcher changed with the Consumer's overlay" >&2
          exit 1
        }
        [ "$(recipe $configuration CONNECTOR_HOST_DRV)" = "$(recipe $overlaid CONNECTOR_HOST_DRV)" ] || {
          echo "the Connector host changed with the Consumer's overlay" >&2
          exit 1
        }
        touch $out
      '';

  # What the operator sees of a Configuration built from a Consumer that asks
  # for another runtime, or names none: the Runtime the Configuration declares.
  runtime-comes-from-the-configuration =
    pkgs.runCommand "runtime-comes-from-the-configuration"
      {
        nativeBuildInputs = [ pkgs.jq ];
        inherit configuration;
        consumers = [
          (configurationOf (mkDemo {
            infra.runtime = "podman";
          }))
          (configurationOf (mkDemo {
            infra.runtime = "docker";
          }))
          (configurationOf (mkDemo {
            infra.runtime = null;
          }))
        ];
      }
      ''
        recipes() { ls "$1/projects/demo/box-recipes"; }
        ${runInputFn}

        for c in $consumers; do
          [ "$(jq -r .projects.demo.runtime $c/description.json)" = bwrap ] || {
            echo "$c: description does not say bwrap" >&2
            exit 1
          }
          [ "$(recipes $c)" = "$(recipes $configuration)" ] || {
            echo "$c: the Box recipes are not the bwrap harness's" >&2
            exit 1
          }
          [ "$(jq -r .artifacts.RUNTIME "$(input $c)")" = bwrap ] || {
            echo "$c: the launcher does not run bwrap" >&2
            exit 1
          }
        done
        touch $out
      '';

  # Projects need not move in lockstep: a Consumer newer than Katabatic within
  # the series builds, and the description shows both versions.
  newer-spindrift-in-series-builds =
    pkgs.runCommand "newer-spindrift-in-series-builds"
      {
        nativeBuildInputs = [ pkgs.jq ];
        newer = configurationOf newerInSeriesConsumer;
      }
      ''
        d=$newer/description.json
        jq -e '.projects.demo.consumerSpindriftVersion == "${inSeriesNewerVersion}"' "$d" >/dev/null || {
          echo "description.json: the Project does not show its own spindrift version" >&2
          jq .projects.demo "$d" >&2
          exit 1
        }
        jq -e '.projects.demo.spindriftVersion == "${pinnedVersion}" and .spindriftVersion == "${pinnedVersion}"' "$d" >/dev/null || {
          echo "description.json: Katabatic's spindrift version is missing or changed" >&2
          jq '{spindriftVersion, project: .projects.demo.spindriftVersion}' "$d" >&2
          exit 1
        }
        touch $out
      '';

  # A Consumer's image settings are the Consumer's: the Configuration builds
  # with none of them in what the launcher runs.
  consumer-image-settings-are-not-passed =
    pkgs.runCommand "consumer-image-settings-are-not-passed"
      {
        nativeBuildInputs = [ pkgs.jq ];
        inherit configuration;
        withImageSettings = configurationOf imageSettingsConsumer;
      }
      ''
        ${runInputFn}

        [ "$(jq -r .artifacts.FLAKE_IMAGE_ATTR "$(input $withImageSettings)")" \
          = "$(jq -r .artifacts.FLAKE_IMAGE_ATTR "$(input $configuration)")" ] || {
          echo "the launcher runs the Consumer's image attribute" >&2
          exit 1
        }
        for leaked in consumer-closure; do
          if grep -F "$leaked" "$(input $withImageSettings)"; then
            echo "the Consumer's '$leaked' reached the launcher's run input" >&2
            exit 1
          fi
        done
        touch $out
      '';

  # The launcher must run bwrap, pasta and pasta's shell from Katabatic's
  # nixpkgs. The program builds the launcher's whole search path from the
  # description and never passes the host's, so that path is what is read.
  runner-programs-come-from-katabatic =
    let
      declaredPasta = pkgs.writeShellScriptBin "pasta" "exit 0";
      declared =
        (fixtures.mkConfigurationFlake {
          inherit system;
          katabatic = self;
          projects.demo = mkDemo { };
          pool.size = 2;
          runtime = "bwrap";
          hostSettings.runtimes.bwrap = {
            program = customBwrap;
            helperPrograms = [
              declaredPasta
              customHelperA
            ];
          };
        }).packages.${system}.default;
      # /bin/sh is the one host file the build sandbox provides, so these
      # programs exist for `command -v` to accept.
      atLocations =
        (fixtures.mkConfigurationFlake {
          inherit system;
          katabatic = self;
          projects.demo = mkDemo { };
          pool.size = 2;
          runtime = "bwrap";
          hostSettings.runtimes.bwrap = {
            program = "/bin/sh";
            helperPrograms = [ "/bin/sh" ];
          };
        }).packages.${system}.default;
    in
    pkgs.runCommand "runner-programs-come-from-katabatic"
      {
        nativeBuildInputs = [ pkgs.jq ];
        inherit configuration atLocations;
        inherit (pkgs) bubblewrap passt;
        inherit
          declared
          customBwrap
          customHelperA
          declaredPasta
          ;
      }
      ''
        ${launcherPathFn}
        sh=$(jq -r '.projects.demo.helperPrograms[] | select(endswith("/bin/sh"))' "$configuration/description.json")
        path=$(launcherPath "$configuration")
        echo "$path"
        [ "$(readlink -f "$(findOn "$path" bwrap)")" = "$(readlink -f "$bubblewrap/bin/bwrap")" ] || {
          echo "the launcher would run a bwrap that is not Katabatic's" >&2
          exit 1
        }
        [ "$(readlink -f "$(findOn "$path" pasta)")" = "$(readlink -f "$passt/bin/pasta")" ] || {
          echo "the launcher would run a pasta that is not Katabatic's" >&2
          exit 1
        }
        [ "$(findOn "$path" sh)" = "$sh" ] || {
          echo "the launcher's pasta would run a sh that is not Katabatic's" >&2
          exit 1
        }
        # launcherPath leaves out the Nix program's directory, so this proves
        # only that no runtime, helper or Katabatic directory holds a nix.
        [ -z "$(findOn "$path" nix)" ] || {
          echo "the launcher's own search path holds a nix" >&2
          exit 1
        }
        # A declared bwrap program and helper list are what the launcher finds
        # in place of the defaults, whatever the declared packages are called.
        path=$(launcherPath "$declared")
        echo "$path"
        for want in bwrap=$customBwrap/bin/custom-bwrap pasta=$declaredPasta/bin/pasta custom-helper-a=$customHelperA/bin/custom-helper-a; do
          [ "$(readlink -f "$(findOn "$path" "''${want%%=*}")")" = "$(readlink -f "''${want#*=}")" ] || {
            echo "the launcher would not run the declared ''${want%%=*}" >&2
            exit 1
          }
        done
        # The declared list omits the default shell, so none is added.
        [ -z "$(findOn "$path" sh)" ] || {
          echo "the launcher's own search path holds a sh the declared list omits" >&2
          exit 1
        }
        # A program given as a location is the one found on the launcher's
        # search path.
        path=$(launcherPath "$atLocations")
        echo "$path"
        for name in bwrap sh; do
          found=$(findOn "$path" "$name")
          [ "$(readlink "$found")" = /bin/sh ] || {
            echo "the launcher would not run the $name at its location" >&2
            exit 1
          }
        done
        touch $out
      '';

  # A location is not checked when the Configuration is built, and what the
  # search path reaches through it is only the one program, though its own
  # directory holds others.
  programs-given-as-host-locations-link-only-themselves =
    pkgs.runCommand "programs-given-as-host-locations-link-only-themselves"
      {
        nativeBuildInputs = [ pkgs.jq ];
        inherit located;
        packaged = configuration;
      }
      ''
        d=$located/description.json
        linksOnly() {
          [ "$(ls "$(dirname "$1")")" = "$(basename "$1")" ] && [ "$(readlink "$1")" = "$2" ] || {
            echo "'$1' is not the only entry in its directory, a link to '$2'" >&2
            exit 1
          }
        }
        linksOnly "$(jq -r .projects.demo.runtimeProgram "$d")" /nonexistent-host/bwrap-bin/bwrap
        linksOnly "$(jq -r '.projects.demo.helperPrograms[] | select(endswith("/newuidmap"))' "$d")" /nonexistent-host/usr/bin/newuidmap
        linksOnly "$(jq -r .host.nixProgram "$d")" /nonexistent-host/nix-bin/nix
        [ "$(jq '.projects.demo.helperPrograms | length' "$d")" = 2 ] || {
          echo "the helper list is not the two declared" >&2
          exit 1
        }
        # Each location as given, keyed by the search-path entry it reaches;
        # the package helper is not in it.
        jq -e '
          .projects.demo as $p
          | .host as $h
          | $p.programLocations == {
              ($p.runtimeProgram): "/nonexistent-host/bwrap-bin/bwrap",
              ($p.helperPrograms | map(select(endswith("/newuidmap"))) | .[0]): "/nonexistent-host/usr/bin/newuidmap"
            }
            and $h.programLocations == { ($h.nixProgram): "/nonexistent-host/nix-bin/nix" }
        ' "$d" >/dev/null || {
          echo "the description does not record each location as given:" >&2
          jq '{host: .host.programLocations, project: .projects.demo.programLocations}' "$d" >&2
          exit 1
        }
        jq -e '.host.programLocations == {} and .projects.demo.programLocations == {}' "$packaged/description.json" >/dev/null || {
          echo "a Configuration of packages records locations" >&2
          exit 1
        }
        touch $out
      '';

  # A Project's Runtime program is the one its own Runtime declares, linked
  # under the bare name spindrift runs, alone in its directory.
  runtime-programs-default-to-katabatics =
    let
      onRuntime =
        runtime:
        (fixtures.mkConfigurationFlake {
          inherit system runtime;
          katabatic = self;
          projects.demo = mkDemo { };
          pool.size = 2;
        }).packages.${system}.default;
    in
    pkgs.runCommand "runtime-programs-default-to-katabatics"
      {
        nativeBuildInputs = [ pkgs.jq ];
        podman = onRuntime "podman";
        docker = onRuntime "docker";
        podmanProgram = pkgs.lib.getExe pkgs.podman;
        dockerProgram = pkgs.lib.getExe pkgs.docker-client;
      }
      ''
        runsOnly() {
          program=$(jq -r .projects.demo.runtimeProgram "$2/description.json")
          [ "$(ls "$(dirname "$program")")" = "$1" ] || {
            echo "the $1 Project's program directory holds more than '$1'" >&2
            exit 1
          }
          [ "$(readlink -f "$program")" = "$(readlink -f "$3")" ] || {
            echo "the $1 Project would not run Katabatic's $1" >&2
            exit 1
          }
          jq -e '.projects.demo.helperPrograms == []' "$2/description.json" >/dev/null || {
            echo "the $1 Project has helper programs by default:" >&2
            jq .projects.demo.helperPrograms "$2/description.json" >&2
            exit 1
          }
        }
        runsOnly podman "$podman" "$podmanProgram"
        runsOnly docker "$docker" "$dockerProgram"
        touch $out
      '';

  # A Runtime no enabled Project uses is not read, so what is declared for it
  # (here a value that throws when read) changes nothing the operator sees.
  unused-runtime-programs-change-nothing =
    let
      withHost =
        hostSettings:
        (fixtures.mkConfigurationFlake {
          inherit system hostSettings;
          katabatic = self;
          projects.demo = mkDemo { };
          pool.size = 2;
          runtime = "bwrap";
        }).packages.${system}.default;
    in
    pkgs.runCommand "unused-runtime-programs-change-nothing"
      {
        plain = withHost { };
        declared = withHost {
          runtimes = {
            podman.program = "/opt/x/podman";
            podman.helperPrograms = [ "/opt/x/helper" ];
            docker.program = throw "the unused docker program was read";
            docker.helperPrograms = throw "the unused docker helpers were read";
            rancher.program = throw "the unused rancher program was read";
          };
        };
      }
      ''
        cmp "$plain/description.json" "$declared/description.json" || {
          echo "programs declared for a Runtime no Project uses changed the description" >&2
          exit 1
        }
        touch $out
      '';

  # `rancher` has no package default: given the location of Rancher Desktop's
  # nerdctl, the Project's program directory holds only `nerdctl`, linking to
  # it, and the description records it. The location is not checked.
  rancher-program-given-as-host-location-links-only-it =
    let
      location = "/nonexistent-host/rd/bin/nerdctl";
    in
    pkgs.runCommand "rancher-program-given-as-host-location-links-only-it"
      {
        nativeBuildInputs = [ pkgs.jq ];
        built =
          (fixtures.mkConfigurationFlake {
            inherit system;
            katabatic = self;
            projects.demo = mkDemo { };
            projectEntries.demo.runtime = "rancher";
            pool.size = 2;
            runtime = "bwrap";
            hostSettings.runtimes.rancher.program = location;
          }).packages.${system}.default;
        inherit location;
      }
      ''
        d=$built/description.json
        program=$(jq -r .projects.demo.runtimeProgram "$d")
        [ "$(ls "$(dirname "$program")")" = nerdctl ] || {
          echo "the Project's program directory holds more than 'nerdctl'" >&2
          exit 1
        }
        [ "$(readlink "$program")" = "$location" ] || {
          echo "the Project's nerdctl does not link to the given location" >&2
          exit 1
        }
        jq -e --arg l "$location" '.projects.demo.programLocations == { (.projects.demo.runtimeProgram): $l }' "$d" >/dev/null || {
          echo "the description does not record the location as given:" >&2
          jq .projects.demo.programLocations "$d" >&2
          exit 1
        }
        touch $out
      '';

  # No enabled Project runs on rancher, so its unset location is not read,
  # whether the Project is disabled, another Runtime's, or there is none.
  unused-rancher-without-location-builds =
    let
      build =
        args:
        (fixtures.mkConfigurationFlake (
          {
            inherit system;
            katabatic = self;
            projects.demo = mkDemo { };
            pool.size = 2;
            runtime = "bwrap";
          }
          // args
        )).packages.${system}.default;
    in
    pkgs.runCommand "unused-rancher-without-location-builds"
      {
        disabledOnRancher = build {
          projects = { };
          disabledProjects.off = mkDemo { };
          projectEntries.off.runtime = "rancher";
        };
        elsewhere = build {
          runtime = "rancher";
          projectEntries.demo.runtime = "bwrap";
        };
        plain = build { };
      }
      ''
        touch $out
      '';

  # The pinned launcher starts pasta as `pasta <flags> -- sh -c <trampoline> _
  # <filter> bwrap <args>`, and pasta execvp's that command with the
  # launcher's own PATH. pasta cannot run in the Nix sandbox (no /dev/net/tun,
  # no /proc mount), so `env` makes the same execvp with only the PATH the
  # program builds, where no host `sh` can stand in.
  pasta-chain-reaches-bwrap =
    pkgs.runCommand "pasta-chain-reaches-bwrap"
      {
        nativeBuildInputs = [ pkgs.jq ];
        inherit configuration;
      }
      ''
        ${launcherPathFn}
        path=$(launcherPath "$configuration")
        : > filter
        # bwrap.go: pastaFilterTrampoline, with seccompFilterFD 3.
        trampoline='f=$1; shift; exec "$@" 3<"$f"'
        seen=$(env -i PATH="$path" \
          sh -c "$trampoline" _ filter bwrap --version 2>&1) || {
          echo "$seen" >&2
          echo "the shell step pasta runs did not reach bwrap" >&2
          exit 1
        }
        echo "$seen"
        echo "$seen" | grep -q '^bubblewrap ' || {
          echo "the shell step did not run bwrap" >&2
          exit 1
        }
        touch $out
      '';

  revision-is-the-consumer-commit =
    pkgs.runCommand "revision-is-the-consumer-commit" { inherit configuration; }
      ''
        "$configuration/projects/demo/launcher" --version | tee version
        grep -qF "0123456789abcdef0123456789abcdef01234567" version || {
          echo "the launcher does not report the Consumer commit" >&2
          exit 1
        }
        touch $out
      '';

  # A Consumer whose Box cannot be built: a Configuration that built any Box
  # would fail here.
  building-builds-no-box =
    let
      poisoned = configurationOf (mkDemo {
        infra.image.packages = p: [ (p.runCommand "box-poison" { } "exit 1") ];
      });
    in
    pkgs.runCommand "building-builds-no-box" { inherit poisoned; } ''
      recipes=$(ls "$poisoned/projects/demo/box-recipes")
      [ -n "$recipes" ] || { echo "the result keeps no Box recipes" >&2; exit 1; }
      for r in $recipes; do
        drv=$(readlink "$poisoned/projects/demo/box-recipes/$r")
        [ -f "$drv" ] || { echo "$r: $drv is not in the result's closure" >&2; exit 1; }
      done
      touch $out
    '';

  # Names the Consumer's own Driver row and Connector row declare reach the
  # description, as spindrift's helper reports them.
  credential-names-from-consumer =
    let
      connectors =
        with import ./fixtures/connectors.nix {
          inherit spindrift;
          inherit (pkgs) lib;
        }; [
          driver
          tracker
        ];
      declared = configurationOf (
        mkDemoWith connectors {
          agents = {
            drivers.fixturedriver = { };
            defaultDriver = "fixturedriver";
          };
          # A backend's credential is needed only when the harness uses it.
          issues.tracker = "fixturetracker";
        }
      );
    in
    pkgs.runCommand "credential-names-from-consumer"
      {
        nativeBuildInputs = [ pkgs.jq ];
        inherit declared;
      }
      ''
        d=$declared/description.json
        check() { jq -e "$1" "$d" >/dev/null || { echo "description.json: expected $1" >&2; cat "$d" >&2; exit 1; }; }
        check '.projects.demo.driver == "fixturedriver"'
        # The Driver credential the Consumer's own Driver row declares.
        check '.projects.demo.credentials | any(. == {anyOf: ["OPENCODE_AUTH_CONTENT"]})'
        # The Connector row credential the Consumer's own Connector declares,
        # needed because the Project uses it as its Issue Tracker.
        check '.projects.demo.credentials | any(. == {anyOf: ["FIXTURETRACKER_TOKEN"]})'
        check '.projects.demo.credentials | any(. == {anyOf: ["GH_TOKEN"]})'
        check '[.projects.demo.credentials[].anyOf[]] | index("FORGEJO_TOKEN") == null'
        check '.projects.demo.credentials | length == (unique | length)'
        touch $out
      '';

  # An entry naming no Driver runs the Consumer flake's default Driver.
  driver-default-of-several =
    descriptionHolds "driver-default-of-several" (configurationOf twoDriverConsumer)
      [
        ''.projects.demo.driver == "fixturedriver"''
        ''.projects.demo.credentials | any(. == {anyOf: ["OPENCODE_AUTH_CONTENT"]})''
        ''.projects.demo.settings.DAEMON_APP == ".#"''
      ];

  # The single-Driver shorthand form needs no Driver named.
  driver-single-form = descriptionHolds "driver-single-form" configuration [
    ''.projects.demo.driver == "claude"''
    ''.projects.demo.credentials | any(. == {anyOf: ["CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_API_KEY"]})''
  ];

  # A Driver's env files and merges are offered to the launcher when a Secrets
  # file supplies them; none of them may Hold the Project.
  driver-env-files-optional =
    descriptionHolds "driver-env-files-optional"
      (configurationOf (mkDemo {
        agents.driver = "pi";
        # pi takes `<provider>/<model>` ids.
        agents.models = {
          default = "anthropic/claude-sonnet-5-5";
          scout = "anthropic/claude-haiku-5-5";
          review = "anthropic/claude-opus-5-5";
        };
      }))
      [
        ''.projects.demo.driver == "pi"''
        ''.projects.demo.optionalCredentials | index("PI_SETTINGS_CONTENT") != null''
        ''[.projects.demo.credentials[].anyOf[]] | index("PI_SETTINGS_CONTENT") == null''
        ".projects.demo.optionalCredentials | length == (unique | length)"
      ];

  # A pi Project needs only the Provider keys its model tiers use; the other
  # Providers' keys stay optional, so a Secrets file may still supply them.
  driver-model-prefix-anthropic-only =
    descriptionHolds "driver-model-prefix-anthropic-only"
      (configurationOf (mkDemo {
        agents.driver = "pi";
        agents.models = {
          default = "anthropic/claude-sonnet-5-5";
          scout = "anthropic/claude-haiku-5-5";
          review = "anthropic/claude-opus-5-5";
        };
      }))
      [
        ''.projects.demo.credentials | any(. == {anyOf: ["ANTHROPIC_API_KEY"]})''
        ''[.projects.demo.credentials[].anyOf[]] | index("OPENAI_API_KEY") == null''
        ''[.projects.demo.credentials[].anyOf[]] | index("PI_AUTH_CONTENT") == null''
        ''.projects.demo.optionalCredentials | index("OPENAI_API_KEY") != null''
        ''.projects.demo.optionalCredentials | index("ANTHROPIC_API_KEY") == null''
      ];

  # One tier on another Provider makes that Provider's key required.
  driver-model-prefix-second-provider =
    descriptionHolds "driver-model-prefix-second-provider"
      (configurationOf (mkDemo {
        agents.driver = "pi";
        agents.models = {
          default = "anthropic/claude-sonnet-5-5";
          scout = "anthropic/claude-haiku-5-5";
          review = "openai/gpt-5";
        };
      }))
      [
        ''.projects.demo.credentials | any(. == {anyOf: ["ANTHROPIC_API_KEY"]})''
        ''.projects.demo.credentials | any(. == {anyOf: ["OPENAI_API_KEY"]})''
        ''[.projects.demo.credentials[].anyOf[]] | index("GEMINI_API_KEY") == null''
        ''.projects.demo.optionalCredentials | index("GEMINI_API_KEY") != null''
        ''.projects.demo.optionalCredentials | index("OPENAI_API_KEY") == null''
      ];

  # A github-copilot tier needs pi's OAuth slice, not an API key.
  driver-model-prefix-github-copilot-pi =
    descriptionHolds "driver-model-prefix-github-copilot-pi"
      (configurationOf (mkDemo {
        agents.driver = "pi";
        agents.models = {
          default = "anthropic/claude-sonnet-5-5";
          scout = "github-copilot/gpt-5-mini";
          review = "anthropic/claude-opus-5-5";
        };
      }))
      [
        ''.projects.demo.credentials | any(. == {anyOf: ["PI_AUTH_CONTENT"]})''
      ];

  # A tier set to "" (as the unset filer is) matches no prefix, so it asks
  # for no Provider key.
  driver-model-prefix-empty-tier =
    descriptionHolds "driver-model-prefix-empty-tier"
      (configurationOf (mkDemo {
        agents.driver = "pi";
        agents.models = {
          default = "anthropic/claude-sonnet-5-5";
          scout = "";
          review = "";
        };
      }))
      [
        ''.projects.demo.settings.SCOUT_MODEL == ""''
        ''.projects.demo.settings.FILER_MODEL == ""''
        ''.projects.demo.credentials | any(. == {anyOf: ["ANTHROPIC_API_KEY"]})''
        ''[.projects.demo.credentials[].anyOf[]] | index("OPENAI_API_KEY") == null''
        ''[.projects.demo.credentials[].anyOf[]] | index("PI_AUTH_CONTENT") == null''
        ''.projects.demo.optionalCredentials | index("OPENAI_API_KEY") != null''
      ];

  # opencode's one gated credential follows its github-copilot prefix.
  driver-model-prefix-opencode =
    let
      opencodeWith =
        models:
        configurationOf (mkDemo {
          agents.driver = "opencode";
          agents.models = models;
        });
    in
    pkgs.runCommand "driver-model-prefix-opencode"
      {
        nativeBuildInputs = [ pkgs.jq ];
        copilot = opencodeWith {
          default = "github-copilot/gpt-5";
          scout = "github-copilot/gpt-5-mini";
          review = "github-copilot/gpt-5";
        };
        other = opencodeWith {
          default = "anthropic/claude-sonnet-5-5";
          scout = "anthropic/claude-haiku-5-5";
          review = "anthropic/claude-opus-5-5";
        };
      }
      ''
        check() { jq -e "$2" "$1/description.json" >/dev/null || { echo "$1: expected $2" >&2; cat "$1/description.json" >&2; exit 1; }; }
        check $copilot '.projects.demo.credentials | any(. == {anyOf: ["OPENCODE_AUTH_CONTENT"]})'
        check $copilot '.projects.demo.optionalCredentials | index("OPENCODE_AUTH_CONTENT") == null'
        check $other '[.projects.demo.credentials[].anyOf[]] | index("OPENCODE_AUTH_CONTENT") == null'
        check $other '.projects.demo.optionalCredentials | index("OPENCODE_AUTH_CONTENT") != null'
        touch $out
      '';

  # spindrift exports no tier list, so Katabatic's kept one must track the
  # driver-valued MODEL knobs in the pinned env-schema. It misses a tier that is
  # not named `MODEL`/`*_MODEL` or not marked `driverValued`.
  model-tier-keys-match-spindrift =
    let
      inherit (pkgs) lib;
      sorted = lib.sort lib.lessThan;
      kept = sorted (import ../configuration/model-tiers.nix);
      pinned = sorted (
        map (row: row.env) (
          lib.filter (
            row: (row.driverValued or false) && (row.env == "MODEL" || lib.hasSuffix "_MODEL" row.env)
          ) (builtins.attrValues (import "${spindrift}/lib/env-schema.nix"))
        )
      );
    in
    pkgs.runCommand "model-tier-keys-match-spindrift" { } (
      if kept == pinned then
        "touch $out"
      else
        ''
          echo "nix/configuration/model-tiers.nix drifted from spindrift's env-schema:" >&2
          echo "  kept:      ${lib.concatStringsSep " " kept}" >&2
          echo "  spindrift: ${lib.concatStringsSep " " pinned}" >&2
          exit 1
        ''
    );

  # An entry names which of the Consumer flake's Drivers its Project runs.
  driver-named =
    descriptionHolds "driver-named"
      (configurationFlakeWith { demo.driver = "claude"; } { demo = twoDriverConsumer; })
      .packages.${system}.default
      [
        ''.projects.demo.driver == "claude"''
        ''.projects.demo.credentials | any(. == {anyOf: ["CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_API_KEY"]})''
        ''.projects.demo.credentials | any(. == {anyOf: ["OPENCODE_AUTH_CONTENT"]}) | not''
        # The launcher app is the one setting that differs between the two Drivers.
        ''.projects.demo.settings.DAEMON_APP == ".#claude"''
        # spindrift wrote that app, and its self app, for this Driver; the
        # Consumer did not, so only the Consumer's own Runtime is recorded.
        ''.projects.demo.ignoredSettings | map(.setting) == ["runtime"]''
      ];

  # Every Consumer setting Katabatic ignores is recorded for its Project, named
  # by its path in the Consumer's export; the butler ones are not run at all.
  # The launcher honours the Consumer's security settings, so they are absent.
  ignored-settings-recorded =
    descriptionHolds "ignored-settings-recorded" (configurationOf ignoringConsumer)
      [
        ''
          .projects.demo.ignoredSettings == [
            {setting: "defaults.butlerChores", notRun: true},
            {setting: "defaults.continuousDispatch", notRun: false},
            {setting: "defaults.daemonAwakeWindow", notRun: false},
            {setting: "defaults.daemonIdleFloor", notRun: false},
            {setting: "defaults.maxJobs", notRun: false},
            {setting: "defaults.maxParallel", notRun: false},
            {setting: "defaults.researchReservation", notRun: false},
            {setting: "runtime", notRun: false}
          ]''
      ];

  # Recording a setting does not honour it: the Project runs the host's
  # Runtime and the host's Pool size, not the Consumer's.
  ignored-settings-not-honoured =
    descriptionHolds "ignored-settings-not-honoured" (configurationOf ignoringConsumer)
      [
        ''.projects.demo.runtime == "bwrap"''
        ".host.pool.size == 2"
      ];

  # A Consumer that sets none of them has nothing recorded.
  ignored-settings-none = descriptionHolds "ignored-settings-none" (configurationOf (mkDemo {
    infra.runtime = null;
  })) [ ".projects.demo.ignoredSettings == []" ];

  # Nor does a Consumer's unset knob list as ignored under an oci host: only
  # a set one (see unhonoured-setting-oci-consumer) does.
  ignored-settings-none-oci =
    descriptionHolds "ignored-settings-none-oci"
      (fixtures.mkConfigurationFlake {
        inherit system;
        katabatic = self;
        projects.demo = mkDemo { infra.runtime = null; };
        pool.size = 2;
        runtime = "podman";
      }).packages.${system}.default
      [ ".projects.demo.ignoredSettings == []" ];

  # On its default Driver, a Consumer's own Daemon app is its setting, and
  # recorded; only a non-default Driver's, written by spindrift, is not.
  ignored-settings-default-driver-daemon-app =
    descriptionHolds "ignored-settings-default-driver-daemon-app"
      (configurationOf (mkDemo {
        infra.runtime = null;
        dispatch.daemonApp = ".#custom";
      }))
      [ ''.projects.demo.ignoredSettings == [{setting: "defaults.daemonApp", notRun: false}]'' ];

  # An entry naming a Runtime replaces the host's for that Project alone.
  runtime-named =
    descriptionHolds "runtime-named"
      (configurationFlakeWith { second.runtime = "podman"; } {
        first = mkDemo { };
        second = mkDemo { forge.repoSlug = "example/other"; };
      }).packages.${system}.default
      [
        ''.projects.first.runtime == "bwrap"''
        ''.projects.second.runtime == "podman"''
        ''.host.runtime == "bwrap"''
      ];

  # An entry naming a Driver the real Consumer flake does not declare fails.
  # The message is matched in an eval-fails build, where there is no flake to
  # import, so the export's Driver names are spliced in as text, never its values.
  driver-named-undeclared-consumer =
    let
      undeclared = "gemini";
      export = twoDriverConsumer.legacyPackages.${system}.spindriftHarnessArguments;
      declared = builtins.attrNames export.drivers;
      evaluated =
        builtins.tryEval
          (configurationFlakeWith { demo.driver = undeclared; } { demo = twoDriverConsumer; })
          .packages.${system}.default.drvPath;
      messaged = evalFails {
        name = "driver-named-undeclared-consumer-message";
        configuration = ''
          {
            pool.size = 2;
            runtime = "bwrap";
            projects.myproj = {
              flake = stubFlake // {
                legacyPackages.${system}.spindriftHarnessArguments = {
                  spindriftVersion = "${pinnedVersion}";
                  defaultDriver = "${export.defaultDriver}";
                  drivers = {
                    ${pkgs.lib.concatMapStringsSep "\n" (
                      d: ''${d} = throw "${d} must not be read";''
                    ) declared}
                  };
                };
              };
              driver = "${undeclared}";
            };
          }
        '';
        expect = [
          "myproj"
          "projects.myproj.driver"
          "'${undeclared}'"
          (pkgs.lib.concatMapStringsSep ", " (d: "'${d}'") declared)
          "fix the Consumer flake and move its Pin"
          "put the Pin back"
          "disable the Project"
        ];
        once = [ "Ways through" ];
      };
    in
    assert
      !evaluated.success
      || throw "a Configuration naming the undeclared Driver '${undeclared}' evaluated";
    pkgs.linkFarm "driver-named-undeclared-consumer" { inherit messaged; };

  consumer-local-issue-tracker = localBackendRefused {
    name = "consumer-local-issue-tracker";
    role = "Issue Tracker";
    key = "issueTracker";
    option = localIssueTracker;
  };

  consumer-local-code-forge = localBackendRefused {
    name = "consumer-local-code-forge";
    role = "Code Forge";
    key = "codeForge";
    option = localCodeForge;
  };

  # A Consumer flake that sets infra.registryProxyRoutesFile fails: the host
  # file can name a credential helper the host would run. The real Consumer is
  # tried for the failure, and the message is matched in an eval-fails build,
  # where there is no flake to import.
  consumer-registry-routes-file =
    let
      consumer = mkDemo { infra.registryProxyRoutesFile = "/etc/registry-routes.toml"; };
      export = consumer.legacyPackages.${system}.spindriftHarnessArguments;
      published = export.drivers.${export.defaultDriver}.defaults.registryProxyRoutesFile;
      evaluated =
        builtins.tryEval
          (configurationFlakeOf { demo = consumer; }).packages.${system}.default.drvPath;
      messaged = evalFails {
        name = "consumer-registry-routes-file-message";
        configuration = ''
          {
            pool.size = 2;
            runtime = "bwrap";
            projects.myproj.flake = stubFlake // {
              legacyPackages.${system}.spindriftHarnessArguments = {
                spindriftVersion = "${pinnedVersion}";
                defaultDriver = "${export.defaultDriver}";
                drivers.${export.defaultDriver} = {
                  nixpkgs = nixpkgs;
                  system = "${system}";
                  driver = "${export.defaultDriver}";
                  defaults.registryProxyRoutesFile = "${published}";
                };
              };
            };
          }
        '';
        expect = [
          "myproj"
          "infra.registryProxyRoutesFile"
          "credential helper"
          "runs only its own programs on the host"
          "fix the Consumer flake and move its Pin"
          "put the Pin back"
          "disable the Project"
        ];
        once = [ "Ways through" ];
      };
    in
    assert
      !evaluated.success
      || throw "a Configuration whose Consumer sets infra.registryProxyRoutesFile evaluated";
    pkgs.linkFarm "consumer-registry-routes-file" { inherit messaged; };

  # An empty infra.registryProxyRoutesFile is how spindrift's schema disables
  # the registry proxy, and it names no routes file, so no helper can run.
  consumer-empty-registry-routes-file-builds =
    let
      consumer = mkDemo { infra.registryProxyRoutesFile = ""; };
      export = consumer.legacyPackages.${system}.spindriftHarnessArguments;
      published = export.drivers.${export.defaultDriver}.defaults.registryProxyRoutesFile;
      built = configurationOf consumer;
    in
    assert published == "" || throw "the Consumer does not export an empty registryProxyRoutesFile";
    pkgs.runCommand "consumer-empty-registry-routes-file-builds" { inherit built; } ''
      [ -x $built/projects/demo/launcher ] || { echo "no harness for the Project" >&2; exit 1; }
      touch $out
    '';

  # A Consumer flake that sets forge.remoteURL to a value git reads as an
  # option or a command transport fails: git gets the URL as a bare argument,
  # so the host would run a command the Consumer named.
  consumer-forge-remote-url =
    let
      refused =
        label: url:
        let
          consumer = mkDemo { forge.remoteURL = url; };
          export = consumer.legacyPackages.${system}.spindriftHarnessArguments;
          published = export.drivers.${export.defaultDriver}.defaults.codeForgeRemoteURL;
          evaluated =
            builtins.tryEval
              (configurationFlakeOf { demo = consumer; }).packages.${system}.default.drvPath;
        in
        assert published == url || throw "the Consumer flake did not export forge.remoteURL '${url}'";
        assert
          !evaluated.success
          || throw "a Configuration whose Consumer sets forge.remoteURL to '${url}' evaluated";
        evalFails {
          name = "consumer-forge-remote-url-${label}-message";
          configuration = ''
            {
              pool.size = 2;
              runtime = "bwrap";
              projects.myproj.flake = stubFlake // {
                legacyPackages.${system}.spindriftHarnessArguments = {
                  spindriftVersion = "${pinnedVersion}";
                  defaultDriver = "${export.defaultDriver}";
                  drivers.${export.defaultDriver} = {
                    nixpkgs = nixpkgs;
                    system = "${system}";
                    driver = "${export.defaultDriver}";
                    defaults.codeForgeRemoteURL = "${published}";
                  };
                };
              };
            }
          '';
          expect = [
            "myproj"
            "forge.remoteURL"
            "runs only its own programs on the host"
            "fix the Consumer flake and move its Pin"
            "put the Pin back"
            "disable the Project"
          ];
          once = [ "Ways through" ];
        };
    in
    pkgs.linkFarm "consumer-forge-remote-url" {
      option = refused "option" "--upload-pack=touch /tmp/pwned;";
      transport = refused "transport" "ext::sh -c touch% /tmp/pwned";
    };

  # A Consumer's git.baseBranch reaches the launcher's `git fetch origin <branch>`
  # with no `--`, so a leading `-` is an option that runs a Consumer-named command.
  consumer-base-branch =
    let
      branch = "--upload-pack=touch /tmp/pwned;";
      consumer = mkDemo { git.baseBranch = branch; };
      export = consumer.legacyPackages.${system}.spindriftHarnessArguments;
      published = export.drivers.${export.defaultDriver}.defaults.baseBranch;
      evaluated =
        builtins.tryEval
          (configurationFlakeOf { demo = consumer; }).packages.${system}.default.drvPath;
    in
    assert published == branch || throw "the Consumer flake did not export git.baseBranch '${branch}'";
    assert
      !evaluated.success
      || throw "a Configuration whose Consumer sets git.baseBranch to '${branch}' evaluated";
    evalFails {
      name = "consumer-base-branch-message";
      configuration = ''
        {
          pool.size = 2;
          runtime = "bwrap";
          projects.myproj.flake = stubFlake // {
            legacyPackages.${system}.spindriftHarnessArguments = {
              spindriftVersion = "${pinnedVersion}";
              defaultDriver = "${export.defaultDriver}";
              drivers.${export.defaultDriver} = {
                nixpkgs = nixpkgs;
                system = "${system}";
                driver = "${export.defaultDriver}";
                defaults.baseBranch = "${published}";
              };
            };
          };
        }
      '';
      expect = [
        "myproj"
        "git.baseBranch"
        "runs only its own programs on the host"
        "fix the Consumer flake and move its Pin"
        "put the Pin back"
        "disable the Project"
      ];
      once = [ "Ways through" ];
    };

  # Two enabled Projects on one Issue Tracker scope whose Issue routes are
  # identical draw from the same queue, so the build fails and names both.
  issue-route-identical =
    let
      side = routeSide { route.label = "x"; };
    in
    routeClashFails {
      name = "issue-route-identical";
      alpha = side;
      beta = side;
      expect = [
        "example/demo"
        "Issue route 'label=x'"
      ];
    };

  # Every clashing pair is named in the one failure, so three overlapping
  # Projects are not found one build at a time.
  issue-route-every-pair-named =
    let
      side = routeSide { route.label = "x"; };
    in
    routeClashFails {
      name = "issue-route-every-pair-named";
      alpha = side;
      beta = side;
      gamma = side;
      expect = [
        "Projects 'alpha' and 'beta'"
        "Projects 'alpha' and 'gamma'"
        "Projects 'beta' and 'gamma'"
      ];
    };

  # A Project with no Issue route takes the whole scope, which holds the other's
  # Issues.
  issue-route-one-empty = routeClashFails {
    name = "issue-route-one-empty";
    alpha = routeSide { };
    beta = routeSide { route.label = "x"; };
    expect = [
      "no Issue route"
      "Issue route 'label=x'"
      "example/demo"
    ];
  };

  # A route whose selectors the other's holds, and more, contains it: the
  # narrower one's Issues are also the wider one's.
  issue-route-contains-other = routeClashFails {
    name = "issue-route-contains-other";
    alpha = routeSide {
      scope = "ENG";
      jira = true;
      route.label = "orders-api";
    };
    beta = routeSide {
      scope = "ENG";
      jira = true;
      route = {
        label = "orders-api";
        component = "billing";
      };
    };
    expect = [
      "ENG"
      "on jira at https://example.invalid"
      "the route of 'alpha' contains the other's"
    ];
  };

  # The scope compares without letter case.
  issue-route-scope-case = routeClashFails {
    name = "issue-route-scope-case";
    alpha = routeSide { route.label = "x"; };
    beta = routeSide {
      scope = "Example/Demo";
      route.label = "x";
    };
    expect = [
      "example/demo"
      "Example/Demo"
    ];
  };

  # Neither route contains the other, or the scopes differ, so the Projects
  # draw from different queues.
  issue-route-disjoint-builds = descriptionHolds "issue-route-disjoint-builds" (configurationOf2
    (routeSide { route.label = "x"; })
    (routeSide {
      route.label = "y";
    })
  ) bothEnabled;

  issue-route-other-scope-builds = descriptionHolds "issue-route-other-scope-builds" (configurationOf2
    (routeSide { route.label = "x"; })
    (routeSide {
      scope = "example/other";
      route.label = "x";
    })
  ) bothEnabled;

  # Forgejo's host reads the same however its URL is spelled, and an unset one is
  # the default host: the spellings are one instance and so one queue.
  issue-route-same-instance-fails = routeClashFails {
    name = "issue-route-same-instance-fails";
    alpha = routeSide {
      scope = "me/app";
      forgejo = true;
      baseURL = "https://Codeberg.org/";
      route.label = "x";
    };
    beta = routeSide {
      scope = "me/app";
      forgejo = true;
      route.label = "x";
    };
    expect = [
      "on forgejo at https://Codeberg.org/ ('https://codeberg.org' for 'beta')"
    ];
  };

  # A port the scheme defaults to names the same host as none.
  issue-route-default-port-fails = routeClashFails {
    name = "issue-route-default-port-fails";
    alpha = routeSide {
      scope = "me/app";
      forgejo = true;
      baseURL = "https://codeberg.org:443";
      route.label = "x";
    };
    beta = routeSide {
      scope = "me/app";
      forgejo = true;
      route.label = "x";
    };
    expect = [
      "on forgejo at https://codeberg.org:443 ('https://codeberg.org' for 'beta')"
    ];
  };

  # A trailing slash is ignored on a URL with no scheme too.
  issue-route-schemeless-slash-fails = routeClashFails {
    name = "issue-route-schemeless-slash-fails";
    alpha = routeSide {
      scope = "me/app";
      forgejo = true;
      baseURL = "codeberg.org/";
      route.label = "x";
    };
    beta = routeSide {
      scope = "me/app";
      forgejo = true;
      baseURL = "codeberg.org";
      route.label = "x";
    };
    expect = [
      "on forgejo at codeberg.org/ ('codeberg.org' for 'beta')"
    ];
  };

  # Only the scheme and host fold: a path is case-sensitive, so a Forgejo served
  # under two paths is two instances.
  issue-route-other-path-builds = descriptionHolds "issue-route-other-path-builds" (configurationOf2
    (routeSide {
      scope = "me/app";
      forgejo = true;
      baseURL = "https://h.invalid/Git";
    })
    (routeSide {
      scope = "me/app";
      forgejo = true;
      baseURL = "https://h.invalid/git";
    })
  ) bothEnabled;

  # The same Jira project key on two sites is two queues.
  issue-route-other-site-builds = descriptionHolds "issue-route-other-site-builds" (configurationOf2
    (routeSide {
      scope = "ENG";
      jira = true;
      baseURL = "https://a.example.invalid";
    })
    (routeSide {
      scope = "ENG";
      jira = true;
      baseURL = "https://b.example.invalid";
    })
  ) bothEnabled;

  # A Project turned off draws from no queue, so an identical route clashes with nothing.
  issue-route-disabled-builds =
    let
      side = routeSide { route.label = "x"; };
    in
    descriptionHolds "issue-route-disabled-builds"
      (configurationFlakeWith { beta.enabled = false; } {
        alpha = side.consumer;
        beta = side.consumer;
      }).packages.${system}.default
      [
        ".projects.alpha.enabled == true"
        ".projects.beta.enabled == false"
      ];

  # An oci Project whose Consumer sets nixBuilderImage fails: it names an image
  # for the host's podman, though Katabatic forces builderFallback off and runs
  # none. The flake module never exports the key, so the export is written by
  # hand. A bwrap Project builds and lists it as ignored.
  consumer-nix-builder-image =
    let
      projectOn = runtime: ''
        projects.myproj = {
          runtime = "${runtime}";
          flake = stubFlake // {
            legacyPackages.${system}.spindriftHarnessArguments = {
              spindriftVersion = "${pinnedVersion}";
              defaultDriver = "claude";
              drivers.claude = {
                inherit nixpkgs;
                system = "${system}";
                nixBuilderImage = "registry.example/builder:1";
              };
            };
          };
        };
      '';
      onOci = evalFails {
        name = "consumer-nix-builder-image-oci-message";
        configuration = ''
          {
            pool.size = 2;
            runtime = "bwrap";
            ${projectOn "podman"}
          }
        '';
        expect = [
          "myproj"
          "nixBuilderImage"
          "a builder image the Consumer named for the host's podman"
          "runs only its own programs on the host"
          "fix the Consumer flake and move its Pin"
          "put the Pin back"
          "disable the Project"
        ];
        once = [ "Ways through" ];
      };
      # Over a real module export, since the half that builds needs a Consumer
      # whose harness can be built.
      bwrapConsumer =
        let
          consumer = mkDemo { };
          export = consumer.legacyPackages.${system}.spindriftHarnessArguments;
        in
        consumer
        // {
          legacyPackages = consumer.legacyPackages // {
            ${system} = consumer.legacyPackages.${system} // {
              spindriftHarnessArguments = export // {
                drivers = export.drivers // {
                  ${export.defaultDriver} = export.drivers.${export.defaultDriver} // {
                    nixBuilderImage = "registry.example/builder:1";
                  };
                };
              };
            };
          };
        };
      onBwrap = descriptionHolds "consumer-nix-builder-image-bwrap" (configurationOf bwrapConsumer) [
        ''.projects.demo.ignoredSettings | any(. == {setting: "nixBuilderImage", notRun: false})''
      ];
    in
    pkgs.linkFarm "consumer-nix-builder-image" { inherit onOci onBwrap; };

  # A setting the Project's Runtime does not honour does not fail the build:
  # it is listed in the Project's ignored settings.
  unhonoured-setting-consumer =
    descriptionHolds "unhonoured-setting-consumer"
      (configurationOf (mkDemoWith [ ] { infra.image.extraClosures = _: [ ]; }))
      [
        ''.projects.demo.ignoredSettings | any(. == {setting: "extraClosures", notRun: false})''
      ];

  # Unlike a setting, a network mode the Runtime accepts but renders without
  # effect fails the build, named as NETWORK_MODE=<mode>.
  unhonoured-network-mode-consumer =
    let
      hostConsumer = mkDemoWith [ ] { infra.network.mode = "host"; };
      evaluated =
        builtins.tryEval
          (configurationFlakeWith { demo.runtime = "podman"; } { demo = hostConsumer; })
          .packages.${system}.default.drvPath;
      # bwrap honours `host`, so the option is real and only podman refuses it.
      onBwrap = builtins.tryEval (configurationOf hostConsumer).drvPath;
      messaged = evalFails {
        name = "unhonoured-network-mode-consumer-message";
        configuration = ''
          {
            pool.size = 2;
            runtime = "bwrap";
            projects.myproj = {
              runtime = "podman";
              flake = stubFlake // {
                legacyPackages.${system}.spindriftHarnessArguments = {
                  spindriftVersion = "${pinnedVersion}";
                  defaultDriver = "claude";
                  drivers.claude = {
                    inherit nixpkgs;
                    defaults.networkMode = "host";
                  };
                };
              };
            };
          }
        '';
        expect = [
          "myproj"
          "NETWORK_MODE=host"
          "podman"
          "give the Project its own Runtime"
          "change the Consumer flake and move its Pin"
          "disable the Project"
        ];
        once = [ "Ways through" ];
      };
    in
    assert
      onBwrap.success || throw "a bwrap Project whose Consumer sets NETWORK_MODE=host did not evaluate";
    assert
      !evaluated.success || throw "a podman Project whose Consumer sets NETWORK_MODE=host evaluated";
    pkgs.linkFarm "unhonoured-network-mode-consumer" { inherit messaged; };

  # The same holds under oci, whose family ignores a bwrap-only knob; here the
  # host's own Runtime is oci.
  unhonoured-setting-oci-consumer =
    descriptionHolds "unhonoured-setting-oci-consumer"
      (fixtures.mkConfigurationFlake {
        inherit system;
        katabatic = self;
        projects.demo = mkDemoWith [ ] { infra.nix.hostPrebuild = "checks-inbox"; };
        pool.size = 2;
        runtime = "podman";
      }).packages.${system}.default
      [
        ''.projects.demo.runtime == "podman"''
        ''.projects.demo.ignoredSettings | any(. == {setting: "defaults.bwrapHostPrebuild", notRun: false})''
      ];

  # A Project given its own Runtime is checked against that one, not the host's.
  unhonoured-setting-own-runtime =
    descriptionHolds "unhonoured-setting-own-runtime"
      (configurationFlakeWith { demo.runtime = "podman"; } {
        demo = mkDemoWith [ ] { infra.nix.hostPrebuild = "checks-inbox"; };
      }).packages.${system}.default
      [
        ''.projects.demo.runtime == "podman"''
        ''.projects.demo.ignoredSettings | any(. == {setting: "defaults.bwrapHostPrebuild", notRun: false})''
      ];

  # A network mode the Runtime's family does not list at all is invalid under
  # it. Spindrift's own throw names the family and lands in the harness
  # context, so Katabatic fails it first, naming the Runtime.
  invalid-network-mode-consumer =
    let
      loopbackConsumer = mkDemoWith [ ] { infra.network.mode = "no-host-loopback"; };
      evaluated =
        builtins.tryEval
          (configurationFlakeOf { demo = loopbackConsumer; }).packages.${system}.default.drvPath;
      # oci lists and honours the mode on podman, so the option is real.
      onPodman =
        builtins.tryEval
          (configurationFlakeWith { demo.runtime = "podman"; } { demo = loopbackConsumer; })
          .packages.${system}.default.drvPath;
      messaged = evalFails {
        name = "invalid-network-mode-consumer-message";
        configuration = ''
          {
            pool.size = 2;
            runtime = "bwrap";
            projects.myproj.flake = stubFlake // {
              legacyPackages.${system}.spindriftHarnessArguments = {
                spindriftVersion = "${pinnedVersion}";
                defaultDriver = "claude";
                drivers.claude = {
                  inherit nixpkgs;
                  system = "${system}";
                  defaults.networkMode = "no-host-loopback";
                };
              };
            };
          }
        '';
        expect = [
          "myproj"
          "NETWORK_MODE=no-host-loopback"
          "bwrap"
          "give the Project its own Runtime"
          "change the Consumer flake and move its Pin"
          "disable the Project"
        ];
        once = [ "Ways through" ];
      };
    in
    assert
      !evaluated.success
      || throw "a bwrap Project whose Consumer sets NETWORK_MODE=no-host-loopback evaluated";
    assert
      onPodman.success
      || throw "a podman Project whose Consumer sets NETWORK_MODE=no-host-loopback did not evaluate";
    pkgs.linkFarm "invalid-network-mode-consumer" { inherit messaged; };

  # A Consumer export whose networkMode is not a string fails with the Project
  # named, in the read's own context.
  non-string-network-mode-consumer =
    let
      messaged = evalFails {
        name = "non-string-network-mode-consumer-message";
        configuration = ''
          {
            pool.size = 2;
            runtime = "bwrap";
            projects.myproj.flake = stubFlake // {
              legacyPackages.${system}.spindriftHarnessArguments = {
                spindriftVersion = "${pinnedVersion}";
                defaultDriver = "claude";
                drivers.claude = {
                  inherit nixpkgs;
                  system = "${system}";
                  defaults.networkMode = 5;
                };
              };
            };
          }
        '';
        expect = [
          "Project 'myproj' cannot be built"
          "defaults.networkMode to a value that is not a string"
          "fix the Consumer flake and move its Pin"
          "disable the Project"
        ];
        once = [ "Ways through" ];
      };
    in
    pkgs.linkFarm "non-string-network-mode-consumer" { inherit messaged; };

  # forge.remoteURL and git.baseBranch reach lib.hasPrefix, so a hand-written
  # export with a non-string must fail with Katabatic's message, not a type error.
  non-string-forge-settings-consumer =
    let
      failing =
        name: setting: defaults:
        evalFails {
          name = "non-string-forge-settings-consumer-${name}";
          configuration = ''
            {
              pool.size = 2;
              runtime = "bwrap";
              projects.myproj.flake = stubFlake // {
                legacyPackages.${system}.spindriftHarnessArguments = {
                  spindriftVersion = "${pinnedVersion}";
                  defaultDriver = "claude";
                  drivers.claude = {
                    inherit nixpkgs;
                    system = "${system}";
                    defaults = ${defaults};
                  };
                };
              };
            }
          '';
          expect = [
            "Project 'myproj' cannot be built"
            "${setting} to a value that is not a string"
            "fix the Consumer flake and move its Pin"
            "disable the Project"
          ];
          once = [ "Ways through" ];
        };
    in
    pkgs.linkFarm "non-string-forge-settings-consumer" {
      remote-url =
        failing "remote-url" "defaults.codeForgeRemoteURL (forge.remoteURL)"
          "{ codeForgeRemoteURL = 5; }";
      base-branch = failing "base-branch" "defaults.baseBranch (git.baseBranch)" "{ baseBranch = 5; }";
    };

  # The Consumer that fails invalid-network-mode-consumer builds once its
  # Project is given a Runtime that lists and honours the mode.
  invalid-network-mode-own-runtime =
    descriptionHolds "invalid-network-mode-own-runtime"
      (configurationFlakeWith { demo.runtime = "podman"; } {
        demo = mkDemoWith [ ] { infra.network.mode = "no-host-loopback"; };
      }).packages.${system}.default
      [ ''.projects.demo.runtime == "podman"'' ];

  # A Driver the Project does not run is never forced: its broken arguments
  # fail nothing, whether it is the one left unnamed or the default.
  driver-unrun-broken-builds =
    let
      builds =
        name: entries: broken: driver:
        descriptionHolds name
          (configurationFlakeWith entries { demo = twoDriverConsumerBreaking broken; })
          .packages.${system}.default
          [ ''.projects.demo.driver == "${driver}"'' ];
    in
    pkgs.linkFarm "driver-unrun-broken-builds" {
      other-broken-none-named = builds "driver-unrun-broken-other" { } "claude" "fixturedriver";
      default-broken-other-named = builds "driver-unrun-broken-default" {
        demo.driver = "claude";
      } "fixturedriver" "claude";
    };

  # The offered template with the operator's blanks filled in and one Project
  # supplied, built as an operator builds it. The template's own text is
  # substituted rather than instantiated: `nix flake init` would fetch its inputs.
  template-filled-in-builds =
    let
      filled =
        builtins.replaceStrings
          [ "pool.size = null;" "x86_64-linux" "name = null;" "email = null;" ]
          [ "pool.size = 2;" system "name = \"Test Operator\";" "email = \"operator@example.invalid\";" ]
          (builtins.readFile "${self.templates.default.path}/flake.nix");
      instantiated = import (builtins.toFile "flake.nix" filled);
      operatorFlake = instantiated.outputs {
        self = operatorFlake;
        katabatic = self;
        my-project = mkDemo { };
      };
    in
    descriptionHolds "template-filled-in-builds" operatorFlake.packages.${system}.default [
      ".host.pool.size == 2"
      ''.host.runtime == "bwrap"''
      ''.projects."my-project".runtime == "bwrap"''
    ];

  # The template as an operator receives it, nothing filled in. Only the
  # system is substituted, so the check also runs on aarch64-linux.
  template-unfilled-names-pool-size = evalFails {
    name = "template-unfilled-names-pool-size";
    call =
      let
        unfilled = pkgs.writeText "flake.nix" (
          builtins.replaceStrings [ "x86_64-linux" ] [ system ] (
            builtins.readFile "${self.templates.default.path}/flake.nix"
          )
        );
      in
      ''
        builder:
        ((import ${unfilled}).outputs {
          katabatic.lib.mkConfiguration = builder;
        }).packages.${system}.default
      '';
    expect = [
      "pool.size"
      "is not of type `positive integer"
    ];
  };

  # What an operator reads: one comment, pointing at the host prerequisites,
  # and the Runtime the template carries. A trailing comment would add a `#`
  # to a line that is not itself a comment line, so counting `#` in the whole
  # text catches both.
  template-has-one-comment =
    let
      text = builtins.readFile "${self.templates.default.path}/flake.nix";
      lines = pkgs.lib.splitString "\n" text;
      commentLines = builtins.filter (l: pkgs.lib.hasPrefix "#" (pkgs.lib.trim l)) lines;
      hashes = builtins.length (pkgs.lib.splitString "#" text) - 1;
    in
    assert
      hashes == 1
      || throw "template carries ${toString hashes} `#` characters; expected exactly one comment";
    assert
      builtins.length commentLines == 1
      || throw "template carries ${toString (builtins.length commentLines)} comment lines; expected one";
    assert
      pkgs.lib.hasInfix "docs/host-prerequisites.md" (builtins.head commentLines)
      || throw "the template's comment does not point at docs/host-prerequisites.md";
    assert
      builtins.pathExists "${self}/docs/host-prerequisites.md"
      || throw "the template's comment points at docs/host-prerequisites.md, which does not exist";
    assert
      pkgs.lib.hasInfix ''runtime = "bwrap";'' text
      || throw "the template does not carry runtime = \"bwrap\";";
    pkgs.writeText "template-has-one-comment" text;

  # The way through the bwrap-on-Darwin error must evaluate. eval-fails.nix
  # runs on a dummy store, so only a check of its own can express this.
  podman-runtime-on-darwin-evaluates =
    let
      darwin = self.lib.mkConfiguration {
        system = "aarch64-darwin";
        pool.size = 2;
        runtime = "podman";
        git = {
          name = "Test Operator";
          email = "operator@example.invalid";
        };
      };
    in
    pkgs.writeText "podman-runtime-on-darwin-evaluates" (
      builtins.unsafeDiscardStringContext darwin.drvPath
    );

  # An enabled Project on each Runtime that runs on Darwin must evaluate there.
  # The Consumer is read for the Darwin system; spindrift builds its Box image
  # for the Linux twin. A disabled bwrap Project is not refused.
  projects-on-darwin-evaluate =
    let
      darwin = self.lib.mkConfiguration {
        system = "aarch64-darwin";
        pool.size = 2;
        runtime = "podman";
        git = {
          name = "Test Operator";
          email = "operator@example.invalid";
        };
        projects = {
          onHost.flake = mkDemo { };
          onDocker = {
            flake = mkDemo { forge.repoSlug = "example/other"; };
            runtime = "docker";
          };
          offBwrap = {
            flake = mkDemo { forge.repoSlug = "example/third"; };
            runtime = "bwrap";
            enabled = false;
          };
        };
      };
    in
    pkgs.writeText "projects-on-darwin-evaluate" (builtins.unsafeDiscardStringContext darwin.drvPath);

  # nixpkgs' nerdctl is Linux-only, so rancher's program is a location on the Mac.
  rancher-project-on-darwin-evaluates =
    let
      darwin = self.lib.mkConfiguration {
        system = "aarch64-darwin";
        pool.size = 2;
        runtime = "rancher";
        runtimes.rancher.program = "/Users/op/.rd/bin/nerdctl";
        git = {
          name = "Test Operator";
          email = "operator@example.invalid";
        };
        projects.demo.flake = mkDemo { };
      };
    in
    pkgs.writeText "rancher-project-on-darwin-evaluates" (
      builtins.unsafeDiscardStringContext darwin.drvPath
    );

  # The same Configuration flake, evaluated for each host with a Runtime that
  # host can run.
  configuration-evaluates-for-linux-and-macos =
    let
      flake = {
        packages = builtins.listToAttrs (
          map
            (host: {
              name = host.system;
              value.default = self.lib.mkConfiguration {
                inherit (host) system runtime;
                pool.size = 2;
                git = {
                  name = "Test Operator";
                  email = "operator@example.invalid";
                };
                projects.demo.flake = mkDemo { };
              };
            })
            [
              {
                inherit system;
                runtime = "bwrap";
              }
              {
                system = "aarch64-darwin";
                runtime = "podman";
              }
            ]
        );
      };
    in
    pkgs.writeText "configuration-evaluates-for-linux-and-macos" (
      builtins.unsafeDiscardStringContext (
        flake.packages.${system}.default.drvPath + "\n" + flake.packages.aarch64-darwin.default.drvPath
      )
    );
}
// import ./home-manager.nix {
  inherit
    self
    nixpkgs
    pkgs
    home-manager
    ;
}
// builtins.mapAttrs (name: case: evalFails ({ inherit name; } // case)) failures
// {
  dashboard-in-a-browser = import ./browser {
    inherit pkgs;
    katabatic = self.packages.${system}.katabatic;
  };

  # The Dashboard app's own tests, run by Node on the crate's sources.
  dashboard-app-wording =
    pkgs.runCommand "dashboard-app-wording" { nativeBuildInputs = [ pkgs.nodejs ]; }
      ''
        cd ${crate}/src/bin/katabatic-dashboard/app
        node --test '**/*.test.ts'
        touch $out
      '';

  # The hand-written OpenAPI document of the Dashboard's private API against its golden
  # fixtures: each tests/fixtures/dashboard-api/<name>.json must satisfy the component schema
  # named for it by the part of <name> before its first dot, capitalised (live.json: Live;
  # accepted.abort.json: Accepted, so one component can have several examples), and a document
  # that falls behind fails the build.
  dashboard-api-schema =
    let
      src = pkgs.lib.fileset.toSource {
        root = ../..;
        fileset = pkgs.lib.fileset.unions [
          ../../src/bin/katabatic-dashboard/openapi.json
          ../../tests/fixtures/dashboard-api
        ];
      };
    in
    pkgs.runCommand "dashboard-api-schema"
      {
        nativeBuildInputs = [
          pkgs.check-jsonschema
          pkgs.jq
          pkgs.python3Packages.openapi-spec-validator
        ];
      }
      ''
        doc=${src}/src/bin/katabatic-dashboard/openapi.json
        openapi-spec-validator "$doc"
        for fixture in ${src}/tests/fixtures/dashboard-api/*.json; do
          name=$(basename "$fixture" .json)
          component=''${name%%.*}
          component=''${component^}
          jq -e --arg c "$component" '.components.schemas | has($c)' "$doc" >/dev/null \
            || { echo "$name.json has no schema $component in the document"; exit 1; }
          # A root schema that refers into the document, so its own #/components refs resolve.
          jq --arg c "$component" \
            '. + {"$schema": "https://json-schema.org/draft/2020-12/schema", "$ref": "#/components/schemas/\($c)"}' \
            "$doc" > "$name.schema.json"
          check-jsonschema --schemafile "$name.schema.json" "$fixture"
        done

        # Every schema is closed, so each object of each fixture, in turn, is given a field the
        # schema does not list, and must be refused.
        for fixture in ${src}/tests/fixtures/dashboard-api/*.json; do
          name=$(basename "$fixture" .json)
          jq -c '[path(..|select(type == "object"))] | .[]' "$fixture" | while read -r path; do
            jq --argjson p "$path" 'setpath($p + ["unlisted"]; true)' "$fixture" > mutant.json
            if check-jsonschema --schemafile "$name.schema.json" mutant.json >/dev/null 2>&1; then
              echo "$name.json is accepted with an extra field at $path"
              exit 1
            fi
          done
        done
        touch $out
      '';

  # What CI builds for a program-only change (see .github/ci/program-only).
  # A new check that runs the program or the Dashboard, or reads the crate's
  # sources or nix/checks/browser/driver.py, belongs in this list.
  program-checks = pkgs.linkFarm "program-checks" (
    pkgs.lib.genAttrs [
      "configuration-builds"
      "result-holds-the-program"
      "result-holds-the-dashboard"
      "result-applies-and-reports-like-the-program"
      "program-refuses-an-unreadable-description"
      "launcher-base-vars-in-step"
      "dashboard-in-a-browser"
      "dashboard-app-wording"
      "dashboard-api-schema"
    ] (name: self.checks.${system}.${name})
  );
}
