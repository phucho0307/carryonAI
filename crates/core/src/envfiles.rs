//! Finds env files. Only names and sizes are read here, never contents.

use std::collections::BTreeSet;
use std::path::PathBuf;

use serde::Serialize;

use crate::Result;
use crate::fsutil::walk;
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

#[derive(Debug, Default)]
pub(crate) struct EnvScan {
    pub files: Vec<ProjectFile>,
    /// Untracked links and special files, which are never followed.
    pub links: Vec<String>,
    /// Every other regular file that was seen.
    pub others: Vec<ProjectFile>,
}

pub(crate) fn is_env_name(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    name == ".env" || name.starts_with(".env.")
}

/// Finds every env file that Git does not track, ignored or not.
pub(crate) fn find(project: &Project, tracked: &BTreeSet<String>) -> Result<EnvScan> {
    let found = walk(&project.root, |path, relative| {
        let name = relative.rsplit('/').next().unwrap_or(relative);
        !SKIPPED_FOLDERS.contains(&name)
            // Another repository, a submodule, or a virtual environment.
            && !path.join(".git").exists()
            && !path.join("pyvenv.cfg").exists()
    })?;
    let mut out = EnvScan::default();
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
    Ok(out)
}
