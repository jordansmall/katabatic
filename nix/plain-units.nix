# Service files for an operator who installs by hand, without home-manager.
{
  pkgs,
  nixpkgs,
  home-manager,
  self,
}:
let
  inherit (pkgs) lib;

  # The one source is the module itself: it is rendered with a sentinel State
  # root, which is then swapped for the XDG default in systemd's `%h` spelling.
  # The sentinel holds nothing the module escapes, so it reaches the file as-is.
  sentinel = "/katabatic-plain-state-root";

  # Only evaluated, never built, so the attributes of both supervisors exist for
  # either platform: the module sets each only on its own.
  moduleOn =
    system: extra:
    (home-manager.lib.homeManagerConfiguration {
      pkgs = nixpkgs.legacyPackages.${system};
      modules = [
        self.homeModules.default
        {
          home = {
            username = "operator";
            homeDirectory = "/home/operator";
            stateVersion = "25.11";
          };
          services.katabatic = {
            enable = true;
            stateRoot = sentinel;
          };
        }
        extra
      ];
    }).config;

  # home-manager's own rendering (modules/systemd.nix), which it does not export.
  toSystemdIni = lib.generators.toINI {
    listsAsDuplicateKeys = true;
    mkKeyValue =
      key: value:
      let
        value' = if lib.isBool value then (if value then "true" else "false") else toString value;
      in
      "${key}=${value'}";
  };
  withoutEmpty =
    unit:
    lib.filterAttrs (_: section: section != { }) (
      lib.mapAttrs (_: lib.filterAttrs (_: value: value != null && value != [ ])) unit
    );

  # The launchd agent keeps home-manager's Label, so it is the same job as the
  # module's and `launchctl kickstart` names it alike.
  agent =
    (moduleOn "aarch64-darwin" { home.homeDirectory = lib.mkForce "/Users/operator"; })
    .launchd.agents.katabatic.config;
  moduleArgs = agent.ProgramArguments;
in
{
  systemdUnit = pkgs.writeText "katabatic.service" (
    lib.replaceStrings [ sentinel ] [ "%h/.local/state/katabatic" ] (
      toSystemdIni (withoutEmpty (moduleOn "x86_64-linux" { }).systemd.user.services.katabatic)
    )
  );

  launchdAgent = pkgs.writeText "${agent.Label}.plist" (
    lib.generators.toPlist { escape = true; } (
      assert lib.last moduleArgs == sentinel;
      agent
      // {
        # The module's arguments as home-manager installs them, less its
        # certificate wrapper: that is home-manager's, and a plain file cannot
        # name a store path that stays alive. launchd expands no `$HOME`, so
        # the shell does; the State root still reaches Katabatic as an argument.
        ProgramArguments = [
          "/bin/sh"
          "-c"
          "/bin/wait4path /nix/store && exec ${lib.escapeShellArgs (lib.init moduleArgs)} \"$HOME/.local/state/katabatic\""
        ];
      }
    )
  );
}
