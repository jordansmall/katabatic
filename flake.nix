{
  description = "Katabatic — schedules work across several spindrift Consumers on one host";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    flake-parts.url = "github:hercules-ci/flake-parts";
    spindrift.url = "github:jordansmall/spindrift";
    home-manager = {
      url = "github:nix-community/home-manager";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    inputs@{
      self,
      flake-parts,
      spindrift,
      ...
    }:
    let
      # Only what the crate compiles from, so edits to docs or Nix do not
      # rebuild the program.
      crate = inputs.nixpkgs.lib.fileset.toSource {
        root = ./.;
        fileset = inputs.nixpkgs.lib.fileset.unions [
          ./Cargo.toml
          ./Cargo.lock
          ./build.rs
          ./src
          # The Dashboard's tests read it with `include_str!`.
          ./nix/configuration/looks.json
          # The app's Node wording test (dashboard-app-wording) reads it from the crate sources.
          ./tests/fixtures/durations.json
          # The app's decoder tests read the golden fixtures the API's Rust tests write.
          ./tests/fixtures/dashboard-api
        ];
      };

      # One list for both the Box image and the ci shell: a function of pkgs
      # because the image re-instantiates nixpkgs for Linux.
      toolchain = p: [
        p.cargo
        p.rustc
        p.clippy
        p.rustfmt
        p.typescript
        p.esbuild
        p.nodejs
        p.gzip
      ];
    in
    flake-parts.lib.mkFlake { inherit inputs; } {
      flake = {
        homeModules.default = inputs.nixpkgs.lib.modules.importApply ./nix/home-manager {
          inherit (inputs) nixpkgs;
        };

        templates.default = {
          path = ./nix/template;
          description = "A Configuration flake: the Projects Katabatic runs, and the Pool that runs them";
        };

        lib.mkConfiguration = import ./nix/configuration {
          inherit (inputs) nixpkgs spindrift;
          inherit crate;
        };
      };

      systems = [
        "aarch64-darwin"
        "aarch64-linux"
        "x86_64-linux"
      ];

      imports = [ spindrift.flakeModules.default ];

      perSystem =
        {
          config,
          pkgs,
          system,
          ...
        }:
        let
          preact = import ./nix/configuration/preact.nix { inherit pkgs; };
        in
        {
          checks = pkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux (
            import ./nix/checks {
              inherit
                self
                pkgs
                system
                spindrift
                crate
                ;
              inherit (inputs) nixpkgs home-manager;
              fixtures = import ./nix/checks/fixtures.nix { inherit (inputs) nixpkgs flake-parts spindrift; };
            }
          );

          # Not `packages`, so `nix flake check` neither evaluates nor builds it.
          legacyPackages = pkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
            browser-driver =
              let
                environment = import ./nix/checks/browser/environment.nix { inherit pkgs; };
              in
              pkgs.writeShellApplication {
                name = "browser-driver";
                runtimeEnv = environment.variables;
                text = ''exec ${environment.python}/bin/python3 "$@"'';
              };
          };

          packages =
            let
              plain = import ./nix/plain-units.nix {
                inherit pkgs self;
                inherit (inputs) nixpkgs home-manager;
              };
            in
            {
              inherit preact;
              katabatic = import ./nix/configuration/package.nix { inherit pkgs crate; };
              katabatic-systemd-unit = plain.systemdUnit;
              katabatic-launchd-agent = plain.launchdAgent;
            };

          # nixfmt-tree walks the tree when given no paths; spindrift's plain
          # nixfmt would read stdin under a bare `nix fmt`.
          formatter = pkgs.lib.mkForce pkgs.nixfmt-tree;

          spindrift = {
            forge.repoSlug = "jordansmall/katabatic";
            git.merge.policy = "immediate";
            # Baked into settings, so harness.env cannot raise it.
            dispatch.maxParallel = 8;
            infra = {
              runtime = "bwrap";
              image.packages = toolchain;
              # The Box enters `ci`, not `default`: `default` carries the
              # spindrift CLI, which a Box would have to build before starting.
              devShell.name = "ci";
              # Entering a devShell in the Box realises this flake's inputs and
              # the shell derivation, which a read-only store refuses.
              nix.storeWritable = true;
              # spindrift's 5g default OOM-killed #730's Box during
              # `nix flake check`; spindrift's own dogfood leaves it unset on
              # native Linux, where no fixed-RAM VM needs protecting.
              limits.memory = "";
            };

            agents.drivers.claude = {
              # A full `nix flake check` runs 8-10 minutes, past claude's own
              # 10-minute Bash maximum.
              bashTimeoutMs = 1800000;
              models = {
                default = "claude-opus-5-5";
                effort = "high";
                roster = (spindrift.lib.rosterLib { inherit (pkgs) lib; }).defaultRoster {
                  models = {
                    reviewer = "claude-opus-5-5";
                    worker = "claude-sonnet-5-5";
                  };
                };
              };
            };
          };

          devShells.ci = pkgs.mkShell {
            packages = toolchain pkgs ++ [
              pkgs.pkg-config
              pkgs.sqlite
            ];
            # The producer-written report fixture the tests decode lives in the pinned source.
            KATABATIC_SPINDRIFT_SRC = "${spindrift}";
            KATABATIC_PREACT = "${preact}";
          };

          devShells.default = pkgs.mkShell {
            inputsFrom = [ config.devShells.ci ];
            # inputsFrom does not carry plain environment attributes.
            KATABATIC_SPINDRIFT_SRC = "${spindrift}";
            KATABATIC_PREACT = "${preact}";
            packages = [
              config.packages.spindrift
              pkgs.rust-analyzer
            ]
            # The launcher runs these two from PATH rather than pinning them.
            ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [
              pkgs.bubblewrap
              pkgs.passt
            ];
          };
        };
    };
}
