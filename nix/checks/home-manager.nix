# The home-manager module's systemd user unit, built from real home-manager
# configurations. None is given a Configuration flake build or a Katabatic
# package: the module has to evaluate without either in reach.
{
  self,
  pkgs,
  home-manager,
}:
let
  homeFor =
    extra:
    home-manager.lib.homeManagerConfiguration {
      inherit pkgs;
      modules = [
        self.homeModules.default
        {
          home = {
            username = "operator";
            homeDirectory = "/home/operator";
            stateVersion = "25.11";
          };
          services.katabatic.enable = true;
        }
        extra
      ];
    };

  unitOf = extra: (homeFor extra).config.xdg.configFile."systemd/user/katabatic.service".source;

  # Each `once` key must appear on exactly one line of its own section, with
  # exactly that value, so a second conflicting line fails too. systemd ignores
  # a key in the wrong section, so matching it anywhere would pass a unit that
  # does not stop as intended. `forbidden` are extended regexes that must match
  # no line. Each failure names the property that broke.
  unitCheck =
    {
      name,
      config,
      root,
      unitRoot ? root,
    }:
    pkgs.runCommand "home-manager-${name}" { } ''
      unit=${unitOf config}
      status=0
      section=$(mktemp)
      ${pkgs.lib.concatStrings (
        pkgs.lib.mapAttrsToList (
          sectionName: keys:
          ''
            awk -v header=${pkgs.lib.escapeShellArg "[${sectionName}]"} \
              '/^\[/ { inside = ($0 == header); next } inside' "$unit" > "$section"
          ''
          + pkgs.lib.concatStrings (
            pkgs.lib.mapAttrsToList (key: value: ''
              if [ "$(grep -c -- ${pkgs.lib.escapeShellArg "^${key}="} "$section")" -ne 1 ]; then
                echo "FAIL ${name}: [${sectionName}] ${key} must appear exactly once"; status=1
              elif ! grep -qxF -- ${pkgs.lib.escapeShellArg "${key}=${value}"} "$section"; then
                echo "FAIL ${name}: [${sectionName}] ${key} must be "${pkgs.lib.escapeShellArg value}; status=1
              fi
            '') keys
          )
        ) (once unitRoot)
      )}
      ${pkgs.lib.concatMapStrings (re: ''
        if grep -qE -- ${pkgs.lib.escapeShellArg re} "$unit"; then
          echo "FAIL ${name}: forbidden pattern present: "${pkgs.lib.escapeShellArg re}; status=1
        fi
      '') forbidden}
      if [ "$status" -ne 0 ]; then
        echo "--- $unit"; cat "$unit"; exit 1
      fi
      touch $out
    '';

  # Properties of every unit, with the State root as it appears in the unit.
  once = root: {
    Unit.ConditionPathExists = "${root}/applied";
    Service = {
      ExecStart = ''"${root}/applied/bin/katabatic" run --state-root "${root}"'';
      Restart = "on-failure";
      KillMode = "process";
      TimeoutStopSec = "infinity";
    };
    Install.WantedBy = "default.target";
  };

  forbidden = [
    "^User="
    "^ExecStop"
    "^TimeoutSec="
    "^Type=notify" # the program sends no readiness notification
    "^Environment=" # the program reads nothing the supervisor sets
    "^ExecStart=\"?/nix/store"
  ];
in
{
  home-manager-default-state-root = unitCheck {
    name = "default-state-root";
    config = { };
    root = "/home/operator/.local/state/katabatic";
  };

  home-manager-xdg-state-home = unitCheck {
    name = "xdg-state-home";
    config.xdg.stateHome = "/data/state";
    root = "/data/state/katabatic";
  };

  home-manager-state-root-with-space = unitCheck {
    name = "state-root-with-space";
    config.services.katabatic.stateRoot = "/srv/katabatic trial";
    root = "/srv/katabatic trial";
  };

  home-manager-state-root-with-percent = unitCheck {
    name = "state-root-with-percent";
    config.services.katabatic.stateRoot = "/srv/kata%nbatic";
    root = "/srv/kata%nbatic";
    # systemd needs `%%` for `%`, in ExecStart and in Condition values.
    unitRoot = "/srv/kata%%nbatic";
  };

  # An accepted root is a build failure, not an eval error, so it names the root.
  home-manager-state-root-rejects-systemd-syntax =
    let
      # home-manager throws on a failed assertion, and tryEval cannot see the
      # message. A valid root evaluates in the other checks, so the throw is
      # the root's.
      rejected =
        root:
        !(builtins.tryEval (builtins.seq (homeFor { services.katabatic.stateRoot = root; }).config true))
        .success;
    in
    pkgs.runCommand "home-manager-state-root-rejects-systemd-syntax" { } ''
      status=0
      ${pkgs.lib.concatMapStrings
        (
          root:
          pkgs.lib.optionalString (!rejected root) ''
            echo "FAIL state-root-rejects-systemd-syntax: accepted "${pkgs.lib.escapeShellArg root}; status=1
          ''
        )
        [
          "/srv/a$HOME"
          "/srv/a\"x"
          "/srv/a\\y"
          "/srv/a\nb"
          "/srv/a\rb"
        ]
      }
      [ "$status" -eq 0 ] || exit 1
      touch $out
    '';
}
