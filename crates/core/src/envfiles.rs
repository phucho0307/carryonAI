//! Finds env files and other files that Git does not know. Only names and sizes
//! are read here, never contents.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::Result;
use crate::fsutil::walk;
use crate::library::{self, LibraryFolder, is_library};
use crate::project::Project;

/// Folders that hold installed or generated files.
const SKIPPED_FOLDERS: &[&str] = &[
    ".git",
    "node_modules",
    "bower_components",
    ".venv",
    "venv",
    "virtualenv",
    "site-packages",
    "__pycache__",
    ".tox",
    ".nox",
    "target",
    "dist",
    "build",
    "out",
    ".next",
    ".nuxt",
    ".output",
    ".svelte-kit",
    ".turbo",
    ".cache",
    ".gradle",
    "coverage",
];

/// A file in the project that is copied as it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProjectFile {
    /// Location in the project, with `/` separators.
    pub path: String,
    pub size: u64,
    #[serde(skip)]
    pub(crate) source: PathBuf,
}

/// How much of the project to look at.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Depth {
    /// Also look in folders with generated files.
    pub everything: bool,
    /// Also list installed packages.
    pub libraries: bool,
}

#[derive(Debug, Default)]
pub(crate) struct EnvScan {
    pub files: Vec<ProjectFile>,
    /// Untracked links and special files, which are never followed.
    pub links: Vec<String>,
    /// Every other regular file that was seen.
    pub others: Vec<ProjectFile>,
    pub empty: Vec<String>,
    pub libraries: Vec<LibraryFolder>,
    /// Links in libraries that lead out of the project.
    pub library_links: Vec<String>,
    pub left_out: LeftOut,
}

/// Folders that are never copied.
#[derive(Debug, Default)]
pub(crate) struct LeftOut {
    /// They only work in the place where they were made, so they are made again.
    pub environments: Vec<String>,
    /// Tools fill them again by themselves.
    pub caches: Vec<String>,
    pub repositories: Vec<String>,
}

pub(crate) fn is_env_name(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    name == ".env" || name.starts_with(".env.")
}

/// Finds every env file that Git does not track, ignored or not, and all other
/// files that `depth` asks for.
pub(crate) fn find(project: &Project, tracked: &BTreeSet<String>, depth: Depth) -> Result<EnvScan> {
    let mut left_out = LeftOut::default();
    let mut libraries = Vec::new();
    let has_tracked = |folder: &str| {
        let inside = format!("{folder}/");
        let mut next = tracked.range(inside.clone()..);
        next.next().is_some_and(|t| t.starts_with(&inside))
    };
    let found = walk(&project.root, |path, relative| {
        let name = relative.rsplit('/').next().unwrap_or(relative);
        if name == ".git" {
            return false;
        }
        let kind = if path.join(".git").exists() {
            // Another repository, or a submodule.
            &mut left_out.repositories
        } else if (path.join("pyvenv.cfg").exists() || path.join("conda-meta").is_dir())
            && !has_tracked(relative)
        {
            &mut left_out.environments
        } else if !depth.everything {
            return !SKIPPED_FOLDERS.contains(&name);
        } else if has_tracked(relative) {
            return true;
        } else if is_library(path, relative) {
            &mut libraries
        } else if name == "__pycache__" || is_cache(path) {
            &mut left_out.caches
        } else {
            return true;
        };
        kind.push(relative.to_owned());
        false
    })?;
    let mut out = EnvScan {
        empty: found.empty,
        left_out,
        ..EnvScan::default()
    };
    for file in found.files {
        let file = ProjectFile {
            size: file.metadata.len(),
            path: file.relative,
            source: file.path,
        };
        if is_env_name(&file.path) && !tracked.contains(&file.path) {
            out.files.push(file);
        } else {
            out.others.push(file);
        }
    }
    out.links = found
        .skipped
        .into_iter()
        .filter(|p| !tracked.contains(p))
        .collect();
    if depth.libraries {
        libraries.sort();
        for path in libraries {
            let listed = library::list(&project.root, &path)?;
            out.library_links.extend(listed.skipped);
            out.libraries.push(LibraryFolder {
                path,
                size: 0,
                files: 0,
                contents: listed.files,
                links: listed.links,
            });
        }
    }
    Ok(out)
}

/// Tools mark their caches with this file, so that backups can leave them out.
/// See <https://bford.info/cachedir/>.
fn is_cache(folder: &Path) -> bool {
    const SIGNATURE: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";
    let mut start = Vec::new();
    File::open(folder.join("CACHEDIR.TAG"))
        .and_then(|f| f.take(SIGNATURE.len() as u64).read_to_end(&mut start))
        .is_ok_and(|_| start == SIGNATURE)
}
