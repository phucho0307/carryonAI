//! Folders with installed packages. They are copied as a whole, because they
//! can hold many thousand files that nobody edits by hand.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::bundle::Bundle;
use crate::entry_path;
use crate::envfiles::ProjectFile;
use crate::fsutil::{create_new_private_dir, walk};
use crate::hash::hash_file;
use crate::manifest::{EntryKind, Library, Link, Manifest};
use crate::{Error, Result};

const FOLDERS: &[&str] = &["node_modules", "bower_components", "Pods", "vendor"];

/// Whether installed packages can be in a folder with this name.
pub(crate) fn is_library_folder(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    FOLDERS.contains(&name)
}

/// Whether a package manager made this folder. A `vendor` folder can also hold
/// files that somebody wrote.
pub(crate) fn is_library(folder: &Path, relative: &str) -> bool {
    is_library_folder(relative)
        && (!relative.ends_with("vendor")
            || folder.join("composer/installed.json").is_file()
            || folder.join("bundle/ruby").is_dir())
}

/// A folder with installed packages in the project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LibraryFolder {
    pub path: String,
    pub size: u64,
    /// How many files it has.
    pub files: usize,
    #[serde(skip)]
    pub(crate) contents: Vec<ProjectFile>,
    #[serde(skip)]
    pub(crate) links: Vec<Link>,
}

#[derive(Default)]
pub(crate) struct Listed {
    pub files: Vec<ProjectFile>,
    pub links: Vec<Link>,
    /// Links that lead out of the project, and special files.
    pub skipped: Vec<String>,
}

/// Lists a library folder of the project `root`. Links are read, but never
/// followed.
pub(crate) fn list(root: &Path, library: &str) -> Result<Listed> {
    let folder = root.join(library);
    let found = walk(&folder, |_, name| {
        // Build tools keep caches with full paths here.
        name != ".cache" && name.rsplit('/').next() != Some(".git")
    })?;
    let mut out = Listed::default();
    for file in found.files {
        out.files.push(ProjectFile {
            path: format!("{library}/{}", file.relative),
            size: file.metadata.len(),
            source: file.path,
        });
    }
    for path in found.skipped {
        let place = format!("{library}/{path}");
        let target = fs::read_link(folder.join(&path)).ok();
        let target = target.as_deref().and_then(Path::to_str);
        match target {
            Some(target)
                if entry_path::check(&place).is_ok()
                    && link_destination(&place, target).is_some() =>
            {
                out.links.push(Link {
                    path,
                    target: target.to_owned(),
                });
            }
            _ => out.skipped.push(place),
        }
    }
    Ok(out)
}

/// The place in the project that a link leads to. `None` when it leads out of
/// the project, or is not written in the plain way: first any number of `..`,
/// then names. With this, the place does not depend on other links.
pub(crate) fn link_destination(place: &str, target: &str) -> Option<String> {
    let mut parts: Vec<&str> = place.split('/').collect();
    parts.pop()?;
    let mut names = false;
    for part in target.split('/') {
        if part == ".." {
            if names {
                return None;
            }
            parts.pop()?;
        } else {
            names = true;
            parts.push(part);
        }
    }
    let destination = parts.join("/");
    (names && target.len() <= 4096 && entry_path::check(&destination).is_ok())
        .then_some(destination)
}

/// Whether installed packages of another computer can work here. Many of them
/// hold programs for one system and processor.
pub(crate) fn fits_here(manifest: &Manifest, library: &Library) -> bool {
    manifest.source.os == std::env::consts::OS
        && manifest.source.arch == std::env::consts::ARCH
        && (cfg!(unix) || library.links.is_empty())
}

