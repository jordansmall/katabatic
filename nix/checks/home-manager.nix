# The home-manager module's systemd user unit and launchd agent, built from real
# home-manager configurations. None is given a Configuration flake build or a
# Katabatic package: the module has to evaluate without either in reach.
{
  self,
  nixpkgs,
  pkgs,
  home-manager,
}:
let
  # The operator's pkgs is a parameter so a check can substitute its own.
  homeWith =
    pkgs: extra:
    home-manager.lib.homeManagerConfiguration {
      inherit pkgs;
      modules = [
        self.homeModules.default
        {
          home = {
            username = "operator";
            homeDirectory = "/home/operator";
            stateVersion = "25.11";
          };
          services.katabatic.enable = true;
        }
        extra
      ];
    };
  homeFor = homeWith pkgs;

  # A macOS configuration. Its plist cannot be built on a Linux runner, so the
  # checks read attributes and the plist derivations' text, and run the agent's
  # arguments here.
  homeForDarwin =
    extra:
    home-manager.lib.homeManagerConfiguration {
      pkgs = nixpkgs.legacyPackages.aarch64-darwin;
      modules = [
        self.homeModules.default
        {
          home = {
            username = "operator";
            homeDirectory = "/Users/operator";
            stateVersion = "25.11";
          };
          services.katabatic.enable = true;
        }
        extra
      ];
    };

  unitOf =
    service: extra: (homeFor extra).config.xdg.configFile."systemd/user/${service}.service".source;

  # Each `once` key must appear on exactly one line of its own section, with
  # exactly that value, so a second conflicting line fails too. systemd ignores
  # a key in the wrong section, so matching it anywhere would pass a unit that
  # does not stop as intended. `forbidden` are extended regexes that must match
  # no line. Each failure names the property that broke.
  unitCheck =
    {
      name,
      config,
      root,
      unitRoot ? root,
      service ? "katabatic",
      unit ? unitOf service config,
      expected ? once,
      forbidden ? forbiddenInUnit,
    }:
    pkgs.runCommand "home-manager-${name}" { } ''
      unit=${unit}
      status=0
      section=$(mktemp)
      ${pkgs.lib.concatStrings (
        pkgs.lib.mapAttrsToList (
          sectionName: keys:
          ''
            awk -v header=${pkgs.lib.escapeShellArg "[${sectionName}]"} \
              '/^\[/ { inside = ($0 == header); next } inside' "$unit" > "$section"
          ''
          + pkgs.lib.concatStrings (
            pkgs.lib.mapAttrsToList (key: value: ''
              if [ "$(grep -c -- ${pkgs.lib.escapeShellArg "^${key}="} "$section")" -ne 1 ]; then
                echo "FAIL ${name}: [${sectionName}] ${key} must appear exactly once"; status=1
              elif ! grep -qxF -- ${pkgs.lib.escapeShellArg "${key}=${value}"} "$section"; then
                echo "FAIL ${name}: [${sectionName}] ${key} must be "${pkgs.lib.escapeShellArg value}; status=1
              fi
            '') keys
          )
        ) (expected unitRoot)
      )}
      ${pkgs.lib.concatMapStrings (re: ''
        if grep -qE -- ${pkgs.lib.escapeShellArg re} "$unit"; then
          echo "FAIL ${name}: forbidden pattern present: "${pkgs.lib.escapeShellArg re}; status=1
        fi
      '') forbidden}
      if [ "$status" -ne 0 ]; then
        echo "--- $unit"; cat "$unit"; exit 1
      fi
      touch $out
    '';

  # Properties of every unit, with the State root as it appears in the unit.
  once = root: {
    Unit.ConditionPathExists = "${root}/applied";
    Service = {
      ExecStart = ''"${root}/applied/bin/katabatic" run --state-root "${root}"'';
      Restart = "on-failure";
      KillMode = "process";
      TimeoutStopSec = "infinity";
    };
    Install.WantedBy = "default.target";
  };

  # The Dashboard holds no Children and has no drain, so it keeps systemd's
  # stop defaults and the forbidden list adds the two keys Katabatic sets.
  onceDashboard = root: {
    Unit.ConditionPathExists = "${root}/applied";
    Service = {
      ExecStart = ''"${root}/applied/bin/katabatic-dashboard" --state-root "${root}"'';
      Restart = "on-failure";
    };
    Install.WantedBy = "default.target";
  };

  forbiddenInDashboard = forbiddenInUnit ++ [
    "^KillMode="
    "^TimeoutStopSec="
    "--listen" # the address comes from the Applied build's description
  ];

  forbiddenInUnit = [
    "^User="
    "^ExecStop"
    "^TimeoutSec="
    "^Type=notify" # the program sends no readiness notification
    "^Environment=" # the program reads nothing the supervisor sets
    "^ExecStart=\"?/nix/store"
  ];

  # Runs the launchd agent's ProgramArguments as launchd would (one process,
  # waited on), with and without a fake Applied build, and checks what it did.
  # These are the module's own arguments: home-manager wraps them in a
  # certificate wrapper for the installed plist, which launchdPlistCheck covers.
  # /bin/sh runs them here although the plist is darwin-only.
  launchdAgentCheck =
    {
      name,
      root,
      agentName ? "katabatic",
      extra ? { },
      program ? "katabatic",
      want ? [
        "run"
        "--state-root"
        root
      ],
    }:
    let
      agent =
        (homeForDarwin {
          imports = [ extra ];
          services.katabatic.stateRoot = root;
        }).config.launchd.agents.${agentName};
      args = map builtins.unsafeDiscardStringContext agent.config.ProgramArguments;
    in
    pkgs.runCommand "home-manager-launchd-agent-${name}" { } ''
      status=0
      fail() { echo "FAIL ${name}: $1"; status=1; }
      ${pkgs.lib.optionalString (!agent.enable) ''fail "the agent is not enabled"''}
      ${pkgs.lib.optionalString (pkgs.lib.any (a: pkgs.lib.hasInfix "/nix/store" a) args) ''
        fail "the module's ProgramArguments name a store path"
      ''}
      ${pkgs.lib.optionalString
        (!pkgs.lib.any (pkgs.lib.hasInfix ''exec "$1/applied/bin/${program}"'') args)
        ''
          # Some shells exec a lone last command on their own, so the pid check
          # below cannot tell; the script itself has to say it.
          fail "the script must exec ${program} through the link"
        ''
      }

      root=${pkgs.lib.escapeShellArg root}
      build=$(mktemp -d)
      mkdir -p "$root" "$build/bin"
      rm -f "$root/applied"
      cat > "$build/bin/${program}" <<'FAKE'
      #!${pkgs.runtimeShell}
      echo "$$" > "$(dirname "$0")/pid"
      for a in "$@"; do printf '%s\n' "$a"; done > "$(dirname "$0")/argv"
      FAKE
      chmod +x "$build/bin/${program}"

      ${pkgs.lib.escapeShellArgs args} && code=0 || code=$?
      [ "$code" -eq 0 ] || fail "without the Applied-build link, the agent must exit 0, not $code"
      [ ! -e "$build/bin/pid" ] || fail "without the Applied-build link, the agent ran ${program}"

      ln -s "$build" "$root/applied"
      ${pkgs.lib.escapeShellArgs args} &
      launched=$!
      wait "$launched" || fail "with the link, the agent exited non-zero"
      printf '%s\n' ${pkgs.lib.escapeShellArgs want} > "$build/want"
      cmp -s "$build/want" "$build/bin/argv" || fail "${program} must be run as: ${pkgs.lib.escapeShellArgs want}"
      [ "$(cat "$build/bin/pid" 2>/dev/null)" = "$launched" ] \
        || fail "${program} must replace the launched process, so a stop signal reaches it alone"

      [ "$status" -eq 0 ] || exit 1
      touch $out
    '';

  # home-manager's agents derivation, as a dependency on the .drv file alone:
  # nothing darwin is built, but the .drv files that hold the plist text are
  # readable in the sandbox.
  agentsDrv =
    extra:
    let
      path = pkgs.lib.findFirst (pkgs.lib.hasSuffix "-home-manager-agents.drv") (throw "no agents drv") (
        builtins.attrNames (builtins.getContext (homeForDarwin extra).config.home.extraBuilderCommands)
      );
    in
    builtins.appendContext path { ${path}.path = true; };

  # Python that reads the plist home-manager renders for the module's agent out
  # of its derivation's text, for the checks that compare against it.
  modulePlistPy = ''
    def module_plist_drvs(agents, name="katabatic"):
        return re.findall(r'"(/nix/store/[^"]*-org\.nix-community\.home\.' + re.escape(name) + r'\.plist\.drv)"', agents)

    def module_plist(drv_path):
        with open(drv_path) as f:
            drv = f.read()
        # The derivation uses structured attrs: its one env entry is the JSON of
        # all attributes, as an ATerm string.
        start = drv.index('("__json","') + len('("__json","')
        out, i = [], start
        escapes = {"n": "\n", "r": "\r", "t": "\t"}
        while drv[i] != '"':
            if drv[i] == "\\":
                i += 1
                out.append(escapes.get(drv[i], drv[i]))
            else:
                out.append(drv[i])
            i += 1
        return plistlib.loads(json.loads("".join(out))["text"].encode())

    # Compared as JSON so that true is not 1 and false is not 0.
    def same(a, b):
        return json.dumps(a, sort_keys=True) == json.dumps(b, sort_keys=True)
  '';

  # Checks the plist home-manager installs, read back from the text it renders,
  # so a wrong, a missing and an extra key all fail.
  launchdPlistCheck =
    {
      name,
      expected,
      agentName ? "katabatic",
      extra ? { },
    }:
    let
      agent = (homeForDarwin extra).config.launchd.agents.${agentName};
      moduleArgs = builtins.toJSON (
        map builtins.unsafeDiscardStringContext agent.config.ProgramArguments
      );
    in
    pkgs.runCommand "home-manager-launchd-agent-${name}" { nativeBuildInputs = [ pkgs.python3 ]; } ''
      status=0
      ${pkgs.lib.optionalString (agent.domain != "gui") ''
        echo "FAIL ${name}: domain must be gui, not ${agent.domain}"; status=1
      ''}
      python3 -I - ${agentsDrv extra} ${pkgs.writeText "expected.json" (builtins.toJSON expected)} ${pkgs.writeText "module-args.json" moduleArgs} <<'PY' || status=1
      import json, plistlib, re, shlex, sys
      ${modulePlistPy}

      with open(sys.argv[1]) as f:
          agents = f.read()
      plist_drvs = module_plist_drvs(agents, "${agentName}")
      if len(plist_drvs) != 1:
          sys.exit(f"FAIL ${name}: want one plist derivation, found {plist_drvs}")
      with open(sys.argv[2]) as f:
          expected = json.load(f)
      with open(sys.argv[3]) as f:
          module_args = json.load(f)

      plist = module_plist(plist_drvs[0])

      failed = False
      for key, want in expected.items():
          if key not in plist:
              print(f"FAIL ${name}: {key} is missing, want {json.dumps(want)}")
              failed = True
          elif not same(plist[key], want):
              print(f"FAIL ${name}: {key} is {json.dumps(plist[key])}, want {json.dumps(want)}")
              failed = True
      for key in plist:
          if key not in expected and key != "ProgramArguments":
              print(f"FAIL ${name}: unexpected key {key}")
              failed = True
      args = plist.get("ProgramArguments")
      if not isinstance(args, list):
          print("FAIL ${name}: ProgramArguments must be a list")
          failed = True
      else:
          # home-manager runs the module's arguments through its own
          # certificate wrapper, the one store path in the plist.
          inner = shlex.split(args[2]) if len(args) == 3 and args[:2] == ["/bin/sh", "-c"] else None
          # The wrapper slot is copied into want, so only the regex checks it.
          wrapper = inner[5] if inner and len(inner) > 5 else ""
          want = ["/bin/wait4path", "/nix/store", "&&", "exec", "/bin/sh", wrapper] + module_args
          if (
              inner != want
              or not re.fullmatch(r"/nix/store/[^/]+-launchd-certificate-environment", wrapper)
          ):
              print(f"FAIL ${name}: ProgramArguments are {json.dumps(args)}, want /bin/sh -c "
                    "'/bin/wait4path /nix/store && exec /bin/sh <store path>-launchd-certificate-environment "
                    f"<the module's arguments>', the module's being {json.dumps(module_args)}")
              failed = True
      sys.exit(1 if failed else 0)
      PY
      [ "$status" -eq 0 ] || exit 1
      touch $out
    '';

  plainUnit = self.packages.${pkgs.stdenv.hostPlatform.system}.katabatic-systemd-unit;
  # A home directory has to stand in for `%h` to compare with the module's unit.
  plainUnitAtOperator = pkgs.runCommand "katabatic-plain-unit-at-operator" { } ''
    sed 's|%h|/home/operator|g' ${plainUnit} > $out
  '';

  plainAgent = self.packages.${pkgs.stdenv.hostPlatform.system}.katabatic-launchd-agent;
