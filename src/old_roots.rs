//! Garbage-collector roots for older builds: while a build other than the Applied one still has a
//! running Child, it stays rooted under the State root.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::gc_root;

/// A directory directly in the State root, one symlink per rooted older build. Beside
/// `children/`, `projects/`, `events/`, `status.json`, `katabatic.lock` and `applied`, none of
/// which it may collide with.
pub const DIR: &str = "roots";

/// The builds that need a root: those the Children run from, but not the Applied build, which
/// has its own.
pub fn wanted<'a>(
    applied: Option<&Path>,
    builds: impl IntoIterator<Item = &'a Path>,
) -> BTreeSet<PathBuf> {
    builds
        .into_iter()
        .filter(|build| Some(*build) != applied)
        .map(Path::to_path_buf)
        .collect()
}

/// The link's name for `build`: its absolute path with the separators escaped, so two builds
/// never share a name. Bytes outside printable ASCII are written `%XX`, so non-UTF-8 paths stay
/// distinct too.
pub fn link_name(build: &Path) -> String {
    use std::fmt::Write;
    use std::os::unix::ffi::OsStrExt;
    let bytes = build.as_os_str().as_bytes();
    let bytes = bytes.strip_prefix(b"/").unwrap_or(bytes);
    let mut name = String::with_capacity(bytes.len());
    for &byte in bytes {
        match byte {
            b'%' | b'/' | 0..=0x1f | 0x7f..=0xff => {
                let _ = write!(name, "%{byte:02X}");
            }
            _ => name.push(char::from(byte)),
        }
    }
    name
}

/// Brings `<root>/roots/` to exactly one link per wanted build, and returns what could not be
/// done, one line each. Never fails as a whole: a link that cannot be made leaves the rest to be
/// tried, and the next call tries it again.
pub fn hold(root: &Path, wanted: &BTreeSet<PathBuf>) -> Vec<String> {
    let dir = root.join(DIR);
    if let Err(e) = fs::create_dir_all(&dir) {
        return vec![format!("cannot make {}: {e}", dir.display())];
    }
    let mut failures = Vec::new();
    let mut wanted: BTreeMap<String, &Path> = wanted
        .iter()
        .map(|build| (link_name(build), build.as_path()))
        .collect();
    match fs::read_dir(&dir) {
        Ok(entries) => {
            for entry in entries.filter_map(Result::ok) {
                let link = entry.path();
                let name = entry.file_name().to_string_lossy().into_owned();
                match wanted.get(name.as_str()) {
                    Some(build) if points_at(&link, build) => {
                        wanted.remove(name.as_str());
                    }
                    _ => {
                        if let Err(e) = fs::remove_file(&link) {
                            failures.push(format!("cannot remove {}: {e}", link.display()));
                        }
                    }
                }
            }
        }
        Err(e) => failures.push(format!("cannot read {}: {e}", dir.display())),
    }
    for (name, build) in wanted {
        if let Err(why) = make(&dir, &name, build) {
            failures.push(why);
        }
    }
    failures
}

/// Whether `link` already names `build`. Nix's indirect root points at the link, not the link at
/// it, so registering leaves the link's own target alone.
fn points_at(link: &Path, build: &Path) -> bool {
    fs::read_link(link).is_ok_and(|target| target == build)
}