/// Whether the folder here has exactly the same files and links.
pub(crate) fn is_same(root: &Path, manifest: &Manifest, library: &Library) -> Result<bool> {
    let here = list(root, &library.path)?;
    let links = |links: &[Link]| links.iter().cloned().collect::<BTreeSet<_>>();
    if !here.skipped.is_empty() || links(&here.links) != links(&library.links) {
        return Ok(false);
    }
    let expected: BTreeMap<&str, (u64, &str)> = manifest
        .library_files(library)
        .filter_map(|(_, e)| Some((e.project_path()?, (e.size, e.sha256.as_str()))))
        .collect();
    let matches = |f: &ProjectFile| expected.get(f.path.as_str()).is_some_and(|e| e.0 == f.size);
    if here.files.len() != expected.len() || !here.files.iter().all(matches) {
        return Ok(false);
    }
    for file in &here.files {
        let hash = hash_file(&file.source).map_err(Error::io("read", &file.source))?;
        if expected[file.path.as_str()].1 != hash {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Writes library folders to new places. Nothing may be there yet, so nothing
/// can be overwritten, and links are made last, so no file can go through one.
pub(crate) fn write(bundle: &Bundle, places: &[(Library, PathBuf)]) -> Result<()> {
    if places.is_empty() {
        return Ok(());
    }
    let mut made = BTreeSet::new();
    for (_, place) in places {
        create_new_private_dir(place)?;
        usual_permissions(place)?;
        made.insert(place.clone());
    }
    let mut parent_of = |path: &Path| -> Result<()> {
        let Some(parent) = path.parent() else {
            return Ok(());
        };
        if !made.contains(parent) {
            fs::create_dir_all(parent).map_err(Error::io("create the folder", parent))?;
            made.insert(parent.to_path_buf());
        }
        Ok(())
    };
    bundle.read(|entry, data| {
        if entry.kind != EntryKind::Library {
            return Ok(());
        }
        let found = places.iter().find_map(|(library, folder)| {
            let place = entry.project_path()?.strip_prefix(library.path.as_str())?;
            Some(folder.join(place.strip_prefix('/')?))
        });
        let Some(path) = found else {
            return Ok(());
        };
        parent_of(&path)?;
        let mut file = File::create_new(&path).map_err(Error::io("create", &path))?;
        io::copy(data, &mut file).map_err(Error::io("write", &path))?;
        if entry.executable {
            make_executable(&file).map_err(Error::io("write", &path))?;
        }
        Ok(())
    })?;
    for (library, folder) in places {
        for link in &library.links {
            let path = folder.join(&link.path);
            parent_of(&path)?;
            make_link(&link.target, &path).map_err(Error::io("create the link", &path))?;
        }
    }
    Ok(())
}

/// The folder was made for the current user alone. Packages are not secret.
#[cfg(unix)]
fn usual_permissions(folder: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let probe = folder.join("mode");
    let mode = fs::create_dir(&probe)
        .and_then(|()| probe.metadata())
        .and_then(|m| fs::remove_dir(&probe).map(|()| m.permissions().mode()))
        .and_then(|mode| fs::set_permissions(folder, fs::Permissions::from_mode(mode & 0o777)));
    mode.map_err(Error::io("create the folder", folder))
}

#[cfg(not(unix))]
#[expect(clippy::unnecessary_wraps, reason = "the same as on Unix")]
fn usual_permissions(_: &Path) -> Result<()> {
    Ok(())
}

#[cfg(unix)]
fn make_executable(file: &File) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = file.metadata()?.permissions().mode() & 0o777;
    // Whoever can read a program may also run it.
    file.set_permissions(fs::Permissions::from_mode(mode | ((mode & 0o444) >> 2)))
}

#[cfg(not(unix))]
#[expect(clippy::unnecessary_wraps, reason = "the same as on Unix")]
fn make_executable(_: &File) -> io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn make_link(target: &str, path: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, path)
}

/// Never needed, because `fits_here` refuses such libraries.
#[cfg(not(unix))]
fn make_link(_: &str, _: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_stay_in_the_project() {
        let place = "web/node_modules/.bin/vite";
        for (target, expected) in [
            ("../vite/bin/vite.js", "web/node_modules/vite/bin/vite.js"),
            ("x", "web/node_modules/.bin/x"),
            ("../../../packages/a", "packages/a"),
        ] {
            assert_eq!(link_destination(place, target).as_deref(), Some(expected));
        }
        for target in [
            "",
            "/etc/passwd",
            "../../../../x",
            "../../..",
            "..",
            "a/../../x",
            "a//b",
            "./a",
            "a/",
            "../../../.git/hooks/x",
            "../../../.GIT/config",
            "C:/x",
            "..\\..\\x",
            "a\0b",
        ] {
            assert_eq!(link_destination(place, target), None, "{target:?}");
        }
    }

    #[test]
    fn knows_library_folders() {
        assert!(is_library_folder("node_modules"));
        assert!(is_library_folder("a/b/Pods"));
        assert!(!is_library_folder(".claude"));
        assert!(!is_library_folder("node_modules/a"));
    }
}
