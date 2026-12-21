# The Configuration's options, declared once so a NixOS or home-manager
# wrapper can import this module and reuse them.
{ lib, ... }:
let
  # A flake input as it arrives locked: an attrset with a store path. The
  # builder reads `rev` and the outputs itself.
  flakeInput = lib.mkOptionType {
    name = "flake";
    description = "a flake input (an attribute set with an outPath and a rev, the Pin)";
    check = x: builtins.isAttrs x && x ? outPath;
  };
in
{
  options = {
    pool.size = lib.mkOption {
      type = lib.types.ints.positive;
      description = "How many Boxes the pool runs at once.";
    };

    runtime = lib.mkOption {
      type = lib.types.enum [ "bwrap" ];
      description = "The Box runtime every Project's harness is built for.";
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
          options.flake = lib.mkOption {
            type = flakeInput;
            description = "The Consumer flake input. Its `rev` is the Project's Pin.";
          };
        }
      );
      default = { };
      description = "The Projects, by name; the name is the Project's identity.";
    };
  };
}
