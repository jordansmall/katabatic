//! Choosing the State root. Every command must land on the same directory, so the rule lives
//! here and nowhere else; it is resolved before any configuration is read.

use std::ffi::OsString;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

/// The Applied-build link's name, under the State root.
pub const APPLIED: &str = "applied";

/// Why no State root could be chosen.
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// Neither the setting, `XDG_STATE_HOME` nor `HOME` gave a State root.
    Unset,
    /// The setting is the empty path.
    Empty,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Error::Unset => "cannot choose the State root: neither XDG_STATE_HOME nor HOME is set",
            Error::Empty => "the State root setting is empty",
        })
    }
}

impl std::error::Error for Error {}

/// The State root: the setting as given, else `$XDG_STATE_HOME/katabatic`, else
/// `$HOME/.local/state/katabatic`. Does not create the directory.
pub fn resolve(
    setting: Option<&Path>,
    var: impl Fn(&str) -> Option<OsString>,
) -> Result<PathBuf, Error> {
    if let Some(given) = setting {
        // An empty path would make the root, and the link under it, relative to the working
        // directory, and creating it is a silent no-op.
        if given.as_os_str().is_empty() {
            return Err(Error::Empty);
        }
        return Ok(given.to_path_buf());
    }
    // The XDG Base Directory spec says a relative or empty value is invalid and to be ignored.
    let xdg = var("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute());
    match xdg {
        Some(xdg) => Ok(xdg.join("katabatic")),
        None => match var("HOME").filter(|home| !home.is_empty()) {
            Some(home) => Ok(PathBuf::from(home).join(".local/state/katabatic")),
            None => Err(Error::Unset),
        },
    }
}

/// [`resolve`] against the process environment.
pub fn from_env(setting: Option<&Path>) -> Result<PathBuf, Error> {
    resolve(setting, |name| std::env::var_os(name))
}

/// The build the State root's link names, or `None` when nothing has been Applied. Does not check
/// that the build is still there.
pub fn applied(root: &Path) -> io::Result<Option<PathBuf>> {
    match std::fs::read_link(root.join(APPLIED)) {
        Ok(build) => Ok(Some(build)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> + use<> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect();
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| OsString::from(value))
        }
    }

    #[test]
    fn the_setting_wins_over_the_environment() {
        let vars = env(&[("XDG_STATE_HOME", "/xdg"), ("HOME", "/home/me")]);
        let root = resolve(Some(Path::new("/given")), vars);
        assert_eq!(root, Ok(PathBuf::from("/given")));
    }

    #[test]
    fn xdg_state_home_holds_a_katabatic_directory() {
        let vars = env(&[("XDG_STATE_HOME", "/xdg"), ("HOME", "/home/me")]);
        assert_eq!(resolve(None, vars), Ok(PathBuf::from("/xdg/katabatic")));
    }

    #[test]
    fn without_xdg_state_home_it_is_under_home() {
        let vars = env(&[("HOME", "/home/me")]);
        let root = resolve(None, vars);
        assert_eq!(root, Ok(PathBuf::from("/home/me/.local/state/katabatic")));
    }

    #[test]
    fn an_empty_home_counts_as_unset() {
        let vars = env(&[("HOME", "")]);
        assert_eq!(resolve(None, vars), Err(Error::Unset));
    }

    #[test]
    fn nothing_set_is_an_error_that_says_so() {
        let error = resolve(None, env(&[])).unwrap_err();
        assert_eq!(
            error.to_string(),
            "cannot choose the State root: neither XDG_STATE_HOME nor HOME is set"
        );
    }

    #[test]
    fn an_empty_or_relative_xdg_state_home_counts_as_unset() {
        for xdg in ["", "relative/state"] {
            let vars = env(&[("XDG_STATE_HOME", xdg), ("HOME", "/home/me")]);
            let root = resolve(None, vars);
            assert_eq!(
                root,
                Ok(PathBuf::from("/home/me/.local/state/katabatic")),
                "XDG_STATE_HOME={xdg:?}"
            );
        }
    }

    #[test]
    fn an_empty_setting_is_refused() {
        let vars = env(&[("XDG_STATE_HOME", "/xdg"), ("HOME", "/home/me")]);
        assert_eq!(resolve(Some(Path::new("")), vars), Err(Error::Empty));
    }

    #[test]
    fn applied_is_the_build_the_link_names_and_none_without_a_link() {
        let root = std::env::temp_dir().join(format!("katabatic-applied-{}", std::process::id()));
        // A run that panicked left its directory, and the pid can come round again.
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        assert_eq!(applied(&root).unwrap(), None);
        std::os::unix::fs::symlink("/some/build", root.join(APPLIED)).unwrap();
        assert_eq!(applied(&root).unwrap(), Some(PathBuf::from("/some/build")));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
