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

  # Only evaluated, never built, so the systemd attributes exist for a darwin
  # `pkgs` too: the module sets them only on Linux.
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
in
{
  systemdUnit = pkgs.writeText "katabatic.service" (
    lib.replaceStrings [ sentinel ] [ "%h/.local/state/katabatic" ] (
      toSystemdIni (withoutEmpty (moduleOn "x86_64-linux" { }).systemd.user.services.katabatic)
    )
  );
}
