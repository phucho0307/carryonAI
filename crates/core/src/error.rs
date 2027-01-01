use std::io;
use std::path::{Path, PathBuf};

use crate::APP_NAME;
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
         Run 'git fetch --unshallow' first, or pack with --light"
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
    #[error("there are {found} or more files, but the limit is {limit}")]
    TooManyEntries { found: usize, limit: usize },
    #[error("there are {found} or more bytes, but the limit is {limit}")]
    TooLarge { found: u64, limit: u64 },
    #[error("a passphrase needs at least {0} characters")]
    PassphraseTooShort(usize),
    #[error("this computer could not provide secure random numbers")]
    NoRandomness,
    #[error("{} is not a {APP_NAME} file", .0.display())]
    NotABundle(PathBuf),
    #[error("the passphrase is wrong")]
    WrongPassphrase,
    #[error("the file is damaged or incomplete. Copy it again")]
    DamagedBundle(#[source] io::Error),
    #[error("the file was refused because it is not safe: {0}")]
    UnsafeBundle(String),
    #[error(
        "the file was made by a newer version of {APP_NAME} (format {found}, but this version \
         reads up to {supported}). Update {APP_NAME} first"
    )]
    NewerFormat { found: u32, supported: u32 },
    #[error("{} is a folder with other files in it. Choose a new folder", .0.display())]
    TargetNotARepository(PathBuf),
    #[error("{} is inside the repository {}. Use that folder", target.display(), root.display())]
    TargetInsideRepository { target: PathBuf, root: PathBuf },
    #[error("{} does not exist, and without the code there is nothing to create", .0.display())]
    TargetMissing(PathBuf),
    #[error(
        "the target has changes of its own: {0}. Commit them or run 'git stash -u' there first, \
         or use --no-code to bring only chats and env files"
    )]
    TargetNotClean(String),
    #[error("the target uses a sparse checkout, which is not supported")]
    TargetSparse,
    #[error("the target is a different repository")]
    DifferentRepository,
    #[error(
        "the target does not have the commits that these changes build on. Run 'git fetch' there first"
    )]
    TargetNeedsFetch,
    #[error(
        "the target's branch '{0}' has commits that the other computer did not have. Merge them \
         yourself, or use --no-code to bring only chats and env files"
    )]
    TargetHasOtherCommits(String),
    #[error("the target has a branch whose name is too close to '{0}'. Rename one of them")]
    BranchNameTaken(String),
    #[error("the branch '{0}' is in use in another worktree of the target")]
    BranchInUse(String),
    #[error("the target is on a commit without a branch. Create a branch for it first")]
    HeadWouldBeLost,
    #[error(
        "these files are already there and different: {0}. Move them away, or add --replace to back them up and replace them"
    )]
    FilesInTheWay(String),
    #[error("{} is a link. Nothing is ever written through links", .0.display())]
    LinkInTheWay(PathBuf),
    #[error("{} is in the way", .0.display())]
    InTheWay(PathBuf),
    #[error(
        "the repository at the remote does not have the commits that these changes build on. \
         Push them from the other computer, or pack again without --light"
    )]
    RemoteLacksCommits,
    #[error("another {APP_NAME} command is running")]
    Busy,
    #[error("it was stopped")]
    Cancelled,
    #[error(
        "an earlier unpack was interrupted. Run '{APP_NAME} undo' first, which puts everything \
         back as it was"
    )]
    Interrupted,
    #[error(
        "{reason}. Not everything could be put back: {source}. Solve that, then run \
         '{APP_NAME} undo {id}'"
    )]
    RollbackFailed {
        id: String,
        reason: Box<Error>,
        source: Box<Error>,
    },
    #[error("there is nothing to undo")]
    NothingToUndo,
    #[error("there is no backup with the name '{0}'")]
    UnknownUnpack(String),
    #[error("these changed after the unpack, so nothing was undone: {0}")]
    EditedSince(String),
    #[error("{} cannot be read. It may be damaged or from a newer version", .0.display())]
    JournalUnreadable(PathBuf),
    #[error("could not download {url}: {reason}")]
    Download { url: String, reason: &'static str },
    #[error("{0} was not found on this computer")]
    ProgramMissing(String),
    #[error("{0} stopped with an error. Its message is above")]
    ProgramFailed(String),
    #[error("{0} is not a Python environment, so it is not replaced")]
    NotAnEnvironment(String),
    #[error("there is no project from {APP_NAME} in this folder")]
    NoSetup,
    #[error("this computer is not connected to a network")]
    NoNetwork,
    #[error("the number from '{APP_NAME} send' has 6 digits")]
    InvalidNumber,
    #[error("this is not the number on the other computer")]
    WrongNumber,
    #[error(
        "the number was wrong too often, so it does not work any more. Nothing was sent. Run \
         '{APP_NAME} send' again to get a new one"
    )]
    TooManyTries,
    #[error(
        "the other computer is not in the same network. Connect both to the same Wi-Fi, and try \
         again"
    )]
    OtherNetwork,
    #[error(
        "the other computer did not answer. Check that both are in the same Wi-Fi, that \
         '{APP_NAME} send' still runs there, and that its firewall lets {APP_NAME} through. Guest \
         networks often keep computers apart. If nothing helps, add --from with the address that \
         the other computer shows"
    )]
    Unreachable,
    #[error(
        "several computers in this network are sending. Add --from with the address that the \
         right one shows"
    )]
    SeveralSenders,
    #[error("the connection to the other computer ended")]
    ConnectionLost,
    #[error("the other computer said no")]
    Refused,
    #[error("the other computer is already sending to someone else")]
    AlreadySending,
    #[error("nobody used the number in time")]
    NumberExpired,
    #[error("the encrypted connection could not be set up")]
    Encryption,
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
