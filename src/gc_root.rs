//! Registering the Applied link as a garbage-collector root.

use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Whether `build` lies inside the Nix store, the only place a root can be registered for.
pub fn in_store(build: &Path) -> bool {
    build.starts_with("/nix/store") && build != Path::new("/nix/store")
}

/// The Nix program a build's description names, read without `description::read`: going back
/// means Applying an earlier build, whose description the current parser must not be able to
/// refuse.
pub fn nix_program(description: &str) -> Result<PathBuf, String> {
    let value: serde_json::Value =
        serde_json::from_str(description).map_err(|e| format!("not valid JSON: {e}"))?;
    let program = value
        .pointer("/host/nixProgram")
        .and_then(serde_json::Value::as_str)
        .ok_or("it names no host.nixProgram")?;
    let program = PathBuf::from(program);
    if program.is_absolute() {
        Ok(program)
    } else {
        Err(format!(
            "host.nixProgram must be an absolute path, not {}",
            program.display()
        ))
    }
}

/// Asks Nix to keep `build` alive for as long as the link at `link` exists. Naming the link's
/// location, not its target, means the root survives the link moving. Realising a path that is
/// already valid builds and fetches nothing. The description's Nix program is only `nix`, which
/// serves the legacy `nix-store` command when invoked under that name.
pub fn register_command(nix_program: &Path, link: &Path, build: &Path) -> Command {
    let mut command = Command::new(nix_program);
    command
        .arg0("nix-store")
        .args(["--add-root"])
        .arg(link)
        .args(["--indirect", "--realise"])
        .arg(build)
        .stdin(Stdio::null());
    command
}

/// Registers `link` as a garbage-collector root for `build`, with the Nix program the build's own
/// description names, never one found on the host's search path.
pub fn register(link: &Path, build: &Path) -> Result<(), String> {
    let path = build.join("description.json");
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let nix = nix_program(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let output = register_command(&nix, link, build)
        .output()
        .map_err(|e| format!("cannot run {}: {e}", nix.display()))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(format!("{}: {}", output.status, stderr.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_paths_under_the_store_directory_are_in_the_store() {
        assert!(in_store(Path::new("/nix/store/abc-x")));
        assert!(!in_store(Path::new("/tmp/x")));
        assert!(!in_store(Path::new("/nix/storefoo")));
    }

    #[test]
    fn the_nix_program_comes_from_the_host_section() {
        let text = include_str!("../tests/fixtures/description.json");
        assert_eq!(
            nix_program(text),
            Ok(PathBuf::from(
                "/nix/store/00000000000000000000000000000000-katabatic-program-nix/bin/nix"
            ))
        );
    }

    #[test]
    fn a_missing_or_relative_nix_program_is_refused() {
        assert!(
            nix_program(r#"{"host":{}}"#)
                .unwrap_err()
                .contains("nixProgram")
        );
        let relative = nix_program(r#"{"host":{"nixProgram":"bin/nix"}}"#);
        assert!(relative.unwrap_err().contains("absolute"));
    }

    #[test]
    fn the_command_adds_an_indirect_root_on_the_link() {
        let command = register_command(
            Path::new("/nix/store/n-nix/bin/nix"),
            Path::new("/state/applied"),
            Path::new("/nix/store/b-build"),
        );
        assert_eq!(command.get_program(), "/nix/store/n-nix/bin/nix");
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(
            args,
            [
                "--add-root",
                "/state/applied",
                "--indirect",
                "--realise",
                "/nix/store/b-build"
            ]
        );
    }

    fn fake_build(label: &str, nix: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("katabatic-gc-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // `install` writes the executable in its own process: a concurrent test's fork would
        // otherwise inherit our write fd, and exec of a file open for writing fails ETXTBSY.
        let source = dir.join("nix.src");
        std::fs::write(&source, nix).unwrap();
        let script = dir.join("nix");
        let installed = Command::new("install")
            .args(["-m", "755"])
            .arg(&source)
            .arg(&script)
            .status()
            .unwrap();
        assert!(installed.success());
        let description = format!(r#"{{"host":{{"nixProgram":"{}"}}}}"#, script.display());
        std::fs::write(dir.join("description.json"), description).unwrap();
        dir
    }

    #[test]
    fn a_refused_registration_reports_nix_stores_reason() {
        let build = fake_build("refused", "#!/bin/sh\necho 'no such path' >&2\nexit 1\n");
        let why = register(&build.join("applied"), &build).unwrap_err();
        assert!(why.contains("no such path"), "{why}");
    }

    #[test]
    fn a_registration_nix_store_accepts_succeeds() {
        let build = fake_build("runs", "#!/bin/sh\n[ \"$1\" = --add-root ] || exit 4\n");
        assert_eq!(register(&build.join("applied"), &build), Ok(()));
    }
}
