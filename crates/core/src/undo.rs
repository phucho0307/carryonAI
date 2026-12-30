//! Takes back an unpack.

use std::path::PathBuf;

use jiff::Timestamp;

use crate::fsutil::remove_all;
use crate::journal::{Journal, Step};
use crate::state::{Locked, StateDir};
use crate::{Error, Result};

/// An unpack that can be taken back.
#[derive(Debug)]
pub struct Undo {
    pub id: String,
    pub created_at: Timestamp,
    pub target: PathBuf,
    /// It stopped halfway, for example because the computer was turned off.
    pub interrupted: bool,
    /// The project folder is deleted, because the unpack made it.
    pub deletes_project: bool,
    /// The code goes back to how it was.
    pub reverts_code: bool,
    /// Files that are deleted, apart from a new project.
    pub deletes: Vec<PathBuf>,
    /// Files that get their old contents back.
    pub restores: Vec<PathBuf>,
    dir: PathBuf,
    journal: Journal,
    /// What is known about the needs of the project.
    record: PathBuf,
    /// Held until the end.
    _locked: Locked,
}

/// Finds the last unpack, or the one with this name. Changes nothing.
pub fn find(state: &StateDir, id: Option<&str>) -> Result<Undo> {
    if !state.path().exists() {
        return Err(Error::NothingToUndo);
    }
    let locked = state.lock()?;
    let mut journals = locked.journals()?;
    let (dir, journal) = match id {
        Some(id) => journals
            .into_iter()
            .find(|(_, j)| j.id == id)
            .ok_or_else(|| Error::UnknownUnpack(id.to_owned()))?,
        None => journals.pop().ok_or(Error::NothingToUndo)?,
    };
    let mut undo = Undo {
        id: journal.id.clone(),
        created_at: journal.created_at,
        target: journal.target.clone(),
        interrupted: !journal.finished,
        deletes_project: false,
        reverts_code: false,
        deletes: Vec::new(),
        restores: Vec::new(),
        dir,
        record: state.record(&journal.target),
        journal,
        _locked: locked,
    };
    for step in &undo.journal.steps {
        match step {
            Step::CreateDir { .. } => {}
            Step::WriteFile(write) => {
                let path = write.base.join(&write.place);
                match write.before {
                    Some(_) => undo.restores.push(path),
                    None => undo.deletes.push(path),
                }
            }
            Step::SwapLibrary(swap) => match swap.replaces {
                true => undo.restores.push(swap.path.clone()),
                false => undo.deletes.push(swap.path.clone()),
            },
            Step::InstallFolder(install) => match install.old {
                Some(_) => undo.restores.push(install.path.clone()),
                None => undo.deletes.push(install.path.clone()),
            },
            Step::RemoveFile { base, place, .. } => undo.restores.push(base.join(place)),
            Step::CreateProject { .. } => undo.deletes_project = true,
            Step::UpdateRepo { .. } => undo.reverts_code = true,
        }
    }
    Ok(undo)
}

impl Undo {
    /// Puts everything back. Refuses, without changing anything, when
    /// something was edited since the unpack. The backup is deleted after.
    pub fn run(mut self) -> Result<()> {
        self.journal.undo(&self.dir)?;
        crate::setup::forget(&self.record, &self.dir)?;
        remove_all(&self.dir)
    }
}
