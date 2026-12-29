# Consumer flakes for the checks: ordinary flake-parts flakes written with
# spindrift's flake module, shaped like a locked flake input (a `rev`, an
# `outPath`, `_type = "flake"`) because that is how a Configuration flake
# receives a Project.
{
  nixpkgs,
  flake-parts,
  spindrift,
}:
{
  mkConsumer =
    {
      rev,
      perSystem,
      outPath ? ./fixtures/consumer,
      # Connectors registered as data (`spindrift.connectorData`).
      connectorData ? [ ],
    }:
    let
      # A fixed point: the Consumer's own `self` is the flake it evaluates to,
      # so the module reads `self.rev` the way a locked input would answer.
      consumer =
        (flake-parts.lib.mkFlake
          {
            inputs = {
              self = consumer;
              inherit nixpkgs flake-parts spindrift;
            };
          }
          {
            systems = [
              "aarch64-linux"
              "x86_64-linux"
              "aarch64-darwin"
              "x86_64-darwin"
            ];
            imports = [ spindrift.flakeModules.default ];
            inherit perSystem;
            spindrift.connectorData = connectorData;
          }
        )
        // {
          inherit rev outPath;
          shortRev = builtins.substring 0 7 rev;
          _type = "flake";
        };
    in
    consumer;

  # A minimal Configuration flake: its outputs are what an operator builds.
  # `projects` maps each Project's name to the Consumer flake it takes as an
  # input.
  mkConfigurationFlake =
    {
      katabatic,
      system,
      projects,
      # Entry options beyond `flake`, by Project name (e.g. `driver`).
      projectEntries ? { },
      # Projects the Configuration declares with `enabled = false`.
      disabledProjects ? { },
      pool,
      runtime,
      revision ? null,
      git ? {
        name = "Test Operator";
        email = "operator@example.invalid";
      },
      # The timing and limit groups (`probe`, `backingOff`, ...) the Configuration
      # sets beyond the required ones; the required ones cannot be replaced.
      hostSettings ? { },
    }:
    assert
      builtins.all (n: !(projects ? ${n})) (builtins.attrNames disabledProjects)
      || throw "a Project is both enabled and disabled";
    assert builtins.all (
      n:
      !builtins.elem n [
        "system"
        "pool"
        "runtime"
        "projects"
        "revision"
        "git"
      ]
    ) (builtins.attrNames hostSettings);
    {
      packages.${system}.default = katabatic.lib.mkConfiguration (
        {
          inherit
            system
            pool
            runtime
            revision
            git
            ;
          projects =
            builtins.mapAttrs (name: flake: { inherit flake; } // (projectEntries.${name} or { })) projects
            // builtins.mapAttrs (
              name: flake:
              {
                inherit flake;
                enabled = false;
              }
              // (projectEntries.${name} or { })
            ) disabledProjects;
        }
        // hostSettings
      );
    };
}
