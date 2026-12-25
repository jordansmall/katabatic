# Runs Katabatic as a systemd user unit on Linux and a launchd user agent on
# macOS. Both go through the Applied-build link under the State root, so this
# module names no Katabatic package and no build of a Configuration flake:
# switching home-manager never Applies anything.
# The Dashboard, if asked for, is a second service of its own through the same link.
{ nixpkgs }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.katabatic;
  # Katabatic's own nixpkgs, not the operator's `pkgs`.
  pinned = nixpkgs.legacyPackages.${pkgs.stdenv.hostPlatform.system};

  # systemd expands `%` specifiers even inside double quotes, and in Condition values.
  escapeSpecifiers = lib.replaceStrings [ "%" ] [ "%%" ];
  quote = path: ''"${escapeSpecifiers path}"'';
in
{
  options.services.katabatic = {
    enable = lib.mkEnableOption "Katabatic, which schedules work across several spindrift Consumers on one host";

    stateRoot = lib.mkOption {
      type = lib.types.str;
      default = "${config.xdg.stateHome}/katabatic";
      defaultText = lib.literalExpression ''"''${config.xdg.stateHome}/katabatic"'';
      example = "/srv/katabatic";
      description = ''
        The State root: where Katabatic keeps its state and the Applied-build
        link. It is always passed to the program explicitly. It must be an
        absolute path without `"`, `\`, `$` or a line break, which systemd
        would read in `ExecStart`; the rule applies on macOS too.

        The module puts no Katabatic program on the search path. Apply a
        build with
        `<build>/bin/katabatic apply <build> --state-root <state root>`, and
        ask for status with
        `<state root>/applied/bin/katabatic status --state-root <state root>`.
      '';
    };

    dashboard.enable = lib.mkEnableOption ''
      the Katabatic Dashboard, a read-only web view of the State root, as a
      service of its own beside Katabatic's. It listens on the Applied build's
      `dashboard.listenAddress` and replaces itself when a new build is
      Applied. It does nothing without `services.katabatic.enable`
    '';
  };

  config = lib.mkIf cfg.enable {
    # So an operator can query the Events database in the State root.
    home.packages = [ pinned.sqlite ];

    assertions = [
      {
        assertion = lib.hasPrefix "/" cfg.stateRoot;
        message = "services.katabatic.stateRoot must be an absolute path, not `${cfg.stateRoot}`.";
      }
      {
        # Rejected rather than escaped: the unescaping cannot be tested without systemd.
        assertion =
          !lib.any (c: lib.hasInfix c cfg.stateRoot) [
            ''"''
            "\\"
            "$"
            "\n"
            "\r"
          ];
        message =
          "services.katabatic.stateRoot must not contain `\"`, `\\`, `$` or a line break,"
          + " which systemd would read in ExecStart: `${cfg.stateRoot}`.";
      }
    ];

    systemd.user.services.katabatic = lib.mkIf pkgs.stdenv.hostPlatform.isLinux {
      Unit = {
        Description = "Katabatic";
        # A failed condition skips the start without failing the unit, so no restart loop before the first Apply.
        ConditionPathExists = escapeSpecifiers "${cfg.stateRoot}/applied";
      };
      Service = {
        ExecStart = "${quote "${cfg.stateRoot}/applied/bin/katabatic"} run --state-root ${quote cfg.stateRoot}";
        Restart = "on-failure";
        # A stop must reach the Katabatic process alone, never its Children.
        KillMode = "process";
        # systemd's default stop limit is 90s, then SIGKILL; a drain has none.
        TimeoutStopSec = "infinity";
      };
      Install.WantedBy = [ "default.target" ];
    };

    systemd.user.services.katabatic-dashboard =
      lib.mkIf (cfg.dashboard.enable && pkgs.stdenv.hostPlatform.isLinux)
        {
          Unit = {
            Description = "Katabatic Dashboard";
            # A failed condition skips the start without failing the unit, so no restart loop before the first Apply.
            ConditionPathExists = escapeSpecifiers "${cfg.stateRoot}/applied";
          };
          Service = {
            # No --listen: the address is the Applied build's `dashboard.listenAddress`.
            ExecStart = "${quote "${cfg.stateRoot}/applied/bin/katabatic-dashboard"} --state-root ${quote cfg.stateRoot}";
            Restart = "on-failure";
          };
          Install.WantedBy = [ "default.target" ];
        };

    launchd.agents.katabatic = lib.mkIf pkgs.stdenv.hostPlatform.isDarwin {
      enable = true;
      config = {
        # Restart on failure only: a clean exit (a drain, or no link yet) stays stopped.
        KeepAlive.SuccessfulExit = false;
        # launchd's default is 20s before SIGKILL; zero is infinity, as a drain has no limit.
        ExitTimeOut = 0;
        # launchd otherwise kills the rest of the job's process group when it ends; a stop must reach Katabatic alone.
        AbandonProcessGroup = true;
        # Only the login session at the screen, not an SSH login.
        LimitLoadToSessionType = "Aqua";
        RunAtLoad = true;
        ProgramArguments = [
          "/bin/sh"
          "-c"
          # The State root is argv, never script text, so it needs no quoting. `exec`
          # makes Katabatic the launched process, so launchd's stop signal reaches it
          # and not a shell. A clean exit without the link is not restarted.
          ''[ -e "$1/applied" ] || exit 0; exec "$1/applied/bin/katabatic" run --state-root "$1"''
          "katabatic"
          cfg.stateRoot
        ];
      };
    };

    launchd.agents.katabatic-dashboard =
      lib.mkIf (cfg.dashboard.enable && pkgs.stdenv.hostPlatform.isDarwin)
        {
          enable = true;
          config = {
            # Restart on failure only: a clean exit without the link stays stopped.
            KeepAlive.SuccessfulExit = false;
            LimitLoadToSessionType = "Aqua";
            RunAtLoad = true;
            ProgramArguments = [
              "/bin/sh"
              "-c"
              # As Katabatic's, without the link nothing runs and nothing restarts.
              ''[ -e "$1/applied" ] || exit 0; exec "$1/applied/bin/katabatic-dashboard" --state-root "$1"''
              "katabatic-dashboard"
              cfg.stateRoot
            ];
          };
        };
  };
}
