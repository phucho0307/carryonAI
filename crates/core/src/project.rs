use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::git::Git;
use crate::paths::{PathStyle, relative_to, strip_verbatim};
use crate::{Error, Result};

/// The folder being moved: the top of the Git repository, or the given folder
/// when there is no repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Project {
    pub name: String,
    /// Absolute, with links resolved.
    pub root: PathBuf,
    #[serde(skip)]
    root_text: String,
}

impl Project {
    /// Finds the project that contains `path`. The Git error is returned next
    /// to the project, because a scan is still useful without a repository.
    pub fn open(path: &Path) -> Result<(Self, Result<Git>)> {
        let dir = canonical(path)?;
        if !dir.is_dir() {
            return Err(Error::NotADirectory(dir));
        }
        let git = Git::open(&dir);
        let root = match &git {
            Ok(git) => git.root().to_path_buf(),
            Err(_) => dir,
        };
        Ok((Self::at(root)?, git))
    }

    fn at(root: PathBuf) -> Result<Self> {
        let root_text = root
            .to_str()
            .ok_or_else(|| Error::NonUnicodePath(root.clone()))?
            .to_owned();
        let name = root
            .file_name()
            .map_or_else(|| "project".into(), |n| n.to_string_lossy().into_owned());
        Ok(Self {
            name,
            root,
            root_text,
        })
    }

    pub fn root_text(&self) -> &str {
        &self.root_text
    }

    /// Where a path recorded on this computer lies inside the project.
    pub(crate) fn locate(&self, recorded: &str) -> Option<String> {
        relative_to(&self.root_text, recorded, PathStyle::host())
    }
}

/// An absolute path with links resolved, in the form other programs use.
pub(crate) fn canonical(path: &Path) -> Result<PathBuf> {
    let full = fs::canonicalize(path).map_err(Error::io("open", path))?;
    Ok(match full.to_str() {
        Some(text) => PathBuf::from(strip_verbatim(text)),
        None => full,
    })
}
