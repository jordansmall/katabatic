# Forces the packages, dev shells, formatter and apps of the systems the runners
# cannot build. Checks are left out because the x86_64-linux `nix flake check`
# step already builds them.
flake:
let
  drvPath = d: builtins.unsafeDiscardStringContext d.drvPath;
  drvPaths = builtins.mapAttrs (_: drvPath);
in
builtins.listToAttrs (
  map
    (system: {
      name = system;
      value = {
        packages = drvPaths flake.packages.${system};
        devShells = drvPaths flake.devShells.${system};
        formatter = drvPath flake.formatter.${system};
        apps = builtins.mapAttrs (
          _: app:
          assert app.type == "app";
          builtins.unsafeDiscardStringContext app.program
        ) flake.apps.${system};
      };
    })
    [
      "aarch64-darwin"
      "aarch64-linux"
    ]
)
