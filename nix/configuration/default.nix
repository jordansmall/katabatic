# The builder behind `katabatic.lib.mkConfiguration`: evaluates the
# Configuration's options, then builds each Project's harness from Katabatic's
# own pinned spindrift (ADR 0001), so no host program comes from a Consumer.
{
  nixpkgs,
  spindrift,
  crate,
  # Given to describe a spindrift one version on without building a copy of it:
  # reading the manifest from a derivation output would force that at eval.
  spindriftVersion ?
    (builtins.fromJSON (builtins.readFile "${spindrift}/.release-please-manifest.json")).".",
}:
{ system, ... }@args:
let
  pkgs = nixpkgs.legacyPackages.${system};
  inherit (pkgs) lib;

  runners = import "${spindrift}/lib/runners/index.nix" { };
  envSchema = import "${spindrift}/lib/env-schema.nix";

  evaluated = lib.evalModules {
    specialArgs = {
      katabaticPkgs = pkgs;
      # Read from the pin so the enum follows spindrift's own list.
      spindriftRuntimes = runners.runtimes;
      spindriftSettingNames = lib.mapAttrsToList (_: k: k.env) envSchema;
    };
    modules = [
      ./options.nix
      { config = removeAttrs args [ "system" ]; }
    ];
  };
  # Forced before any Consumer flake is read, so a bad option or Project name
  # surfaces before an error from inside a Consumer.
  projectNames = builtins.attrNames evaluated.config.projects;
  # Names become directory names in the result, where these would collide or
  # escape `projects/`.
  badName = lib.findFirst (
    n: n == "" || n == "." || n == ".." || lib.hasInfix "/" n
  ) null projectNames;
  # A Project's own idle ceiling only lengthens the host's. A disabled Project
  # is never built, so is not checked.
  idleCeilingTooShort = lib.findFirst (
    n:
    let
      own = evaluated.config.projects.${n}.probe.idleCeiling;
    in
    evaluated.config.projects.${n}.enabled && own != null && own < evaluated.config.probe.idleCeiling
  ) null projectNames;
  # A window is read in the host's one time zone, which has no default: a
  # zone the operator did not choose would shift the window silently. A
  # disabled Project's window is never read, so does not require one.
  hostWindowWithoutZone = evaluated.config.awakeWindow != [ ] && evaluated.config.timeZone == null;
  projectWindowWithoutZone = lib.findFirst (
    n: evaluated.config.projects.${n}.enabled && evaluated.config.projects.${n}.awakeWindow != [ ]
  ) null projectNames;
  isDarwin = pkgs.stdenv.hostPlatform.isDarwin;
  # A Project's own Runtime, else the host's. Read from the options.
  effectiveRuntime =
    n:
    let
      own = evaluated.config.projects.${n}.runtime;
    in
    if own != null then own else evaluated.config.runtime;
  # The Runtimes an enabled Project runs on: its own, else the host's. Read
  # from the options, not the entries, so no Consumer flake is forced.
  usedRuntimes = lib.unique (
    map effectiveRuntime (lib.filter (n: evaluated.config.projects.${n}.enabled) projectNames)
  );
  # `rancher` has no package default (the client must match the Rancher Desktop
  # VM the operator installed), so an enabled Project on it needs the location
  # set. Read from the options only, so no Consumer flake is forced.
  rancherWithoutProgram =
    let
      onRancher = lib.findFirst (n: effectiveRuntime n == "rancher") null (
        lib.filter (n: evaluated.config.projects.${n}.enabled) projectNames
      );
    in
    # The program is read only once a Project runs on rancher.
    if onRancher != null && evaluated.config.runtimes.rancher.program == null then onRancher else null;
  rancherMissing =
    let
      n = rancherWithoutProgram;
    in
    throw "Project '${n}' cannot be built: ${
      if evaluated.config.projects.${n}.runtime != null then
        "projects.${n}.runtime is 'rancher'"
      else
        "its Runtime is 'rancher' (the host's `runtime`, as the Project names none)"
    }, and runtimes.rancher.program is not set. Katabatic has no default nerdctl, because the client must match the Rancher Desktop VM you installed. Ways through: set runtimes.rancher.program to the absolute location of Rancher Desktop's nerdctl (such as /home/<you>/.rd/bin/nerdctl, or /Users/<you>/.rd/bin/nerdctl on a Mac), give the Project another Runtime, or disable the Project.";
  # bubblewrap and passt do not evaluate on Darwin, so a bwrap Runtime is
  # refused before a Consumer flake is read. A disabled Project is never
  # built, so is not checked.
  darwinCheck =
    let
      others = lib.filter (r: r != "bwrap") runners.runtimes;
      hostRuntime = evaluated.config.runtime;
      onBwrap = lib.findFirst (n: evaluated.config.projects.${n}.runtime == "bwrap") null (
        lib.filter (n: evaluated.config.projects.${n}.enabled) projectNames
      );
      onLinuxOnly = "bwrap runs only on Linux and this Configuration is for ${system}";
    in
    if !isDarwin then
      null
    else if hostRuntime == "bwrap" then
      throw "runtime is 'bwrap': ${onLinuxOnly}. Ways through: build this Configuration for a Linux system, or declare another Runtime (${lib.concatStringsSep ", " others}) in `runtime`."
    else if onBwrap != null then
      throw "Project '${onBwrap}' cannot be built: projects.${onBwrap}.runtime is 'bwrap': ${onLinuxOnly}. Ways through: build this Configuration for a Linux system, or disable the Project."
    else
      null;
  config = builtins.seq evaluated.config.pool.size (
    builtins.deepSeq
      [
        # drvPaths, not the packages: a deep walk of a package is not cheap.
        # Reading them is what runs the options' type checks. bwrap's are
        # skipped on Darwin, where they do not evaluate.
        (map (p: if builtins.isString p then p else p.drvPath) (
          [ evaluated.config.nixProgram ]
          ++ lib.optionals (!isDarwin) (
            [ evaluated.config.runtimes.bwrap.program ] ++ evaluated.config.runtimes.bwrap.helperPrograms
          )
        ))
        # On Darwin they are only forced to WHNF, which runs the option's type
        # check without the platform error a drvPath would raise.
        (lib.optionals isDarwin (
          map (p: builtins.seq p null) (
            [ evaluated.config.runtimes.bwrap.program ] ++ evaluated.config.runtimes.bwrap.helperPrograms
          )
        ))
        # Only for a Runtime an enabled Project runs on; bwrap's are above. A null
        # is rancher's unset location, which the throw below reports.
        (map (p: if builtins.isString p then p else p.drvPath) (
          lib.filter (p: p != null) (
            lib.concatMap (
              rt:
              lib.optionals (rt != "bwrap") (
                [ evaluated.config.runtimes.${rt}.program ] ++ evaluated.config.runtimes.${rt}.helperPrograms
              )
            ) usedRuntimes
          )
        ))
        evaluated.config.probe
        evaluated.config.backingOff
        evaluated.config.lateMergeSweep
        evaluated.config.boxBuild
        evaluated.config.runtimeCheck
        evaluated.config.checkInterval
        evaluated.config.logRemoval
        evaluated.config.eventsRemoval
        evaluated.config.childrenRemoval
        evaluated.config.awakeWindow
        evaluated.config.timeZone
        evaluated.config.appliedBuild
        evaluated.config.requests
        evaluated.config.pause
        evaluated.config.child
        evaluated.config.git
        evaluated.config.secretsFile
        evaluated.config.extraVars
        # Only the option, not the entry: a disabled Project's Consumer is never read.
        (map (n: evaluated.config.projects.${n}.runtime) projectNames)
        (map (n: evaluated.config.projects.${n}.secretsFile) projectNames)
        (map (n: evaluated.config.projects.${n}.weight) projectNames)
        (map (n: evaluated.config.projects.${n}.cap) projectNames)
        (map (n: evaluated.config.projects.${n}.modelAccount) projectNames)
        (map (n: evaluated.config.projects.${n}.probe.idleCeiling) projectNames)
        (map (n: evaluated.config.projects.${n}.awakeWindow) projectNames)
      ]
      (
        # A Hold changes at most once per check interval; keeping that no
        # shorter than the probe base interval keeps the bound on events.
        if evaluated.config.checkInterval < evaluated.config.probe.baseInterval then
          throw "checkInterval (${toString evaluated.config.checkInterval}s) is shorter than probe.baseInterval (${toString evaluated.config.probe.baseInterval}s). Raise checkInterval to at least probe.baseInterval, or lower probe.baseInterval."
        else if badName != null then
          throw "projects.${builtins.toJSON badName} is not a usable Project name: it must not be empty, '.', '..', or contain '/'. Rename the entry."
        else if idleCeilingTooShort != null then
          throw "Project '${idleCeilingTooShort}' cannot be built: projects.${idleCeilingTooShort}.probe.idleCeiling (${
            toString evaluated.config.projects.${idleCeilingTooShort}.probe.idleCeiling
          }s) is shorter than the host's probe.idleCeiling (${toString evaluated.config.probe.idleCeiling}s), and a Project's idle ceiling may only lengthen the host's. Ways through: raise projects.${idleCeilingTooShort}.probe.idleCeiling to at least probe.idleCeiling, remove it, or disable the Project."
        else if hostWindowWithoutZone then
          throw "awakeWindow is declared but timeZone is not, so the window would be read in a zone you did not choose. Ways through: set timeZone to a time zone name such as \"Europe/London\", or remove awakeWindow."
        else if evaluated.config.timeZone == null && projectWindowWithoutZone != null then
          throw "Project '${projectWindowWithoutZone}' cannot be built: projects.${projectWindowWithoutZone}.awakeWindow is declared but timeZone is not, so the window would be read in a zone you did not choose. Ways through: set timeZone to a time zone name such as \"Europe/London\", remove projects.${projectWindowWithoutZone}.awakeWindow, or disable the Project."
        else
          builtins.seq darwinCheck (
            if rancherWithoutProgram != null then
              rancherMissing
            else
              builtins.deepSeq projectNames evaluated.config
          )
      )
  );

  katabatic = import ./package.nix { inherit pkgs crate; };

  # spindrift's own scope derivation and tables, so no tracker is special-cased
  # here. mkHarness computes the scope but does not export it, and a name no
  # first-party row owns (a Connector's tracker) has no row, as in mkHarness.
  trackerScope = import "${spindrift}/lib/tracker-scope.nix" { inherit lib; };
  backends = import "${spindrift}/lib/backends/default.nix";
  connectorNames = import "${spindrift}/lib/connector-names.nix";

  issueTrackerOf =
    settings:
    let
      name = settings.ISSUE_TRACKER;
      row = lib.findFirst (r: r.name == name) { } backends;
      scopeKey = row.trackerScopeKnob or "repoSlug";
    in
    {
      inherit name;
      scope = trackerScope.of {
        inherit row;
        mergedDefaults.${scopeKey} = settings.${envSchema.${scopeKey}.env};
      };
      route = settings.ISSUE_ROUTE;
    };

  # A bwrap Box's memory and pids limits are cgroup v2 limits, which need a
  # delegated cgroup. Defaults are always resolved into settings, so only a
  # value other than spindrift's default is the operator asking for one; ""
  # disables the limit.
  requiresCgroupDelegationOf =
    runtime: settings:
    let
      customised =
        key:
        let
          value = settings.${envSchema.${key}.env};
        in
        value != "" && value != envSchema.${key}.default;
    in
    runtime == "bwrap" && (customised "memoryLimit" || customised "pidsLimit");

  # Whether the Code Forge has pull requests, as spindrift's own
  # outboxRelayCapable (not relayCapable: git relays bundles but has none). A
  # name with no first-party row is a Connector forge, which mkHarness has
  # already accepted and gives core's one descriptor, as mkHarness does.
  hasPullRequestsOf =
    settings:
    let
      name = settings.CODE_FORGE;
      row = lib.findFirst (r: r.name == name) (connectorNames.thirdPartyForgeRow name) backends;
    in
    row.outboxRelayCapable or false;

  # The instance a scope is read on (a Jira site, a Forgejo host), from
  # whichever of the row's knobs name a base URL, as written (`raw`) and as
  # compared (`key`). A key is only unique per instance, and github has no such
  # knob.
  trackerInstanceOf =
    settings:
    let
      row = lib.findFirst (r: r.name == settings.ISSUE_TRACKER) { } backends;
      urls = lib.mapAttrsToList (_: k: settings.${k.env} or k.default or "") (
        lib.filterAttrs (n: _: lib.hasSuffix "BaseURL" n) (row.knobs or { })
      );
      trimSlashes =
        s:
        let
          m = builtins.match "(.*[^/])?/*" s;
        in
        lib.optionalString (m != null && m != [ null ]) (lib.head m);
      # Scheme and host fold, the path does not (a Forgejo can sit under
      # `/Git` and `/git`), and a port that is the scheme's default drops.
      normalised =
        url:
        let
          parts = builtins.match "([^:/]*)://([^/]*)(.*)" url;
          scheme = lib.toLower (builtins.elemAt parts 0);
          defaultPort =
            {
              https = ":443";
              http = ":80";
            }
            .${scheme} or "";
          authority = lib.removeSuffix defaultPort (lib.toLower (builtins.elemAt parts 1));
        in
        if parts == null then
          trimSlashes (lib.toLower url)
        else
          "${scheme}://${authority}${trimSlashes (builtins.elemAt parts 2)}";
    in
    {
      raw = lib.concatStringsSep " " urls;
      key = lib.concatStringsSep " " (map normalised urls);
    };

  # A directory holding one program, of a package or at a host location,
  # linked under `name`: the package's own bin/, or the location's directory,
  # would put its other programs (dash's, coreutils') on the launcher's search
  # path, as the program builds it from the description.
  programDir =
    name: pkg:
    pkgs.runCommand "katabatic-program-${lib.strings.sanitizeDerivationName name}" { } ''
      mkdir -p $out/bin
      ln -s ${
        lib.escapeShellArg (if builtins.isString pkg then pkg else lib.getExe pkg)
      } $out/bin/${lib.escapeShellArg name}
    '';
  # Executables, not directories.
  programPath = name: pkg: "${programDir name pkg}/bin/${name}";
  # spindrift runs each Runtime's program by the bare name here (rancher's is
  # `nerdctl`, not `rancher`) and a Box build runs `nix`, whatever
  # the declared packages call their main programs; a helper is reached by
  # its own main program's name.
  runtimeProgramNames = {
    bwrap = "bwrap";
    podman = "podman";
    docker = "docker";
    rancher = "nerdctl";
  };
  # Podman, docker and rancher options are read only for a Project that runs on
  # that Runtime; bwrap's are always checked, by the deepSeq above.
  programsOf =
    runtime:
    let
      declared = config.runtimes.${runtime};
      program = programPath runtimeProgramNames.${runtime} declared.program;
      helpers = map (
        pkg: programPath (if builtins.isString pkg then baseNameOf pkg else pkg.meta.mainProgram) pkg
      ) declared.helperPrograms;
    in
    {
      runtimeProgram = program;
      helperPrograms = helpers;
      programLocations = locationsOf ([ declared.program ] ++ declared.helperPrograms) (
        [ program ] ++ helpers
      );
    };
  nixProgram = programPath "nix" config.nixProgram;
  # The location the operator gave for each program given as one, keyed by the
  # search-path entry it reaches, so status can show where it is. The key is an
  # attribute name, which cannot carry the store path's context; the same path
  # is in the description as a value, which does.
  locationsOf =
    given: paths:
    lib.listToAttrs (
      lib.concatLists (
        lib.zipListsWith (
          g: path:
          lib.optional (builtins.isString g) (lib.nameValuePair (builtins.unsafeDiscardStringContext path) g)
        ) given paths
      )
    );

  # One sentence for every Project failure, so an operator always gets the
  # same ways through without reading Katabatic's source.
  waysThrough = "Ways through: fix the Consumer flake and move its Pin, put the Pin back, or disable the Project.";
  # A Project's Runtime can disagree with its Consumer flake without the flake
  # or the Pin being broken, so the Runtime is the first way through.
  fitWaysThrough = "Ways through: give the Project its own Runtime, change the Consumer flake and move its Pin, or disable the Project.";

  projectOf =
    name: project:
    let
      fail = what: throw "Project '${name}' cannot be built: ${what}";
      # Everything read from the Consumer is forced once, inside one context,
      # so the Project and the ways through are printed exactly once. `or`
      # does not catch a throw from the Consumer's own outputs, so those land
      # in this context too.
      resolved = builtins.seq runtime (
        builtins.addErrorContext "while reading the flake of Project '${name}'. ${waysThrough}" (
          let
            # A `path:` input, a tarball and a dirty git tree have an outPath
            # and no `rev` (a dirty tree has only `dirtyRev`), so the Pin is
            # not a commit. A `rev` that is not a string is no commit either.
            # Forced before anything else is read from the Consumer.
            commit =
              if builtins.isString (project.flake.rev or null) then
                project.flake.rev
              else
                fail "projects.${name}.flake is not a commit: the input is not locked to a commit of the Consumer flake's repository, because it has no rev (for example a path: input, a tarball, or a git tree with uncommitted changes). Commit any work and refer to the repository, for example git+file: for one on the same disk.";
            # A Consumer whose spindrift predates the export is the common way
            # to land here, so every unreadable export says to update it.
            tooOld = what: fail "its spindrift is too old to be managed (${what}); update its spindrift.";
            outputs =
              project.flake.legacyPackages
                or (tooOld "its flake has no legacyPackages output, so it is not a spindrift Consumer or does not export spindriftHarnessArguments");
            perSystem =
              outputs.${system}
                or (tooOld "its flake has no legacyPackages.${system} output, so it does not export spindriftHarnessArguments for ${system}");
            export =
              perSystem.spindriftHarnessArguments
                or (tooOld "its flake does not export spindriftHarnessArguments (legacyPackages.${system}.spindriftHarnessArguments)");
            # Forced with the export: the series check needs it, and spindrift's
            # flake module always publishes it. The shape is checked first:
            # seriesOf throws an opaque list-index error on a malformed string.
            consumerVersion =
              let
                v = export.spindriftVersion or null;
              in
              if !builtins.isString v then
                tooOld "its spindriftHarnessArguments export has no spindriftVersion"
              else if builtins.match "[0-9]+\\.[0-9]+\\.[0-9]+([-+][0-9A-Za-z.+-]*)?" v == null then
                fail "its spindriftHarnessArguments export's spindriftVersion is '${v}', which is not a spindrift version (major.minor.patch)."
              else
                v;
            # spindrift's breaking series: the same minor before 1.0, the same
            # major after (its VERSIONING.md).
            seriesOf =
              v: if lib.versions.major v == "0" then lib.versions.majorMinor v else lib.versions.major v;
            seriesCheck =
              if seriesOf consumerVersion == seriesOf spindriftVersion then
                null
              else if lib.versionOlder consumerVersion spindriftVersion then
                fail "its spindrift ${consumerVersion} is older than Katabatic's ${spindriftVersion} and outside its breaking series, so the Consumer side has to move: update its spindrift to the ${seriesOf spindriftVersion} series."
              else
                fail "its spindrift ${consumerVersion} is newer than Katabatic's ${spindriftVersion} and outside its breaking series, so Katabatic's side has to move: update Katabatic to one whose spindrift is in the ${seriesOf consumerVersion} series.";
            drivers =
              let
                d =
                  export.drivers
                    or (fail "its spindriftHarnessArguments export has no drivers, so there is no driver to build the harness from.");
              in
              if builtins.isAttrs d then
                d
              else
                fail "its spindriftHarnessArguments export's drivers is not an attribute set, so there is no driver to build the harness from.";
            # Names only: reading a Driver's value would force its arguments.
            declared = builtins.attrNames drivers;
            driver =
              if project.driver != null then
                if builtins.elem project.driver declared then
                  project.driver
                else
                  fail "projects.${name}.driver names '${project.driver}', which its flake does not declare in drivers. Declared drivers: ${
                    lib.concatMapStringsSep ", " (d: "'${d}'") declared
                  }."
              else
                export.defaultDriver
                  or (fail "its spindriftHarnessArguments export has no defaultDriver, so there is no driver to build the harness from.");
            args =
              drivers.${driver}
                or (fail "its spindriftHarnessArguments export has no driver '${driver}' in drivers.");
            # Checked against the formals of the mkHarness it is handed to, before
            # any argument is dropped: the image knobs are formals too.
            unknownSettings = builtins.filter (
              k: !(builtins.hasAttr k (builtins.functionArgs spindrift.lib.mkHarness))
            ) (builtins.attrNames args);
            unknownCheck =
              if unknownSettings == [ ] then
                null
              else
                fail "its spindriftHarnessArguments export sets ${
                  lib.concatMapStringsSep ", " (k: "'${k}' (drivers.${driver}.${k})") unknownSettings
                }, which Katabatic's spindrift ${spindriftVersion} does not know.";
            defaultDriver = export.defaultDriver or null;
            rows = spindrift.lib.credentialNames args;
            mode = args.defaults.networkMode or envSchema.networkMode.default;
            # Katabatic runs no spindrift local backend. `key` is the schema key
            # in the export's defaults, present only when the Consumer sets it.
            refuseLocal =
              role: key: setting:
              if (args.defaults.${key} or envSchema.${key}.default) == "local" then
                fail "its Consumer flake names spindrift's local backend as its ${role} (${setting} = \"local\"), which Katabatic does not run; run spindrift from a checkout instead."
              else
                null;
            # A host file cannot be read in pure evaluation, so any path is
            # refused: its routes may carry an `exec` credential, which
            # the launcher runs on the host.
            routesCheck =
              if ((args.defaults or { }).registryProxyRoutesFile or "") != "" then
                fail "its Consumer flake sets infra.registryProxyRoutesFile, whose routes file can name a credential helper the host would run, and Katabatic runs only its own programs on the host."
              else
                null;
            # git takes the URL as a bare argument with no `--`, so a leading `-` is
            # an option and `ext::` a transport; either runs a Consumer-named command.
            remoteURLCheck =
              let
                url = (args.defaults or { }).codeForgeRemoteURL or "";
              in
              if !builtins.isString url then
                fail "its spindriftHarnessArguments export sets defaults.codeForgeRemoteURL (forge.remoteURL) to a value that is not a string, so it cannot be checked."
              else if lib.hasPrefix "-" url || lib.hasPrefix "ext::" url then
                fail "its Consumer flake sets forge.remoteURL to a value git would read as an option or a command transport, which would make the host run a program the Consumer named, and Katabatic runs only its own programs on the host."
              else
                null;
            # The launcher runs `git fetch origin <branch>` with no `--`, so a
            # leading `-` is an option that runs a Consumer-named command.
            baseBranchCheck =
              let
                branch = (args.defaults or { }).baseBranch or "";
              in
              if !builtins.isString branch then
                fail "its spindriftHarnessArguments export sets defaults.baseBranch (git.baseBranch) to a value that is not a string, so it cannot be checked."
              else if lib.hasPrefix "-" branch then
                fail "its Consumer flake sets git.baseBranch to a value git would read as an option, which would make the host run a program the Consumer named, and Katabatic runs only its own programs on the host."
              else
                null;
            # Under oci this names an image for the host's podman. Katabatic sets
            # `builderFallback = false`, so the launcher never starts it, but a
            # setting is never silently ignored. bwrap does not honour it, so
            # there it is listed in `ignoredSettings` instead.
            builderImageCheck =
              if (args.nixBuilderImage or null) != null && (runners.forRuntime runtime).name == "oci" then
                fail "its Consumer flake sets nixBuilderImage, a builder image the Consumer named for the host's podman, which Katabatic does not run, and Katabatic runs only its own programs on the host."
              else
                null;
            refusals = builtins.seq (refuseLocal "Issue Tracker" "issueTracker" "issues.tracker") (
              builtins.seq (refuseLocal "Code Forge" "codeForge" "forge.backend") (
                builtins.seq routesCheck (
                  builtins.seq remoteURLCheck (builtins.seq baseBranchCheck builderImageCheck)
                )
              )
            );
          in
          builtins.seq commit (
            builtins.seq seriesCheck (
              builtins.seq unknownCheck (
                builtins.seq refusals (
                  if !builtins.isString mode then
                    fail "its spindriftHarnessArguments export sets defaults.networkMode to a value that is not a string, so its Runtime's network modes cannot be checked."
                  else
                    builtins.seq args (
                      builtins.deepSeq rows {
                        inherit
                          commit
                          consumerVersion
                          driver
                          defaultDriver
                          args
                          rows
                          mode
                          ;
                      }
                    )
                )
              )
            )
          )
        )
      );
      inherit (resolved) driver;
      # Forced before the Consumer is read, so a mistyped entry is reported as such.
      runtime = if project.runtime != null then project.runtime else config.runtime;
      # The export's own nixpkgs is the Consumer's, for its Box; the host
      # programs must come from Katabatic's. The image knobs are dropped before
      # mkHarness: under oci a set `nixBuilderImage` has already failed the build
      # (in `refusals`); under bwrap it is only listed in `ignoredSettings`, and
      # is dropped here with the null one. `imageAttrName` names the Box image,
      # not a host program.
      built = spindrift.lib.mkHarness (
        removeAttrs resolved.args [
          "nixBuilderImage"
          "imageAttrName"
        ]
        // {
          hostNixpkgs = nixpkgs;
          inherit runtime;
          revision = resolved.commit;
          builderFallback = false;
        }
      );
      family = runners.forRuntime runtime;
      # What the Runtime's runner family ignores is spindrift's declaration,
      # read here, not listed by Katabatic. A setting is set when its raw
      # driver argument is non-null: the flake module omits null structural
      # arguments, and a `defaults.<key>` is an env knob another family owns.
      unhonoured = spindrift.lib.unhonouredSettings.${family.name};
      unhonouredSet = builtins.filter (
        s: lib.attrByPath (lib.splitString "." s) null resolved.args != null
      ) unhonoured.settings;
      # An ignored setting is only listed (`ignoredSettings`); a network mode
      # the Runtime does not take or honour fails the build. Thrown outside the
      # read's context, so `waysThrough` does not stack on `fitWaysThrough`.
      fit =
        let
          inherit (resolved) mode;
          unfit =
            what:
            throw "Project '${name}' cannot be built: its Consumer flake sets ${what}, which its Runtime '${runtime}' does not honour (spindrift's runner family ${family.name} ignores it). ${fitWaysThrough}";
        in
        if !builtins.elem mode family.networkModes then
          throw "Project '${name}' cannot be built: its Consumer flake sets NETWORK_MODE=${mode}, which is invalid under its Runtime '${runtime}' (${runners.unsupportedNetworkModeMessage family mode}). ${fitWaysThrough}"
        else if builtins.elem mode (unhonoured.networkModes.${runtime} or [ ]) then
          unfit "NETWORK_MODE=${mode}"
        else
          null;
      # Forced here, not left lazy, so a Consumer whose harness cannot be
      # evaluated fails with the Project named rather than at first use. The
      # read is forced first so a read failure never gets both contexts.
      harness = builtins.seq resolved (
        builtins.seq fit (
          builtins.addErrorContext "while building the harness of Project '${name}'. ${waysThrough}" (
            builtins.deepSeq (map (d: d.drvPath) ([ built.spindrift ] ++ lib.attrValues built.boxRecipes)) built
          )
        )
      );
      # The harness's own resolved run input, so nothing here re-derives a
      # setting. Secret-marked knobs are withheld: description.json is world-readable.
      # The document's context is discarded: it names the Box recipes' store
      # paths, which a description must not depend on.
      secretEnvs = lib.mapAttrsToList (_: k: k.env) (lib.filterAttrs (_: k: k.secret or false) envSchema);
      settings =
        lib.filterAttrs (env: _: !(lib.elem env secretEnvs))
          (builtins.fromJSON (builtins.unsafeDiscardStringContext harness.internals.runInputDocument))
          .settings;
      # Named by export path (`extraClosures`, `defaults.<key>`). The host
      # owns the Runtime, concurrency and the research reservation; Katabatic
      # runs no spindrift Daemon, butler or Security sweep. A key is set when
      # non-null (the export omits null ones; a hand-written one may not). The
      # prefixes also catch later keys named with them. What the Runtime's
      # family ignores is added from `unhonouredSet`.
      ignoredSettings =
        let
          inherit (resolved) args;
          defaults = args.defaults or { };
          # spindrift writes these two for a Driver other than its default, so
          # there they are not the Consumer's setting.
          writtenBySpindrift =
            k:
            resolved.driver != resolved.defaultDriver
            && lib.elem k [
              "daemonApp"
              "daemonSelfApp"
            ];
          hasPrefix = k: lib.any (p: lib.hasPrefix p k);
          notRun =
            k:
            hasPrefix k [
              "butler"
              "security"
            ];
          ignoredKey =
            k:
            defaults.${k} != null
            && !writtenBySpindrift k
            && (
              lib.elem k [
                "maxParallel"
                "maxJobs"
                "researchReservation"
                "continuousDispatch"
              ]
              || hasPrefix k [
                "daemon"
                "butler"
                "security"
              ]
            );
          hostOwned =
            lib.optional ((args.runtime or null) != null) {
              setting = "runtime";
              notRun = false;
            }
            ++ map (k: {
              setting = "defaults.${k}";
              notRun = notRun k;
            }) (lib.filter ignoredKey (builtins.attrNames defaults));
        in
        lib.sortOn (e: e.setting) (
          hostOwned
          ++ map (s: {
            setting = s;
            notRun = false;
          }) (lib.subtractLists (map (e: e.setting) hostOwned) unhonouredSet)
        );
      modelTierKeys = import ./model-tiers.nix;
      # A rule with a `modelPrefix` is needed only when a tier uses it; an
      # unset tier is "" and matches none.
      prefixUsed = prefix: lib.any (key: lib.hasPrefix prefix (settings.${key} or "")) modelTierKeys;
      driverRules = resolved.rows.driver.credentials;
      ruleSplit = lib.partition (rule: !(rule ? modelPrefix) || prefixUsed rule.modelPrefix) driverRules;
      requiredRules = ruleSplit.right;
      gatedRules = ruleSplit.wrong;
      # One rule per required Driver credential (the reader has no field for
      # `modelPrefix`). Only a backend the harness uses as its Issue Tracker
      # or Code Forge needs its credential.
      credentials = lib.unique (
        map (rule: { inherit (rule) anyOf; }) requiredRules
        ++
          lib.concatMap
            (
              key:
              let
                used = settings.${key} or null;
              in
              lib.optional (used != null && resolved.rows.backends ? ${used}) {
                anyOf = [ resolved.rows.backends.${used} ];
              }
            )
            [
              "ISSUE_TRACKER"
              "CODE_FORGE"
            ]
      );
      # A Driver's env files and merges, and the names of its rules no tier
      # uses: spindrift passes each when a Secrets file supplies it, and none
      # may Hold the Project.
      optionalCredentials = lib.unique (
        resolved.rows.driver.envFiles
        ++ resolved.rows.driver.envMerges
        ++ lib.concatMap (rule: rule.anyOf) gatedRules
      );
    in
    {
      inherit
        driver
        runtime
        harness
        settings
        ignoredSettings
        credentials
        optionalCredentials
        ;
      pin = resolved.commit;
      consumerSpindriftVersion = resolved.consumerVersion;
      launcher = "${harness.spindrift}/bin/spindrift";
    };

  # A disabled Project is filtered out before `projectOf`, so its Consumer
  # flake is never forced.
  enabledProjects = lib.filterAttrs (_: p: p.enabled) config.projects;
  disabledNames = builtins.attrNames (lib.filterAttrs (_: p: !p.enabled) config.projects);
  projects = lib.mapAttrs projectOf enabledProjects;

  # Two enabled Projects on one Issue Tracker scope take Issues from the same
  # queue when one's Issue route contains the other's: a route is selectors that
  # must all match, so the one with fewer selectors (none: the whole scope)
  # contains the other. The scope compares without letter case, as GitHub and
  # Jira compare it, and on the tracker's instance (a Jira site, a Forgejo
  # host), since a project key or slug is only unique within one.
  issueRouteCheck =
    let
      issueRoute = import "${spindrift}/lib/issue-route.nix" { inherit lib; };
      tracked = lib.mapAttrs (
        _: p:
        let
          t = issueTrackerOf p.settings;
          instance = trackerInstanceOf p.settings;
        in
        t
        // {
          instance = instance.raw;
          key = "${t.name}\n${instance.key}\n${lib.toLower t.scope}";
          selectors = map (s: "${s.kind}=${s.value}") (issueRoute.pairs t.route);
        }
      ) projects;
      names = builtins.attrNames tracked;
      # Selectors compare exactly, as spindrift's MatchesLabels does
      # (cmd/launcher/internal/forge/route.go): do not fold their case.
      contains = a: b: lib.subtractLists tracked.${b}.selectors tracked.${a}.selectors == [ ];
      describe =
        n:
        let
          r = tracked.${n}.route;
        in
        if r == "" then "no Issue route (the whole scope)" else "Issue route '${r}'";
      clashes = lib.filter (pair: pair != null) (
        lib.concatLists (
          lib.imap0 (
            i: a:
            map (
              b:
              if tracked.${a}.key == tracked.${b}.key && (contains a b || contains b a) then
                {
                  inherit a b;
                  wider = if contains a b then a else b;
                }
              else
                null
            ) (lib.drop (i + 1) names)
          ) names
        )
      );
      sentence =
        {
          a,
          b,
          wider,
        }:
        let
          t = tracked.${a};
          u = tracked.${b};
          scopes = if t.scope == u.scope then "'${t.scope}'" else "'${t.scope}' ('${u.scope}' for '${b}')";
          site = lib.optionalString (t.instance != "") (
            if t.instance == u.instance then
              " at ${t.instance}"
            else
              " at ${t.instance} ('${u.instance}' for '${b}')"
          );
        in
        "Projects '${a}' and '${b}' would take Issues from the same queue: both use Issue Tracker scope ${scopes} on ${t.name}${site}, '${a}' with ${describe a} and '${b}' with ${describe b}, and ${
          if contains a b && contains b a then
            "each route contains the other's"
          else
            "the route of '${wider}' contains the other's"
        }.";
    in
    if clashes == [ ] then
      null
    else
      throw "${
        lib.concatMapStringsSep " " sentence clashes
      } Give each Project an Issue route (issues.route in its Consumer flake) that the other's does not contain, or a different Issue Tracker scope. ${waysThrough}";

  # A store path of its own, not a file under the result: the description
  # names it, and the description cannot name the result it is written into.
  # `toGitINI` quotes and escapes the values, so a name holding `"` or `\`
  # reads back unchanged.
  gitConfig = pkgs.writeText "katabatic-gitconfig" (
    lib.generators.toGitINI { user = { inherit (config.git) name email; }; }
  );

  description = {
    host = {
      pool.size = config.pool.size;
      inherit (config) dashboard;
      gitConfig = "${gitConfig}";
      inherit nixProgram;
      programLocations = locationsOf [ config.nixProgram ] [ nixProgram ];
      # A package contributes its whole bin/, not one program: a vault tool
      # runs its own helpers (rbw's rbw-agent) by bare name. A location is one
      # program, as everywhere else.
      secretCommandPrograms = map (
        entry:
        if builtins.isString entry then
          "${programDir (baseNameOf entry) entry}/bin"
        else
          "${lib.getBin entry}/bin"
      ) config.secretCommandPrograms;
      inherit (config)
        runtime
        extraVars
        probe
        backingOff
        lateMergeSweep
        boxBuild
        runtimeCheck
        checkInterval
        logRemoval
        eventsRemoval
        childrenRemoval
        awakeWindow
        timeZone
        appliedBuild
        requests
        pause
        child
        ;
    }
    // lib.optionalAttrs (config.secretsFile != null) { inherit (config) secretsFile; }
    # The program reads no zone data from the host; this names the zone's file
    # in the build's closure. Whether tzdata has the zone is not known without
    # building tzdata, so the program reports a missing one at load.
    // lib.optionalAttrs (config.timeZone != null) {
      timeZoneFile = "${pkgs.tzdata}/share/zoneinfo/${config.timeZone}";
    };
    inherit spindriftVersion;
    katabatic = "${katabatic}/bin/katabatic";
  }
  // lib.optionalAttrs (config.revision != null) { inherit (config) revision; }
  // {
    projects =
      lib.mapAttrs (
        name: p:
        {
          enabled = true;
          inherit (p)
            pin
            driver
            launcher
            consumerSpindriftVersion
            settings
            ignoredSettings
            credentials
            optionalCredentials
            ;
          issueTracker = issueTrackerOf p.settings;
          hasPullRequests = hasPullRequestsOf p.settings;
          requiresCgroupDelegation = requiresCgroupDelegationOf p.runtime p.settings;
          inherit (p) runtime;
          inherit (config.projects.${name}) weight cap modelAccount;
          inherit (config.projects.${name}) awakeWindow;
          probeIdleCeiling = config.projects.${name}.probe.idleCeiling;
          inherit spindriftVersion;
        }
        // programsOf p.runtime
        // lib.optionalAttrs (config.projects.${name}.secretsFile != null) {
          inherit (config.projects.${name}) secretsFile;
        }
      ) projects
      // lib.genAttrs disabledNames (_: {
        enabled = false;
      });
  };

  # `unsafeDiscardOutputDependency` keeps the .drv alive in the result's
  # closure without making the result build the recipe's outputs.
  linkProject = name: p: ''
    dir="$out/projects/"${lib.escapeShellArg name}
    mkdir -p "$dir/box-recipes"
    ln -s ${p.launcher} "$dir/launcher"
    ${lib.concatStringsSep "\n" (
      lib.mapAttrsToList (
        key: drv:
        "ln -s ${builtins.unsafeDiscardOutputDependency drv.drvPath} \"$dir/box-recipes/\"${lib.escapeShellArg key}"
      ) p.harness.boxRecipes
    )}
  '';
in
pkgs.runCommand "katabatic-configuration"
  {
    descriptionJson = builtins.toJSON (builtins.seq issueRouteCheck description);
    passAsFile = [ "descriptionJson" ];
  }
  ''
    mkdir -p $out
    cp $descriptionJsonPath $out/description.json
    ln -s ${gitConfig} $out/gitconfig
    # Baked in, so this result's program always reads its own build's description.
    mkdir -p $out/bin
    {
      echo '#!${pkgs.runtimeShell}'
      echo "exec ${katabatic}/bin/katabatic --description $out/description.json \"\$@\""
    } > $out/bin/katabatic
    chmod +x $out/bin/katabatic
    {
      echo '#!${pkgs.runtimeShell}'
      echo "exec ${katabatic}/bin/katabatic-dashboard --description $out/description.json \"\$@\""
    } > $out/bin/katabatic-dashboard
    chmod +x $out/bin/katabatic-dashboard
    ${lib.concatStringsSep "\n" (lib.mapAttrsToList linkProject projects)}
  ''
