//! Support for the chat tools whose sessions can be moved.

mod claude;
mod codex;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::entry_path;
use crate::manifest::SessionInfo;
use crate::project::Project;
use crate::rewrite::Fields;
use crate::warning::{Warning, WarningCode, list};
use crate::{Error, Result};

pub use claude::ClaudeCodeAdapter;
pub use codex::CodexAdapter;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgentKind {
    ClaudeCode,
    Codex,
}

impl fmt::Display for AgentKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex",
        })
    }
}

impl AgentKind {
    /// Whether the files of a chat are exactly where this tool puts them.
    pub(crate) fn valid_entries(self, session: &SessionInfo) -> bool {
        match self {
            Self::ClaudeCode => claude::valid_entries(session),
            Self::Codex => codex::valid_entries(session),
        }
    }
}

pub(crate) fn valid_memory_entry(path: &str) -> bool {
    path.strip_prefix(claude::MEMORY)
        .is_some_and(|p| !p.is_empty())
}

/// One chat. Holds facts about it, never its title or contents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Session {
    pub id: String,
    /// Folder the chat was started in, inside the project. Empty for the root.
    pub folder: String,
    pub first_activity: Option<Timestamp>,
    pub last_activity: Option<Timestamp>,
    pub messages: u64,
    /// Lines that are not valid JSON. They are kept exactly as they are.
    pub malformed_lines: u64,
    /// Size of all files of this chat, uncompressed.
    pub size: u64,
    /// Subagent transcripts and saved tool results.
    pub extra_files: usize,
    /// The chat changed in the last 60 seconds.
    pub may_be_running: bool,
    #[serde(skip)]
    pub(crate) files: Vec<AgentFile>,
}

/// A file on this computer and its name in a bundle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentFile {
    pub path: String,
    pub size: u64,
    #[serde(skip)]
    pub(crate) source: PathBuf,
    /// The source is compressed with zstd; `size` is the uncompressed size.
    #[serde(skip)]
    pub(crate) compressed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Discovery {
    pub agent: AgentKind,
    pub sessions: Vec<Session>,
    /// Notes the tool keeps about the project and loads into new chats.
    pub memory: Vec<AgentFile>,
    #[serde(skip)]
    pub(crate) warnings: Vec<Warning>,
}

impl Discovery {
    fn new(agent: AgentKind) -> Self {
        Self {
            agent,
            sessions: Vec::new(),
            memory: Vec::new(),
            warnings: Vec::new(),
        }
    }

    fn warn(&mut self, code: WarningCode, message: String) {
        self.warnings.push(Warning::new(code, message));
    }

    /// Leaves out files that could not be created on every system.
    fn drop_bad_names(&mut self) {
        let mut used = BTreeSet::new();
        let mut dropped = Vec::new();
        let mut keep = |file: &AgentFile| {
            let good = entry_path::check(&file.path).is_ok()
                && used.insert(entry_path::collision_key(&file.path));
            if !good {
                let name = file.path.rsplit('/').next().unwrap_or(&file.path);
                dropped.push(name.to_owned());
            }
            good
        };
        self.sessions.retain_mut(|session| {
            // The first file is the transcript.
            if !session.files.first().is_some_and(&mut keep) {
                return false;
            }
            let mut first = true;
            session
                .files
                .retain(|f| std::mem::take(&mut first) || keep(f));
            session.extra_files = session.files.len() - 1;
            session.size = session.files.iter().map(|f| f.size).sum();
            true
        });
        self.memory.retain(&mut keep);
        if !dropped.is_empty() {
            let message = format!(
                "These {} files are not included, because their names do not work on every \
                 system: {}.",
                self.agent,
                list(&dropped)
            );
            self.warn(WarningCode::SessionFilesSkipped, message);
        }
    }

