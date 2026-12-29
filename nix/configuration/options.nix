# The Configuration's options, declared once so a NixOS or home-manager
# wrapper can import this module and reuse them.
{
  lib,
  katabaticPkgs,
  spindriftRuntimes,
  spindriftSettingNames,
  ...
}:
let
  # A flake input as it arrives locked: an attrset with a store path. The
  # builder reads `rev` and the outputs itself.
  flakeInput = lib.mkOptionType {
    name = "flake";
    description = "a flake input (an attribute set with an outPath and a rev, the Pin)";
    check = x: builtins.isAttrs x && x ? outPath;
  };

  # `lib.addMetaAttrs` goes through `overrideAttrs`, which would rebuild the
  # package; this changes only the attribute set.
  withMainProgram =
    name: pkg:
    pkg
    // {
      meta = (pkg.meta or { }) // {
        mainProgram = name;
      };
    };

  # `lib.types.package` also takes a store-path string, which has no
  # `meta.mainProgram` to name the program by.
  program = lib.mkOptionType {
    name = "program";
    description = "a package with `meta.mainProgram` set";
    check = lib.isDerivation;
    merge =
      loc: defs:
      let
        pkg = lib.mergeOneOption loc defs;
        mainProgram = pkg.meta.mainProgram or null;
      in
      if mainProgram == null then
        throw "The option `${lib.showOption loc}` is the package '${pkg.name}', which has no `meta.mainProgram`, so Katabatic cannot tell which of its programs to run. Set `meta.mainProgram` on it (for example with `lib.addMetaAttrs { mainProgram = \"...\"; }`)."
      else if
        mainProgram == "" || mainProgram == "." || mainProgram == ".." || lib.hasInfix "/" mainProgram
      then
        # `lib.getExe` resolves `bin/<mainProgram>` for all three options, and a
        # helper's name also becomes its file on the launcher's PATH.
        throw
          "The option `${lib.showOption loc}` is the package '${pkg.name}', whose `meta.mainProgram` is \"${mainProgram}\", which is not a plain file name. Set `meta.mainProgram` on it to the name of the program in its `bin/` (no `/`, not empty)."
      else
        pkg;
  };

  # A string, never a Nix path: a path value, or a string interpolating one
  # (which carries store context), would be copied into the world-readable
  # store. A literal store path is refused too, as the file would be there.
  secretsFilePath =
    lib.types.addCheck (lib.types.strMatching "/.*") (
      s: !(lib.hasPrefix "${builtins.storeDir}/" s) && !(builtins.hasContext s)
    )
    // {
      description = "absolute path outside the Nix store, as a string naming the file by its location on the host";
    };

  # A program already on the host, named by where it is. Like secretsFilePath it
  # is a string that no store path or Nix path can reach, so the store never
  # holds it. A helper is linked under the location's last component, so no
  # component may be empty, `.` or `..` (which also catches a store path spelled
  # `/nix//store/...`), and no control character may reach a link name or
  # search-path entry. Nothing checks that the program exists.
  hostLocation =
    lib.types.addCheck (lib.types.strMatching "/.*") (
      s:
      !(lib.hasPrefix "${builtins.storeDir}/" s)
      && !(builtins.hasContext s)
      && builtins.match "[^[:cntrl:]]*" s != null
      && !(builtins.any (
        c:
        builtins.elem c [
          ""
          "."
          ".."
        ]
      ) (lib.drop 1 (lib.splitString "/" s)))
    )
    // {
      description = "absolute location of a program on the host, outside the Nix store, as a string with no control character and no empty, `.` or `..` component";
    };

  # A package, or the location on the host of a program that no package gives.
  programOrLocation = lib.types.either program hostLocation;

  # A package whose `bin/` is searched whole, so it needs no `meta.mainProgram`.
  binPackage = lib.mkOptionType {
    name = "package";
    description = "a package";
    check = lib.isDerivation;
    merge = lib.mergeOneOption;
  };
  binsOrLocation = lib.types.either binPackage hostLocation;

  # Names the launcher always sets, so an extra variable may not take one;
  # kept in step with BASE_VARS in src/launch.rs by a check.
  launcherBaseVars = import ./launcher-base-vars.nix;

  # One span of the week, shared by the host's and each Project's Awake window.
  timeOfDay = lib.types.strMatching "([01][0-9]|2[0-3]):[0-5][0-9]" // {
    description = "time of day as HH:MM, 00:00 to 23:59";
  };
  weekday = lib.types.enum [
    "mon"
    "tue"
    "wed"
    "thu"
    "fri"
    "sat"
    "sun"
  ];
  span = lib.types.submodule {
    options = {
      start = lib.mkOption {
        type = timeOfDay;
        example = "22:00";
        description = "The time of day the span starts, in the host's `timeZone`.";
      };
      end = lib.mkOption {
        type = timeOfDay;
        example = "06:00";
        description = ''
          The time of day the span ends, in the host's `timeZone`. An `end`
          earlier than `start` means the span crosses midnight into the next
          day; an `end` equal to `start` means it lasts a whole 24 hours.
        '';
      };
      days = lib.mkOption {
        type = lib.types.nullOr (lib.types.nonEmptyListOf weekday);
        default = null;
        example = [
          "mon"
          "fri"
        ];
        description = ''
          The weekdays on which the span starts; a span that crosses midnight
          ends on the day after. A day listed twice counts once. Null means it
          starts on every day.
        '';
      };
    };
  };

  # The timing and limit settings are whole positive numbers, so zero,
  # negatives and the wrong type are refused with the option's path in the
  # message.
  seconds =
    default: description:
    lib.mkOption {
      type = lib.types.ints.positive;
      inherit default;
      description = "${description}, in seconds.";
    };

  # Age-based removal is a switch and a whole positive number of days, so a
  # zero, negative or mistyped value is refused with the option's path in the
  # message, as the timing settings are.
  removal = defaultDays: what: judged: {
    enable = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = "Whether ${what} older than `days` are removed. Off by default, which removes nothing.";
    };
    days = lib.mkOption {
      type = lib.types.ints.positive;
      default = defaultDays;
      description = "How many days old ${what} must be to be removed when `enable` is set. ${judged}";
    };
  };
