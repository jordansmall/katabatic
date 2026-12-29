{
  description = "A Katabatic Configuration flake";

  inputs.katabatic.url = "github:jordansmall/katabatic";

  outputs =
    { katabatic, ... }@inputs:
    {
      packages.x86_64-linux.default = katabatic.lib.mkConfiguration {
        system = "x86_64-linux";
        pool.size = null;
        # bwrap runs on Linux; on macOS use podman, docker or rancher, with a Linux Nix builder. Host prerequisites: https://github.com/jordansmall/katabatic/blob/main/docs/host-prerequisites.md
        runtime = "bwrap";
        git = {
          name = null;
          email = null;
        };
        projects.my-project.flake = inputs.my-project;
      };
    };
}