    fn finish(mut self) -> Self {
        self.drop_bad_names();
        self.sessions
            .sort_by(|a, b| (b.last_activity, &b.id).cmp(&(a.last_activity, &a.id)));
        let agent = self.agent;
        let ids = |f: fn(&Session) -> bool| -> Vec<String> {
            let found = self.sessions.iter().filter(|s| f(s));
            found.map(|s| s.id.clone()).collect()
        };
        let running = ids(|s| s.may_be_running);
        let malformed = ids(|s| s.malformed_lines > 0);
        for id in running {
            self.warn(
                WarningCode::SessionMayBeRunning,
                format!(
                    "{agent} chat {id} changed in the last 60 seconds. Close it first, or its \
                     newest messages may be missing."
                ),
            );
        }
        for id in malformed {
            self.warn(
                WarningCode::SessionMalformedLines,
                format!("{agent} chat {id} has damaged lines. They are kept unchanged."),
            );
        }
        self
    }

    pub fn size(&self) -> u64 {
        let sessions = self.sessions.iter().map(|s| s.size);
        sessions.chain(self.memory.iter().map(|m| m.size)).sum()
    }
}

/// A chat tool whose sessions can be found and moved.
pub trait AgentAdapter {
    fn kind(&self) -> AgentKind;

    /// Finds the chats of `project`. `excluded` lists folders inside the
    /// project that belong to something else, such as other Git worktrees.
    fn discover(&self, project: &Project, excluded: &[PathBuf]) -> Result<Discovery>;

    /// The folder this tool keeps its data in.
    fn root(&self) -> &Path;

    /// The fields of its files that hold paths and chat ids.
    fn fields(&self) -> Fields;

    /// Where a file from a bundle belongs, below `root`. `project` is the
    /// project folder on this computer and `id` the id the chat will have.
    /// `None` when the file cannot be stored for this chat.
    fn destination(
        &self,
        project: &str,
        session: &SessionInfo,
        entry: &str,
        id: &str,
    ) -> Option<String>;

    /// The files of tools that find a chat by its id alone, by id. Such a tool
    /// must not get a second file with the same id.
    fn stored(&self) -> Result<BTreeMap<String, String>> {
        Ok(BTreeMap::new())
    }

    /// Where a memory file from a bundle belongs, below `root`.
    fn memory_destination(&self, _project: &str, _entry: &str) -> Option<String> {
        None
    }
}

/// Where each chat tool keeps its data.
#[derive(Debug, Clone)]
pub struct AgentRoots {
    pub claude: PathBuf,
    pub codex: PathBuf,
}

impl AgentRoots {
    /// Uses `CLAUDE_CONFIG_DIR` and `CODEX_HOME`, then the usual places.
    pub fn from_env() -> Result<Self> {
        let root = |variable: &str, folder: &str| {
            std::env::var_os(variable)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .or_else(|| std::env::home_dir().map(|home| home.join(folder)))
                .ok_or(Error::NoHomeDirectory)
        };
        Ok(Self {
            claude: root("CLAUDE_CONFIG_DIR", ".claude")?,
            codex: root("CODEX_HOME", ".codex")?,
        })
    }

    pub fn adapters(&self) -> Vec<Box<dyn AgentAdapter>> {
        vec![
            Box::new(ClaudeCodeAdapter::new(&self.claude)),
            Box::new(CodexAdapter::new(&self.codex)),
        ]
    }
}

/// Activity collected while reading a transcript line by line.
#[derive(Default)]
struct Activity {
    first: Option<Timestamp>,
    last: Option<Timestamp>,
    messages: u64,
    malformed: u64,
}

impl Activity {
    fn saw(&mut self, timestamp: Option<&str>) {
        // Parsing also keeps arbitrary file text out of reports.
        if let Some(t) = timestamp.and_then(|t| t.parse::<Timestamp>().ok()) {
            self.first = Some(self.first.map_or(t, |f| f.min(t)));
            self.last = Some(self.last.map_or(t, |l| l.max(t)));
        }
    }
}

fn modified(metadata: &std::fs::Metadata) -> SystemTime {
    metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH)
}

fn is_excluded(project: &Project, folder: &str, excluded: &[PathBuf]) -> bool {
    let path = project.root.join(folder);
    excluded.iter().any(|e| path.starts_with(e))
}
