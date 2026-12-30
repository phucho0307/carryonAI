//! The description of a bundle, stored in it as its first file.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::agent::AgentKind;
use crate::git::Remote;
use crate::paths::PathStyle;
use crate::runtime::Runtimes;

pub const FORMAT_VERSION: u32 = 1;
pub const MANIFEST_NAME: &str = "manifest.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub format_version: u32,
    pub tool_version: String,
    pub created_at: Timestamp,
    pub source: Source,
    pub git: GitInfo,
    pub agents: Vec<AgentInfo>,
    pub runtimes: Runtimes,
    /// Every other file in the bundle, in the order they are stored.
    pub entries: Vec<Entry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Source {
    pub os: String,
    pub path_style: PathStyle,
    pub project_name: String,
    pub project_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitInfo {
    /// `None` when the repository has no commits.
    pub head: Option<String>,
    /// `None` when no branch was checked out.
    pub branch: Option<String>,
    pub remote: Option<Remote>,
    pub commits: Commits,
    /// Commits that the Git bundle builds on. They must come from the remote.
    pub requires: Vec<String>,
}

/// Which commits the Git bundle holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Commits {
    /// There is no Git bundle, because the remote has everything.
    None,
    /// The commits of the current branch that the remote does not have.
    Unpushed,
    /// Every branch and tag.
    Full,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentInfo {
    pub agent: AgentKind,
    pub sessions: Vec<SessionInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: String,
    /// Folder in the project where the chat was started. Empty for the root.
    pub folder: String,
    /// The transcript first, then any other files of the chat.
    pub entries: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub path: String,
    pub kind: EntryKind,
    pub size: u64,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub executable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EntryKind {
    GitBundle,
    StagedPatch,
    UnstagedPatch,
    Untracked,
    Env,
    /// Asked for with `--include`.
    Included,
    Session,
    Memory,
}