in
{
  options = {
    pool.size = lib.mkOption {
      type = lib.types.ints.positive;
      description = "How many Boxes the pool runs at once.";
    };

    dashboard = {
      # The pattern mirrors Rust's `SocketAddr` (no host names, port required,
      # octets and port in range, a numeric IPv6 scope); bracket classes stand
      # in for `\.` and `\]`, which Nix's regex dialect rejects.
      listenAddress = lib.mkOption {
        type =
          let
            octet = "(25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9]?[0-9])";
            port = "([0-9]{1,4}|[1-5][0-9]{4}|6[0-4][0-9]{3}|65[0-4][0-9]{2}|655[0-2][0-9]|6553[0-5])";
          in
          lib.types.strMatching "(${octet}([.]${octet}){3}|[[][0-9a-fA-F:.]+(%[0-9]+)?[]]):${port}";
        default = "127.0.0.1:8098";
        description = ''
          The address the Dashboard listens on, as `ip:port` or `[ipv6]:port`.
          Loopback by default; a non-loopback address serves every Project's
          logs to anyone who can reach it, unauthenticated.
        '';
      };

      # `looks.json` lists the Dashboard's looks in `Look::ALL` order; a test
      # in the Dashboard fails if the two drift, so a look added to one alone
      # never ships.
      look = lib.mkOption {
        type = lib.types.enum (lib.importJSON ./looks.json);
        default = "ledger";
        description = ''
          The look every Dashboard page opens in, unless the URL asks for
          another with `?look=`. `ledger` is the Ledger's own neutral look.
        '';
      };

      actions = {
        enable = lib.mkOption {
          type = lib.types.bool;
          default = false;
          description = ''
            Whether the Dashboard renders actions and accepts writes. Off, it
            renders no action and refuses every write.
          '';
        };

        behindAuthenticatingProxy = lib.mkOption {
          type = lib.types.bool;
          default = false;
          description = ''
            Declares that an authenticating proxy fronts the Dashboard. With
            `dashboard.actions.enable` on and a `dashboard.listenAddress` that
            is not loopback, the Dashboard refuses to start unless this is
            true.
          '';
        };
      };
    };

    probe = {
      baseInterval = seconds 60 "The base interval between probes of a Project's Demand";
      idleCeiling = seconds 600 "The ceiling the probe interval grows to while a Project stays idle";
      timeLimit = seconds 120 "The time limit on a probe made on Demand";
    };

    backingOff = {
      threshold = lib.mkOption {
        type = lib.types.ints.positive;
        default = 3;
        description = "How many consecutive failures put a Project into Backing off.";
      };
      firstWait = seconds 300 "The first wait of a Backing off Project";
      ceiling = seconds 3600 "The ceiling for Backing off, for failing probes and failing Box builds";
    };

    lateMergeSweep = {
      interval = seconds 600 "The interval between late-merge sweeps";
      timeLimit = seconds 300 "The time limit on a late-merge sweep";
    };

    boxBuild = {
      concurrency = lib.mkOption {
        type = lib.types.ints.positive;
        default = 1;
        description = "How many Box builds run at once.";
      };
      timeLimit = seconds 7200 "The time limit on a Box build";
    };

    runtimeCheck.timeLimit = seconds 120 "The time limit on a Runtime check";

    checkInterval = seconds 300 "The interval between Runtime checks and routine Box rebuilds";

    awakeWindow = lib.mkOption {
      type = lib.types.listOf span;
      default = [ ];
      description = ''
        The spans of the week in which Katabatic acts for any Project. A
        Project is awake only inside this and its own `awakeWindow`. Empty
        means always awake. Needs `timeZone`.
      '';
    };
    timeZone = lib.mkOption {
      type = lib.types.nullOr (lib.types.strMatching "[A-Za-z][A-Za-z0-9_+-]*(/[A-Za-z0-9_+-]+)*");
      default = null;
      example = "Europe/London";
      description = ''
        The one time zone, as an IANA name, in which every Awake window is
        read. Its shape is checked (letters, digits, `_`, `+` and `-`, with
        components separated by `/`); the name is not checked against the time
        zone database. Required once any Awake window is declared.
      '';
    };

    appliedBuild.checkInterval = seconds 2 "The interval at which the running Katabatic checks the Applied-build link";
    appliedBuild.applyWait = seconds 300 "How long Apply waits for the running Katabatic to become the new build";

    requests.maxAge = seconds 30 "The staleness bound on a Request: how long the command waits for the answering event";

    pause.longest = seconds 86400 "The longest a Project may be paused for";

    logRemoval =
      removal 60 "Child logs and the kept output of failed probes, sweeps and Box builds"
        "Age is judged from the file's modification time.";
    eventsRemoval = removal 120 "events in the Events database" "Age is judged from an event's time.";
    childrenRemoval =
      removal 120 "ended Children in the Events database"
        "Age is judged from the time the Child ended; a running Child, or one that never started, is never removed.";

    child = {
      abortWait = seconds 120 "How long to wait for an aborting Child";
      leftoverCheckInterval = seconds 5 "How often to check whether a leftover Child is gone";
      turnBound = seconds 120 "How long a Child may hold the starting turn before it passes on";
    };

    runtime = lib.mkOption {
      type = lib.types.enum spindriftRuntimes;
      description = "The Box runtime every Project's harness is built for, unless its entry names its own.";
    };

    runtimes = {
      bwrap = {
        program = lib.mkOption {
          type = programOrLocation;
          default = katabaticPkgs.bubblewrap;
          defaultText = lib.literalExpression "pkgs.bubblewrap";
          description = "The package whose main program is the `bwrap` every launcher runs, or the absolute location of a `bwrap` on the host as a string. A location is not checked when the Configuration is built.";
        };
        helperPrograms = lib.mkOption {
          type = lib.types.listOf programOrLocation;
          # The launcher's pasta runs `sh` by bare name, and a Katabatic search
          # path holds no shell. spindrift also runs pasta by that name, which
          # passt's own main program (`passt`) is not.
          default = [
            (withMainProgram "pasta" katabaticPkgs.passt)
            (withMainProgram "sh" (
              katabaticPkgs.runCommand "katabatic-sh" { } ''
                mkdir -p $out/bin
                ln -s ${katabaticPkgs.dash}/bin/dash $out/bin/sh
              ''
            ))
          ];
          defaultText = lib.literalExpression "[ pasta (from pkgs.passt) sh (from pkgs.dash) ]";
          description = ''
            The packages whose main programs a launcher's `bwrap` needs by bare
            name, in search-path order. An entry may instead be the absolute
            location of a program on the host as a string, reached by its last
            component. A declared list replaces the default.
          '';
        };
      };

      podman = {
        program = lib.mkOption {
          type = programOrLocation;
          default = katabaticPkgs.podman;
          defaultText = lib.literalExpression "pkgs.podman";
          description = "The package whose main program is the `podman` every launcher runs, or the absolute location of a `podman` on the host as a string. A location is not checked when the Configuration is built.";
        };
        helperPrograms = lib.mkOption {
          type = lib.types.listOf programOrLocation;
          default = [ ];
          description = ''
            The packages whose main programs a launcher's `podman` needs by bare
            name, in search-path order. An entry may instead be the absolute
            location of a program on the host as a string, reached by its last
            component. A declared list replaces the default.
          '';
        };
      };

      docker = {
        program = lib.mkOption {
          type = programOrLocation;
          # `pkgs.docker` is the daemon bundle; the client's main program is `docker`.
          default = katabaticPkgs.docker-client;
          defaultText = lib.literalExpression "pkgs.docker-client";
          description = "The package whose main program is the `docker` every launcher runs, or the absolute location of a `docker` on the host as a string. A location is not checked when the Configuration is built.";
        };
        helperPrograms = lib.mkOption {
          type = lib.types.listOf programOrLocation;
          default = [ ];
          description = ''
            The packages whose main programs a launcher's `docker` needs by bare
            name, in search-path order. An entry may instead be the absolute
            location of a program on the host as a string, reached by its last
            component. A declared list replaces the default.
          '';
        };
      };

      rancher = {
        program = lib.mkOption {
          type = lib.types.nullOr programOrLocation;
          default = null;
          example = "/home/operator/.rd/bin/nerdctl";
          description = ''
            The package whose main program is the `nerdctl` every launcher runs,
            or the absolute location of a `nerdctl` on the host as a string.
            Required for a Project that runs on the `rancher` Runtime, and read
            only then. It has no default because the client must match the
            Rancher Desktop VM the operator installed, and Katabatic cannot
            know which; point it at the `nerdctl` Rancher Desktop installed,
            such as the one under `~/.rd/bin` (written out in full). A location
            is not checked when the Configuration is built.
          '';
        };
        helperPrograms = lib.mkOption {
          type = lib.types.listOf programOrLocation;
          default = [ ];
          description = ''
            The packages whose main programs a launcher's `nerdctl` needs by
            bare name, in search-path order. An entry may instead be the
            absolute location of a program on the host as a string, reached by
            its last component. A declared list replaces the default.
          '';
        };
      };
    };

    nixProgram = lib.mkOption {
      type = programOrLocation;
      default = katabaticPkgs.nix;
      defaultText = lib.literalExpression "pkgs.nix";
      description = "The package whose main program is the `nix` a Box build runs, or the absolute location of a `nix` on the host as a string. A location is not checked when the Configuration is built.";
    };

    secretCommandPrograms = lib.mkOption {
      type = lib.types.listOf binsOrLocation;
      default = [ ];
      example = lib.literalExpression "[ pkgs.rbw ]";
      description = ''
        The packages whose programs a Secrets file's `<NAME>_CMD` command may
        run by bare name, searched in order after Katabatic's own programs. A
        launcher never sees them. An entry may instead be the absolute
        location of a program on the host as a string, reached by its last
        component. A location is not checked when the Configuration is built.
      '';
    };

    # Required: with the host's own git configuration hidden from launchers,
    # a Project whose Consumer flake sets none would fail every probe.
    git = {
      name = lib.mkOption {
        type = lib.types.nonEmptyStr;
        example = "Katabatic Operator";
        description = "The git `user.name` a launcher uses when its Consumer flake sets none.";
      };
      email = lib.mkOption {
        type = lib.types.nonEmptyStr;
        example = "operator@example.com";
        description = "The git `user.email` a launcher uses when its Consumer flake sets none.";
      };
    };

    secretsFile = lib.mkOption {
      type = lib.types.nullOr secretsFilePath;
      default = null;
      example = "/run/secrets/katabatic.env";
      description = ''
        An absolute path, outside the Nix store, to the host-wide Secrets
        file: credential values as plain data, offered to every Project.
        The description omits it when null.
      '';
    };

    extraVars = lib.mkOption {
      type = lib.types.attrsOf lib.types.str;
      default = { };
      example = {
        HTTPS_PROXY = "http://proxy.internal:3128";
      };
      description = ''
        Extra non-secret variables every launcher receives, as plain data.
        A name that is a spindrift setting is refused, so that Projects are
        configured through their Consumer flakes and never the environment.
        So is a name the launcher reserves for itself (`PATH`, `HOME`, `USER`,
        `XDG_RUNTIME_DIR`, `TMPDIR`, `LANG`, `GIT_CONFIG_GLOBAL`,
        `GIT_CONFIG_NOSYSTEM`), and an empty name or one containing `=`.
        Every refused name is reported at once.
        Only the settings spindrift itself registers are refused: a Connector's
        own settings, registered per Consumer, are not seen here.
        The description always carries them, `{}` when none.
      '';
      apply =
        vars:
        let
          names = lib.attrNames vars;
          list = ns: lib.concatMapStringsSep ", " (n: "extraVars.${n}") ns;
          settings = lib.filter (n: lib.elem n spindriftSettingNames) names;
          fixed = lib.filter (n: lib.elem n launcherBaseVars) names;
          malformed = lib.filter (n: n == "" || lib.hasInfix "=" n) names;
          problems =
            lib.optional (settings != [ ])
              "${list settings}: a spindrift setting, which a Project is configured through, not the environment (set the Consumer's setting in its Consumer flake)"
            ++ lib.optional (fixed != [ ]) "${list fixed}: a variable the launcher always sets itself"
            ++ lib.optional (
              malformed != [ ]
            ) "${list malformed}: not a valid environment variable name (empty, or containing `=`)";
        in
        if problems == [ ] then
          vars
        else
          throw "extraVars is refused: ${lib.concatStringsSep "; " problems}. Ways through: rename or remove the name from `extraVars`.";
    };

    revision = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = ''
        The Configuration flake's own revision. Pass `self.rev or null`: a
        dirty tree has no revision, and the description then omits it.
      '';
    };

    projects = lib.mkOption {
      type = lib.types.attrsOf (
        lib.types.submodule {
          options = {
            flake = lib.mkOption {
              type = flakeInput;
              description = "The Consumer flake input. Its `rev` is the Project's Pin.";
            };
            driver = lib.mkOption {
              type = lib.types.nullOr lib.types.nonEmptyStr;
              default = null;
              description = ''
                Which Driver the Project runs: one the Consumer flake declares.
                Null runs the Consumer flake's default Driver.
              '';
            };
            runtime = lib.mkOption {
              type = lib.types.nullOr (lib.types.enum spindriftRuntimes);
              default = null;
              description = ''
                Which Runtime the Project's Boxes run on, replacing the host's `runtime`.
                Null uses the host's.
              '';
            };
            secretsFile = lib.mkOption {
              type = lib.types.nullOr secretsFilePath;
              default = null;
              example = "/run/secrets/demo.env";
              description = ''
                An absolute path, outside the Nix store, to this Project's own
                Secrets file: credential values as plain data, offered to this
                Project only. The build never reads it. The description omits
                it when null.
              '';
            };
            weight = lib.mkOption {
              type = lib.types.ints.positive;
              default = 1;
              description = ''
                The Project's relative claim on the Pool: a Project with twice
                the Weight is owed twice the share of Slots.
              '';
            };
            cap = lib.mkOption {
              type = lib.types.nullOr lib.types.ints.positive;
              default = null;
              description = ''
                The most Children the Project may have running at once, however
                free the Pool is. Null means no Cap.
              '';
            };
            modelAccount = lib.mkOption {
              type = lib.types.nullOr lib.types.nonEmptyStr;
              default = null;
              example = "team-b";
              description = ''
                A label naming the Model account the Project draws on, not a
                credential. Null means the host's one Model account.
              '';
            };
            probe.idleCeiling = lib.mkOption {
              type = lib.types.nullOr lib.types.ints.positive;
              default = null;
              description = ''
                The ceiling, in seconds, the probe interval grows to while this
                Project stays idle. It may only lengthen the host's
                `probe.idleCeiling`; null uses the host's.
              '';
            };
            awakeWindow = lib.mkOption {
              type = lib.types.listOf span;
              default = [ ];
              description = ''
                The spans of the week in which Katabatic acts for this Project,
                inside the host's `awakeWindow`. Empty means no narrowing of
                the host's. Needs the host's `timeZone`.
              '';
            };
            enabled = lib.mkOption {
              type = lib.types.bool;
              default = true;
              description = ''
                Whether the Project is evaluated, built and checked. A disabled
                Project's Consumer flake is never read; the description lists it
                by name as disabled.
              '';
            };
          };
        }
      );
      default = { };
      description = "The Projects, by name; the name is the Project's identity.";
    };
  };
}