/// Makes the link atomically, so a reader never sees a half-made one, then registers it. A link
/// whose registration failed is removed again: left in place it would look held next time.
fn make(dir: &Path, name: &str, build: &Path) -> Result<(), String> {
    let link = dir.join(name);
    // Per process, so Katabatics running at once do not rename each other's new link into place.
    let beside = dir.join(format!(".new.{}", std::process::id()));
    let _ = fs::remove_file(&beside);
    std::os::unix::fs::symlink(build, &beside)
        .and_then(|()| fs::rename(&beside, &link))
        .map_err(|e| {
            let _ = fs::remove_file(&beside);
            format!("cannot root {}: {e}", build.display())
        })?;
    if gc_root::in_store(build) {
        gc_root::register(&link, build).map_err(|why| {
            let _ = fs::remove_file(&link);
            format!("cannot root {}: {why}", build.display())
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_applied_build_is_not_wanted_and_builds_are_distinct() {
        let builds = [
            Path::new("/nix/store/a"),
            Path::new("/nix/store/b"),
            Path::new("/nix/store/a"),
        ];
        let got = wanted(Some(Path::new("/nix/store/b")), builds);
        assert_eq!(got, BTreeSet::from([PathBuf::from("/nix/store/a")]));
        let got = wanted(None, [Path::new("/nix/store/b")]);
        assert_eq!(got, BTreeSet::from([PathBuf::from("/nix/store/b")]));
    }

    #[test]
    fn builds_sharing_a_basename_get_distinct_names() {
        let a = link_name(Path::new("/nix/store/aaa-katabatic"));
        let b = link_name(Path::new("/nix/store/bbb-katabatic"));
        assert_ne!(a, b);
        assert_eq!(a, "nix%2Fstore%2Faaa-katabatic");
        // A path that merely contains the escape must not collide with the one it escapes to.
        assert_ne!(link_name(Path::new("/a/b")), link_name(Path::new("/a%2Fb")));
    }

    #[test]
    fn distinct_non_utf8_builds_get_distinct_names() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let a = link_name(Path::new(OsStr::from_bytes(b"/a/\xff")));
        let b = link_name(Path::new(OsStr::from_bytes(b"/a/\xfe")));
        assert_ne!(a, b);
        assert_eq!(a, "a%2F%FF");
    }

    fn temp_root(label: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("katabatic-roots-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn links(root: &Path) -> BTreeSet<(String, PathBuf)> {
        let Ok(entries) = std::fs::read_dir(root.join(DIR)) else {
            return BTreeSet::new();
        };
        entries
            .map(|e| {
                let e = e.unwrap();
                (
                    e.file_name().into_string().unwrap(),
                    std::fs::read_link(e.path()).unwrap(),
                )
            })
            .collect()
    }

    fn set(builds: &[&str]) -> BTreeSet<PathBuf> {
        builds.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn each_wanted_build_gets_a_link_to_it() {
        let root = temp_root("make");
        let failures = hold(&root, &set(&["/tmp/x/a", "/tmp/y/a"]));
        assert_eq!(failures, Vec::<String>::new());
        assert_eq!(
            links(&root),
            BTreeSet::from([
                ("tmp%2Fx%2Fa".to_string(), PathBuf::from("/tmp/x/a")),
                ("tmp%2Fy%2Fa".to_string(), PathBuf::from("/tmp/y/a")),
            ])
        );
        // Holding again changes nothing.
        assert_eq!(hold(&root, &set(&["/tmp/x/a", "/tmp/y/a"])).len(), 0);
        assert_eq!(links(&root).len(), 2);
    }

    #[test]
    fn links_no_longer_wanted_and_stale_ones_are_removed() {
        let root = temp_root("remove");
        assert!(hold(&root, &set(&["/tmp/x/a", "/tmp/y/a"])).is_empty());
        // Left by an earlier Katabatic: an unknown name, a link made for another target, and a
        // half-made one.
        let dir = root.join(DIR);
        std::os::unix::fs::symlink("/tmp/z/a", dir.join("whatever")).unwrap();
        std::os::unix::fs::symlink("/tmp/z/a", dir.join(".new.1")).unwrap();
        std::fs::remove_file(dir.join("tmp%2Fy%2Fa")).unwrap();
        std::os::unix::fs::symlink("/tmp/z/a", dir.join("tmp%2Fy%2Fa")).unwrap();

        assert!(hold(&root, &set(&["/tmp/y/a"])).is_empty());
        assert_eq!(
            links(&root),
            BTreeSet::from([("tmp%2Fy%2Fa".to_string(), PathBuf::from("/tmp/y/a"))])
        );

        assert!(hold(&root, &BTreeSet::new()).is_empty());
        assert!(links(&root).is_empty());
    }
}
