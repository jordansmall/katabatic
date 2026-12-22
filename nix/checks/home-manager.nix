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

  # `lines` are matched whole (grep -x); `forbidden` are extended regexes that
  # must match no line. Each failure names the property that broke.
  unitCheck =
    {
      name,
      config,
      lines,
      forbidden ? [ ],
    }:
    pkgs.runCommand "home-manager-${name}" { } ''
      unit=${unitOf config}
      status=0
      ${pkgs.lib.concatMapStrings (line: ''
        grep -qxF -- ${pkgs.lib.escapeShellArg line} "$unit" \
          || { echo "FAIL ${name}: missing line: "${pkgs.lib.escapeShellArg line}; status=1; }
      '') lines}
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

  # Properties of every unit, whatever the State root.
  always = [
    "^User="
    "^Type=notify"
    "^Environment="
    "^ExecStart=\"?/nix/store"
  ];

  execLine = root: ''ExecStart="${root}/applied/bin/katabatic" run --state-root "${root}"'';
in
{
  home-manager-default-state-root = unitCheck {
    name = "default-state-root";
    config = { };
    lines = [
      (execLine "/home/operator/.local/state/katabatic")
      "WantedBy=default.target"
    ];
    forbidden = always;
  };

  home-manager-xdg-state-home = unitCheck {
    name = "xdg-state-home";
    config.xdg.stateHome = "/data/state";
    lines = [ (execLine "/data/state/katabatic") ];
    forbidden = always;
  };

  home-manager-state-root-with-space = unitCheck {
    name = "state-root-with-space";
    config.services.katabatic.stateRoot = "/srv/katabatic trial";
    lines = [ (execLine "/srv/katabatic trial") ];
    forbidden = always;
  };
}
