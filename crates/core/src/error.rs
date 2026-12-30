use std::io;
use std::path::{Path, PathBuf};

use crate::git::GitOperation;

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("could not {action} {}", path.display())]
    Io {
        action: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{} is not a folder", .0.display())]
    NotADirectory(PathBuf),
    #[error("{} is not valid Unicode, which is not supported", .0.display())]
    NonUnicodePath(PathBuf),
    #[error("could not find your home folder")]
    NoHomeDirectory,
    #[error("Git is not installed or not on your PATH")]
    GitNotInstalled,
    #[error("{} is not inside a Git repository", .0.display())]
    NotARepository(PathBuf),
    #[error("{} is a bare Git repository, which has no working files", .0.display())]
    BareRepository(PathBuf),
    #[error("Git could not {action}: {stderr}")]
    GitFailed {
        action: &'static str,
        stderr: String,
    },
    #[error("Git returned output that could not be understood while trying to {0}")]
    GitOutput(&'static str),
    #[error("a {0} is in progress. Finish or abort it first")]
    OperationInProgress(GitOperation),
    #[error("these files have unresolved conflicts: {0}. Resolve them first")]
    UnmergedFiles(String),
    #[error(
        "this is a shallow clone, so part of the history is missing here. \
         Run 'git fetch --unshallow' first"
    )]
    ShallowRepository,
    #[error("'{0}' is not a valid file pattern")]
    InvalidPattern(String),
    #[error("the project changed after the list was made. Run the command again")]
    ChangedSincePlan,
    #[error("{} changed while it was being packed. Run the command again", .0.display())]
    ChangedWhilePacking(PathBuf),
    #[error("{} already exists", .0.display())]
    OutputExists(PathBuf),
    #[error("the file name '{0}' does not work on every system")]
    InvalidEntryName(String),
    #[error("there are {found} files to pack, but the limit is {limit}")]
    TooManyEntries { found: usize, limit: usize },
    #[error("there are {found} bytes to pack, but the limit is {limit}")]
    TooLarge { found: u64, limit: u64 },
    #[error("a passphrase needs at least {0} characters")]
    PassphraseTooShort(usize),
    #[error("this computer could not provide secure random numbers")]
    NoRandomness,
    #[error("could not write the bundle")]
    WriteBundle(#[source] io::Error),
}

impl Error {
    pub(crate) fn io(
        action: &'static str,
        path: impl AsRef<Path>,
    ) -> impl FnOnce(io::Error) -> Self {
        let path = path.as_ref().to_path_buf();
        move |source| Self::Io {
            action,
            path,
            source,
        }
    }
}