in
{
  # The operator's hand-installed unit is the module's unit, not a lookalike.
  plain-systemd-unit =
    pkgs.runCommand "plain-systemd-unit"
      {
        nativeBuildInputs = [ pkgs.diffutils ];
        # Builds only if the plain unit also passes every property assertion.
        asserted = unitCheck {
          name = "plain-systemd-unit-properties";
          config = { };
          root = "/home/operator/.local/state/katabatic";
          unit = plainUnitAtOperator;
        };
      }
      ''
        status=0
        if ! diff -u ${unitOf "katabatic" { }} ${plainUnitAtOperator}; then
          echo "FAIL plain-systemd-unit: differs from the module's unit (--- module, +++ plain, %h expanded)"
          echo "  if only the formatting differs, update toSystemdIni in nix/plain-units.nix to home-manager's"
          status=1
        fi
        if ! grep -qF '%h/.local/state/katabatic' ${plainUnit}; then
          echo "FAIL plain-systemd-unit: the State root is not %h/.local/state/katabatic"; status=1
        fi
        if grep -qE '/home/operator|katabatic-plain-state-root' ${plainUnit}; then
          echo "FAIL plain-systemd-unit: a placeholder home or the sentinel root leaked in"; status=1
        fi
        [ "$status" -eq 0 ] || exit 1
        touch $out
      '';

  # The operator's hand-installed agent is the module's agent, minus the one
  # wrapper that is home-manager's own, not a lookalike.
  plain-launchd-agent =
    pkgs.runCommand "plain-launchd-agent" { nativeBuildInputs = [ pkgs.python3 ]; }
      ''
        python3 -I - ${agentsDrv { }} ${plainAgent} <<'PY'
        import json, os, plistlib, re, shlex, subprocess, sys, tempfile
        ${modulePlistPy}

        with open(sys.argv[1]) as f:
            plist_drvs = module_plist_drvs(f.read())
        if len(plist_drvs) != 1:
            sys.exit(f"FAIL plain-launchd-agent: want one module plist derivation, found {plist_drvs}")
        module = module_plist(plist_drvs[0])
        with open(sys.argv[2], "rb") as f:
            data = f.read()
        plain = plistlib.loads(data)
        text = data.decode()

        failed = False
        def fail(message):
            global failed
            print(f"FAIL plain-launchd-agent: {message}")
            failed = True

        for key in sorted(set(plain) | set(module)):
            if key == "ProgramArguments":
                continue
            if key not in plain:
                fail(f"{key} is missing, the module has {json.dumps(module[key])}")
            elif key not in module:
                fail(f"unexpected key {key}, the module has none")
            elif not same(plain[key], module[key]):
                fail(f"{key} is {json.dumps(plain[key])}, the module has {json.dumps(module[key])}")

        # Runs the script as launchd would (one process, waited on) with a fake
        # HOME and a fake Applied build, as launchdAgentCheck runs the module's
        # arguments. shlex.split drops quoting, so only running the script shows
        # that $HOME reaches Katabatic as one argument.
        def run_script(script, label, home):
            prefix = "/bin/wait4path /nix/store && "
            if not script.startswith(prefix):
                fail(f"the script must start with {prefix!r}, it is {script!r}")
                return
            # /bin/wait4path is macOS's; the sandbox has none.
            rest = script[len(prefix):]
            root = os.path.join(home, ".local", "state", "katabatic")
            build = tempfile.mkdtemp()
            os.makedirs(root)
            os.makedirs(os.path.join(build, "bin"))
            fake = os.path.join(build, "bin", "katabatic")
            with open(fake, "w") as f:
                f.write("#!${pkgs.runtimeShell}\n"
                        "echo \"$$\" > \"$(dirname \"$0\")/pid\"\n"
                        "for a in \"$@\"; do printf '%s\\n' \"$a\"; done > \"$(dirname \"$0\")/argv\"\n")
            os.chmod(fake, 0o755)
            env = {"HOME": home, "PATH": os.environ["PATH"]}
            def read(name):
                try:
                    with open(os.path.join(build, "bin", name)) as f:
                        return f.read()
                except OSError:
                    return None

            code = subprocess.Popen(["/bin/sh", "-c", rest], env=env).wait()
            if code != 0:
                fail(f"{label}: without the Applied-build link, the script must exit 0, not {code}")
            if read("pid") is not None:
                fail(f"{label}: without the Applied-build link, the script ran Katabatic")

            os.symlink(build, os.path.join(root, "applied"))
            proc = subprocess.Popen(["/bin/sh", "-c", rest], env=env)
            code = proc.wait()
            if code != 0:
                fail(f"{label}: with the link, the script exited {code}")
            if read("argv") != f"run\n--state-root\n{root}\n":
                fail(f"{label}: Katabatic must be run as: run --state-root {root!r}, it got {read('argv')!r}")
            if read("pid") != f"{proc.pid}\n":
                fail(f"{label}: Katabatic must replace the launched process, so a stop signal reaches it alone")

        args = plain.get("ProgramArguments")
        if not (isinstance(args, list) and len(args) == 3 and args[:2] == ["/bin/sh", "-c"]):
            fail(f"ProgramArguments are {json.dumps(args)}, want [/bin/sh, -c, <script>]")
        else:
            inner = shlex.split(args[2])
            if not inner or inner[-1] != "$HOME/.local/state/katabatic":
                fail(f"the script must end with the argument \"$HOME/.local/state/katabatic\", it is {args[2]!r}")
            else:
                inner[-1] = "/Users/operator/.local/state/katabatic"
                # home-manager's certificate wrapper is /bin/sh followed by the
                # store path of its environment file.
                want = shlex.split(module["ProgramArguments"][2])
                cert = [i for i, a in enumerate(want) if a.endswith("-launchd-certificate-environment")]
                if not (len(cert) == 1 and cert[0] > 0 and want[cert[0] - 1] == "/bin/sh"):
                    fail(f"the module's script no longer has a certificate wrapper to drop: {want}")
                else:
                    want = want[: cert[0] - 1] + want[cert[0] + 1 :]
                    if inner != want:
                        fail(f"the script runs {json.dumps(inner)}, want the module's without its certificate wrapper, {json.dumps(want)}")
            scratch = tempfile.mkdtemp()
            for label, name in [("plain home", "home"), ("home with a space and a quote", "it's 100% a home")]:
                run_script(args[2], label, os.path.join(scratch, name))

        for needle, why in [
            ("/nix/store/", "a store path"),
            ("/Users/operator", "the placeholder home"),
            ("katabatic-plain-state-root", "the sentinel root"),
        ]:
            if needle in text:
                fail(f"the plist names {why} ({needle})")
        sys.exit(1 if failed else 0)
        PY
        touch $out
      '';

  home-manager-default-state-root = unitCheck {
    name = "default-state-root";
    config = { };
    root = "/home/operator/.local/state/katabatic";
  };

  home-manager-xdg-state-home = unitCheck {
    name = "xdg-state-home";
    config.xdg.stateHome = "/data/state";
    root = "/data/state/katabatic";
  };

  home-manager-state-root-with-space = unitCheck {
    name = "state-root-with-space";
    config.services.katabatic.stateRoot = "/srv/katabatic trial";
    root = "/srv/katabatic trial";
  };

  home-manager-state-root-with-percent = unitCheck {
    name = "state-root-with-percent";
    config.services.katabatic.stateRoot = "/srv/kata%nbatic";
    root = "/srv/kata%nbatic";
    # systemd needs `%%` for `%`, in ExecStart and in Condition values.
    unitRoot = "/srv/kata%%nbatic";
  };

  # An accepted root is a build failure, not an eval error, so it names the root.
  home-manager-state-root-rejects-systemd-syntax =
    let
      # home-manager throws on a failed assertion, and tryEval cannot see the
      # message. A valid root evaluates in the other checks, so the throw is
      # the root's.
      rejected =
        root:
        !(builtins.tryEval (builtins.seq (homeFor { services.katabatic.stateRoot = root; }).config true))
        .success;
    in
    pkgs.runCommand "home-manager-state-root-rejects-systemd-syntax" { } ''
      status=0
      ${pkgs.lib.concatMapStrings
        (
          root:
          pkgs.lib.optionalString (!rejected root) ''
            echo "FAIL state-root-rejects-systemd-syntax: accepted "${pkgs.lib.escapeShellArg root}; status=1
          ''
        )
        [
          "/srv/a$HOME"
          "/srv/a\"x"
          "/srv/a\\y"
          "/srv/a\nb"
          "/srv/a\rb"
        ]
      }
      [ "$status" -eq 0 ] || exit 1
      touch $out
    '';

  home-manager-launchd-agent-runs-through-link = launchdAgentCheck {
    name = "runs-through-link";
    root = "/tmp/katabatic-check/state";
  };

  home-manager-launchd-agent-state-root-with-space = launchdAgentCheck {
    name = "state-root-with-space";
    root = "/tmp/katabatic-check/it's 100% a state root";
  };

  # Each platform gets its own supervisor and not the other's.
  home-manager-launchd-agent-only-on-darwin =
    let
      linux = (homeFor { }).config;
      darwin = (homeForDarwin { }).config;
    in
    pkgs.runCommand "home-manager-launchd-agent-only-on-darwin" { } ''
      status=0
      ${pkgs.lib.optionalString (linux.launchd.agents ? katabatic) ''
        echo "FAIL launchd-agent-only-on-darwin: a Linux home defines a launchd agent"; status=1
      ''}
      ${pkgs.lib.optionalString (darwin.systemd.user.services ? katabatic) ''
        echo "FAIL launchd-agent-only-on-darwin: a macOS home defines a systemd unit"; status=1
      ''}
      [ "$status" -eq 0 ] || exit 1
      touch $out
    '';

  home-manager-launchd-agent-plist = launchdPlistCheck {
    name = "plist";
    expected = {
      Label = "org.nix-community.home.katabatic";
      KeepAlive.SuccessfulExit = false;
      ExitTimeOut = 0;
      AbandonProcessGroup = true;
      LimitLoadToSessionType = "Aqua";
      RunAtLoad = true;
    };
  };

  # Katabatic never runs as a launch daemon: nothing as root, and nothing a
  # nix-darwin system could load.
  home-manager-no-launch-daemon =
    let
      inherit (pkgs) lib;
      darwin = (homeForDarwin { }).config;
      mentionsDaemon = s: lib.hasInfix "LaunchDaemons" s;
      # Top-level outputs, and the names inside the module sets.
      outputs =
        lib.attrNames self.outputs
        ++ lib.concatMap (set: lib.attrNames (self.outputs.${set} or { })) [
          "homeModules"
          "nixosModules"
        ];
      daemonLike = lib.filter (
        n: lib.hasPrefix "darwin" n || lib.hasInfix "daemon" (lib.toLower n)
      ) outputs;
      fileTargets = lib.mapAttrsToList (name: file: "${name} ${file.target}") darwin.home.file;
      scripts = lib.mapAttrsToList (
        name: entry: "${name} ${builtins.unsafeDiscardStringContext entry.data}"
      ) darwin.home.activation;
    in
    pkgs.runCommand "home-manager-no-launch-daemon" { } ''
      status=0
      ${lib.concatMapStrings (n: ''
        echo "FAIL no-launch-daemon: the flake outputs ${n}"; status=1
      '') daemonLike}
      ${lib.concatMapStrings (f: ''
        echo "FAIL no-launch-daemon: a file is written under LaunchDaemons: "${lib.escapeShellArg f}; status=1
      '') (lib.filter mentionsDaemon fileTargets)}
      ${lib.concatMapStrings (s: ''
        echo "FAIL no-launch-daemon: an activation step names LaunchDaemons: "${lib.escapeShellArg (lib.head (lib.splitString " " s))}; status=1
      '') (lib.filter mentionsDaemon scripts)}
      ${lib.optionalString (mentionsDaemon (builtins.unsafeDiscardStringContext darwin.home.extraBuilderCommands)) ''
        echo "FAIL no-launch-daemon: the generation links LaunchDaemons"; status=1
      ''}
      ${lib.optionalString (!lib.any (lib.hasInfix "/Library/LaunchAgents") scripts) ''
        echo "FAIL no-launch-daemon: the agent is not installed under Library/LaunchAgents"; status=1
      ''}
      [ "$status" -eq 0 ] || exit 1
      touch $out
    '';

  # sqlite3 is for querying the Events database, and comes from Katabatic's
  # nixpkgs, not the operator's: a user pkgs with its own sqlite must not win.
  home-manager-installs-sqlite =
    let
      inherit (pkgs) lib;
      pinned = nixpkgs.legacyPackages.${pkgs.stdenv.hostPlatform.system}.sqlite;
      usersOwn = pkgs.hello;
      userPkgs = pkgs.extend (_: _: { sqlite = usersOwn; });
      packages = (homeWith userPkgs { }).config.home.packages;
      has = p: lib.any (q: q.outPath == p.outPath) packages;
    in
    pkgs.runCommand "home-manager-installs-sqlite" { } ''
      status=0
      ${lib.optionalString (!has pinned) ''
        echo "FAIL installs-sqlite: home.packages lacks sqlite from Katabatic's nixpkgs"; status=1
      ''}
      ${lib.optionalString (has usersOwn) ''
        echo "FAIL installs-sqlite: home.packages took sqlite from the operator's pkgs"; status=1
      ''}
      [ "$status" -eq 0 ] || exit 1
      touch $out
    '';

  home-manager-dashboard-unit = unitCheck {
    name = "dashboard-unit";
    service = "katabatic-dashboard";
    config.services.katabatic.dashboard.enable = true;
    root = "/home/operator/.local/state/katabatic";
    expected = onceDashboard;
    forbidden = forbiddenInDashboard;
  };

  home-manager-dashboard-unit-state-root-with-percent = unitCheck {
    name = "dashboard-unit-state-root-with-percent";
    service = "katabatic-dashboard";
    config.services.katabatic = {
      dashboard.enable = true;
      stateRoot = "/srv/kata%nbatic";
    };
    root = "/srv/kata%nbatic";
    unitRoot = "/srv/kata%%nbatic";
    expected = onceDashboard;
    forbidden = forbiddenInDashboard;
  };

  # The Dashboard is an addition to Katabatic's service: off unless asked for,
  # and never without the service it belongs to.
  home-manager-dashboard-off-unless-enabled =
    let
      inherit (pkgs) lib;
      disabled = {
        services.katabatic.enable = lib.mkForce false;
      };
      withDashboard = {
        services.katabatic.dashboard.enable = true;
      };
      present =
        extra:
        let
          linux = (homeFor extra).config;
          darwin = (homeForDarwin extra).config;
        in
        linux.systemd.user.services ? katabatic-dashboard || darwin.launchd.agents ? katabatic-dashboard;
      linuxWithDashboard = (homeFor withDashboard).config;
      darwinWithDashboard = (homeForDarwin withDashboard).config;
    in
    pkgs.runCommand "home-manager-dashboard-off-unless-enabled" { } ''
      status=0
      ${lib.optionalString (present { }) ''
        echo "FAIL dashboard-off-unless-enabled: a Dashboard is defined without dashboard.enable"; status=1
      ''}
      ${lib.optionalString
        (present {
          imports = [
            disabled
            withDashboard
          ];
        })
        ''
          echo "FAIL dashboard-off-unless-enabled: a Dashboard is defined without services.katabatic.enable"; status=1
        ''
      }
      ${lib.optionalString (!(linuxWithDashboard.systemd.user.services ? katabatic-dashboard)) ''
        echo "FAIL dashboard-off-unless-enabled: a Linux home with dashboard.enable has no unit"; status=1
      ''}
      ${lib.optionalString (!(darwinWithDashboard.launchd.agents ? katabatic-dashboard)) ''
        echo "FAIL dashboard-off-unless-enabled: a macOS home with dashboard.enable has no agent"; status=1
      ''}
      ${lib.optionalString (linuxWithDashboard.launchd.agents ? katabatic-dashboard) ''
        echo "FAIL dashboard-off-unless-enabled: a Linux home defines a launchd agent"; status=1
      ''}
      ${lib.optionalString (darwinWithDashboard.systemd.user.services ? katabatic-dashboard) ''
        echo "FAIL dashboard-off-unless-enabled: a macOS home defines a systemd unit"; status=1
      ''}
      [ "$status" -eq 0 ] || exit 1
      touch $out
    '';

  home-manager-dashboard-launchd-agent-runs-through-link = launchdAgentCheck {
    name = "dashboard-runs-through-link";
    root = "/tmp/katabatic-check/dashboard-state";
    agentName = "katabatic-dashboard";
    extra.services.katabatic.dashboard.enable = true;
    program = "katabatic-dashboard";
    want = [
      "--state-root"
      "/tmp/katabatic-check/dashboard-state"
    ];
  };

  home-manager-dashboard-launchd-agent-state-root-with-space = launchdAgentCheck {
    name = "dashboard-state-root-with-space";
    root = "/tmp/katabatic-check/it's 100% a state root";
    agentName = "katabatic-dashboard";
    extra.services.katabatic.dashboard.enable = true;
    program = "katabatic-dashboard";
    want = [
      "--state-root"
      "/tmp/katabatic-check/it's 100% a state root"
    ];
  };

  # No Children and no drain, so none of Katabatic's stop handling.
  home-manager-dashboard-launchd-agent-plist = launchdPlistCheck {
    name = "dashboard-plist";
    agentName = "katabatic-dashboard";
    extra.services.katabatic.dashboard.enable = true;
    expected = {
      Label = "org.nix-community.home.katabatic-dashboard";
      KeepAlive.SuccessfulExit = false;
      LimitLoadToSessionType = "Aqua";
      RunAtLoad = true;
    };
  };
}
