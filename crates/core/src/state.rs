//! The private folder where backups and unfinished work are kept.

use std::fs::{self, File, TryLockError};
use std::path::{Path, PathBuf};

use jiff::Timestamp;

use crate::fsutil::{create_private_dir, remove_all};
use crate::hash::{hash_text, hex};
use crate::journal::{JOURNAL, Journal};
use crate::project::canonical;
use crate::{APP_NAME, Error, Result};

/// How many finished unpacks can be undone.
const KEPT: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateDir {
    path: PathBuf,
    /// Downloaded tools.
    tools: PathBuf,
}

impl StateDir {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let tools = path.join("tools");
        Self { path, tools }
    }

    /// `CARRYON_STATE_DIR`, or the usual place of the system.
    pub fn from_env() -> Result<Self> {
        let variable = |name: &str| {
            std::env::var_os(name)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        if let Some(path) = variable(&format!("{}_STATE_DIR", APP_NAME.to_uppercase())) {
            return Ok(Self::new(path));
        }
        let home = || std::env::home_dir().ok_or(Error::NoHomeDirectory);
        let parent = if cfg!(windows) {
            variable("LOCALAPPDATA").map_or_else(|| home().map(|h| h.join("AppData/Local")), Ok)?
        } else if cfg!(target_os = "macos") {
            home()?.join("Library/Application Support")
        } else {
            variable("XDG_STATE_HOME").map_or_else(|| home().map(|h| h.join(".local/state")), Ok)?
        };
        let mut state = Self::new(parent.join(APP_NAME));
        if cfg!(target_os = "macos") {
            // The usual place has a space in it, which some tools cannot handle.
            state.tools = home()?.join(".local/share").join(APP_NAME).join("tools");
        }
        Ok(state)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn tools(&self) -> &Path {
        &self.tools
    }

    /// Where a project's needs are remembered.
    pub(crate) fn record(&self, project: &Path) -> PathBuf {
        let name = hash_text(&project.to_string_lossy());
        self.path.join("projects").join(format!("{name}.json"))
    }

    /// A file for data that is on its way. Only the current user can open it,
    /// and the system deletes it, even after a crash.
    pub(crate) fn unnamed_file(&self) -> Result<File> {
        create_private_dir(&self.path)?;
        tempfile::tempfile_in(&self.path).map_err(Error::io("create a file in", &self.path))
    }

    /// Whether an unpack stopped halfway. Changes nothing.
    pub(crate) fn is_interrupted(&self) -> Result<bool> {
        let unpacks = self.path.join("unpacks");
        let Ok(entries) = fs::read_dir(&unpacks) else {
            return Ok(false);
        };
        for entry in entries.flatten() {
            let dir = entry.path();
            if dir.join(JOURNAL).exists() && !Journal::load(&dir)?.finished {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Makes sure that no other command changes anything at the same time.
    pub(crate) fn lock(&self) -> Result<Locked> {
        create_private_dir(&self.path)?;
        let root = canonical(&self.path)?;
        make_private(&root)?;
        let path = root.join("lock");
        let mut options = File::options();
        options.create(true).truncate(false).write(true);
        let lock = options.open(&path).map_err(Error::io("open", &path))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(Error::Busy),
            Err(TryLockError::Error(e)) => return Err(Error::io("lock", path)(e)),
        }
        let unpacks = root.join("unpacks");
        create_private_dir(&unpacks)?;
        Ok(Locked { unpacks, lock })
    }
}

/// The folder can exist already, with other permissions.
#[cfg(unix)]
fn make_private(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::Permissions::from_mode(0o700);
    fs::set_permissions(path, mode).map_err(Error::io("protect", path))
}

#[cfg(not(unix))]
#[expect(clippy::unnecessary_wraps, reason = "the same as on Unix")]
fn make_private(_: &Path) -> Result<()> {
    // The usual place is inside the profile, which others cannot read.
    Ok(())
}

/// The state folder while nobody else can use it.
#[derive(Debug)]
pub(crate) struct Locked {
    unpacks: PathBuf,
    lock: File,
}

impl Drop for Locked {
    fn drop(&mut self) {
        // Closing the file is not enough while a program that was just started
        // still has a copy of it.
        let _ = self.lock.unlock();
    }
}

impl Locked {
    /// All journals, oldest first. Folders without one are left over from an
    /// unpack that stopped before it changed anything, and are deleted.
    pub fn journals(&self) -> Result<Vec<(PathBuf, Journal)>> {
        let mut out = Vec::new();
        let entries = fs::read_dir(&self.unpacks);
        for entry in entries.map_err(Error::io("read the folder", &self.unpacks))? {
            let path = entry
                .map_err(Error::io("read the folder", &self.unpacks))?
                .path();
            if path.join(JOURNAL).exists() {
                let journal = Journal::load(&path)?;
                out.push((path, journal));
            } else {
                remove_all(&path)?;
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(out)
    }

    /// Makes the folder for a new unpack. Its name sorts by time.
    pub fn begin(&self) -> Result<(String, PathBuf)> {
        if self.journals()?.iter().any(|(_, j)| !j.finished) {
            return Err(Error::Interrupted);
        }
        let mut random = [0; 4];
        getrandom::fill(&mut random).map_err(|_| Error::NoRandomness)?;
        let time = Timestamp::now().strftime("%Y%m%d-%H%M%S");
        let id = format!("{time}-{}", hex(&random));
        let dir = self.unpacks.join(&id);
        for name in ["new", "backup"] {
            create_private_dir(&dir.join(name))?;
        }
        Ok((id, dir))
    }

    /// Deletes the oldest backups.
    pub fn prune(&self) -> Result<()> {
        let journals = self.journals()?;
        for (dir, journal) in journals.iter().rev().skip(KEPT) {
            journal.forget();
            remove_all(dir)?;
        }
        Ok(())
    }
}
