//! The private folder where backups and unfinished work are kept.

use std::path::{Path, PathBuf};

use crate::{APP_NAME, Error, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateDir(PathBuf);

impl StateDir {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self(path.into())
    }

    /// `CARRYON_STATE_DIR`, or the usual place of the system.
    pub fn from_env() -> Result<Self> {
        let variable = |name: &str| {
            std::env::var_os(name)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        if let Some(path) = variable(&format!("{}_STATE_DIR", APP_NAME.to_uppercase())) {
            return Ok(Self(path));
        }
        let home = || std::env::home_dir().ok_or(Error::NoHomeDirectory);
        let parent = if cfg!(windows) {
            variable("LOCALAPPDATA").map_or_else(|| home().map(|h| h.join("AppData/Local")), Ok)?
        } else if cfg!(target_os = "macos") {
            home()?.join("Library/Application Support")
        } else {
            variable("XDG_STATE_HOME").map_or_else(|| home().map(|h| h.join(".local/state")), Ok)?
        };
        Ok(Self(parent.join(APP_NAME)))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}
