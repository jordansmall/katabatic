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
      pool,
      runtime,
      revision ? null,
    }:
    {
      packages.${system}.default = katabatic.lib.mkConfiguration {
        inherit
          system
          pool
          runtime
          revision
          ;
        projects = builtins.mapAttrs (_: flake: { inherit flake; }) projects;
      };
    };
}
