# Runs Katabatic as a systemd user unit. The unit goes through the Applied-build
# link under the State root, so this module names no Katabatic package and no
# build of a Configuration flake: switching home-manager never Applies anything.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.katabatic;

  # systemd expands `%` specifiers even inside double quotes.
  quote = path: ''"${lib.replaceStrings [ "%" ] [ "%%" ] path}"'';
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
        absolute path.
      '';
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion = lib.hasPrefix "/" cfg.stateRoot;
        message = "services.katabatic.stateRoot must be an absolute path, not `${cfg.stateRoot}`.";
      }
    ];

    systemd.user.services.katabatic = lib.mkIf pkgs.stdenv.hostPlatform.isLinux {
      Unit.Description = "Katabatic";
      Service.ExecStart = "${quote "${cfg.stateRoot}/applied/bin/katabatic"} run --state-root ${quote cfg.stateRoot}";
      Install.WantedBy = [ "default.target" ];
    };
  };
}
