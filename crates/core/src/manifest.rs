//! The description of a bundle, stored in it as its first file.

use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::agent::{AgentKind, valid_memory_entry};
use crate::entry_path::{self, collision_key};
use crate::envfiles::is_env_name;
use crate::git::Remote;
use crate::library::{self, is_library_folder};
use crate::paths::PathStyle;
use crate::python::Environment;
use crate::remote;
use crate::runtime::{Runtimes, is_known_install, is_known_manager, is_known_program};
use crate::select::is_login_name;

pub const FORMAT_VERSION: u32 = 2;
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
    /// Folders with installed packages.
    #[serde(default)]
    pub libraries: Vec<Library>,
    /// Folders in the project that are empty.
    #[serde(default)]
    pub folders: Vec<String>,
    /// Python environments, which are made again.
    #[serde(default)]
    pub environments: Vec<Environment>,
    /// Every other file in the bundle, in the order they are stored.
    pub entries: Vec<Entry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Source {
    pub os: String,
    /// The kind of processor, such as `aarch64`.
    #[serde(default)]
    pub arch: String,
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
    /// The first commits of the history, to recognize the same repository.
    pub roots: Vec<String>,
    /// The newest commits of the current branch in the Git bundle, at most
    /// `MAX_NEWEST`. Shows which commits are new without unpacking anything.
    pub newest: Vec<String>,
    /// Every branch and tag, when the Git bundle holds all of them.
    pub refs: Vec<GitRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitRef {
    /// Starts with `refs/heads/` or `refs/tags/`.
    pub name: String,
    pub id: String,
}

/// Few enough for one command line on every system.
pub(crate) const MAX_NEWEST: usize = 500;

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

/// A folder with installed packages, such as `web/node_modules`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Library {
    pub path: String,
    /// Links are only allowed here. They are listed instead of stored, and
    /// always lead to a place in the project.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<Link>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Link {
    /// Location in the library folder.
    pub path: String,
    /// Relative to the folder that the link is in.
    pub target: String,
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
    /// When a chat last changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified: Option<Timestamp>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EntryKind {
    GitBundle,
    StagedPatch,
    UnstagedPatch,
    Untracked,
    Env,
    /// Any other file, which Git ignores.
    Included,
    /// Part of an installed package.
    Library,
    Session,
    Memory,
}

pub(crate) const GIT_BUNDLE: &str = "git/commits.bundle";
pub(crate) const STAGED_PATCH: &str = "git/staged.patch";
pub(crate) const UNSTAGED_PATCH: &str = "git/unstaged.patch";

impl EntryKind {
    /// The folder of files that are copied into the project.
    pub(crate) fn project_folder(self) -> Option<&'static str> {
        match self {
            Self::Untracked => Some("files/"),
            Self::Env => Some("env/"),
            Self::Included => Some("include/"),
            Self::Library => Some("libraries/"),
            _ => None,
        }
    }
}

impl Entry {
    /// Where the file belongs in the project.
    pub(crate) fn project_path(&self) -> Option<&str> {
        self.path.strip_prefix(self.kind.project_folder()?)
    }
}

type Check = Result<(), String>;

fn require(condition: bool, reason: impl FnOnce() -> String) -> Check {
    if condition { Ok(()) } else { Err(reason()) }
}

/// The rules of `git check-ref-format`, and no name that looks like an option.
pub(crate) fn valid_ref_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 512
        && !name.starts_with('-')
        && !matches!(name, "@" | "HEAD")
        && !name.contains("..")
        && !name.contains("@{")
        && !name.ends_with('.')
        && !name
            .chars()
            .any(|c| c.is_control() || " ~^:?*[\\".contains(c))
        && name
            .split('/')
            .all(|p| !p.is_empty() && !p.starts_with('.') && !p.to_lowercase().ends_with(".lock"))
}

fn valid_object_id(id: &str) -> bool {
    matches!(id.len(), 40 | 64) && is_lower_hex(id)
}

fn is_lower_hex(text: &str) -> bool {
    text.bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Manifest {
    /// Checks everything that later steps rely on. Returns the reason for a
    /// refusal.
    pub(crate) fn validate(&self) -> Check {
        require(
            self.source
                .path_style
                .is_absolute(&self.source.project_path),
            || "the original project folder is not a full path".into(),
        )?;
        self.check_entries()?;
        self.check_git()?;
        self.check_agents()?;
        // All of this is run or downloaded after the user agrees.
        let tools = &self.runtimes;
        require(
            tools.installs.iter().all(is_known_install)
                && tools.managers.iter().all(is_known_manager)
                && tools.programs.iter().all(|p| is_known_program(p)),
            || "it suggests an install command that this tool does not know".into(),
        )
    }

    /// The files of a library folder, with their location in it.
    pub(crate) fn library_files<'a>(
        &'a self,
        library: &'a Library,
    ) -> impl Iterator<Item = (&'a str, &'a Entry)> {
        self.entries
            .iter()
            .filter(|e| e.kind == EntryKind::Library)
            .filter_map(|e| {
                let place = e.project_path()?.strip_prefix(library.path.as_str())?;
                Some((place.strip_prefix('/')?, e))
            })
    }

    /// Everything that is made on disk when unpacking.
    pub(crate) fn count(&self) -> usize {
        let links = self.libraries.iter().map(|l| l.links.len() + 1);
        self.entries.len() + self.folders.len() + links.sum::<usize>()
    }

    /// There are staged or unstaged changes to tracked files.
    pub fn has_changes(&self) -> bool {
        self.has(STAGED_PATCH) || self.has(UNSTAGED_PATCH)
    }

    fn has(&self, path: &str) -> bool {
        self.entries.iter().any(|e| e.path == path)
    }

    fn check_entries(&self) -> Check {
        let mut stored = BTreeSet::new();
        // Whether each place in the project belongs to a library.
        let mut placed = BTreeMap::new();
        let mut libraries = BTreeSet::new();
        for Library { path, links } in &self.libraries {
            entry_path::check(path).map_err(|e| format!("the folder name {path:?} {e}"))?;
            require(
                is_library_folder(path) && libraries.insert(collision_key(path)),
                || format!("{path:?} is not a folder for libraries, or appears twice"),
            )?;
            for link in links {
                let place = format!("{path}/{}", link.path);
                entry_path::check(&place).map_err(|e| format!("the link name {place:?} {e}"))?;
                require(
                    library::link_destination(&place, &link.target).is_some(),
                    || format!("the link {place:?} leads out of the project"),
                )?;
                require(placed.insert(collision_key(&place), true).is_none(), || {
                    format!("{place:?} appears twice")
                })?;
            }
        }
        for entry in &self.entries {
            let path = &entry.path;
            entry_path::check(path).map_err(|e| format!("the file name {path:?} {e}"))?;
            require(stored.insert(collision_key(path)), || {
                format!("{path:?} appears twice")
            })?;
            require(
                entry.sha256.len() == 64 && is_lower_hex(&entry.sha256),
                || format!("the checksum of {path:?} is not valid"),
            )?;
            let expected = match entry.kind {
                EntryKind::GitBundle => path == GIT_BUNDLE,
                EntryKind::StagedPatch => path == STAGED_PATCH,
                EntryKind::UnstagedPatch => path == UNSTAGED_PATCH,
                EntryKind::Memory => valid_memory_entry(path),
                // Checked with the chats.
                EntryKind::Session => true,
                EntryKind::Untracked | EntryKind::Env | EntryKind::Included => {
                    let place = entry.project_path();
                    let is_env = place.is_some_and(is_env_name);
                    place.is_some_and(|p| !is_login_name(p))
                        && is_env == (entry.kind == EntryKind::Env)
                }
                EntryKind::Library => entry.project_path().is_some_and(|p| !is_login_name(p)),
            };
            require(expected, || format!("{path:?} is in the wrong place"))?;
            if let Some(place) = entry.project_path() {
                let is_library = entry.kind == EntryKind::Library;
                let before = placed.insert(collision_key(place), is_library);
                require(before.is_none(), || {
                    format!("two files want to be {place:?}")
                })?;
            }
        }
        let mut folders = BTreeSet::new();
        for folder in &self.folders {
            entry_path::check(folder).map_err(|e| format!("the folder name {folder:?} {e}"))?;
            let key = collision_key(folder);
            let is_new = !placed.contains_key(&key) && !libraries.contains(&key);
            require(is_new && folders.insert(key), || {
                format!("the folder {folder:?} appears twice")
            })?;
        }
        // Environments are folders that hold nothing from the bundle.
        let mut environments = BTreeSet::new();
        for Environment { path, .. } in &self.environments {
            entry_path::check(path).map_err(|e| format!("the folder name {path:?} {e}"))?;
            require(environments.insert(collision_key(path)), || {
                format!("the environment {path:?} appears twice")
            })?;
        }
        require(self.environments.iter().all(Environment::is_valid), || {
            "a Python environment has a name or version that is not valid".into()
        })?;
        let parents = |place: &str| {
            let ends = place.match_indices('/');
            ends.map(|(end, _)| place[..end].to_owned())
                .collect::<Vec<String>>()
        };
        let is_taken = |p: &String| placed.contains_key(p) || libraries.contains(p);
        let mut clash = environments.iter().find(|e| {
            let is_inside = |p: &String| is_taken(p) || environments.contains(p);
            is_taken(e) || folders.contains(*e) || parents(e).iter().any(is_inside)
        });
        let mut known = placed.keys().chain(&folders).chain(&libraries);
        clash = clash.or_else(|| {
            known.find(|place| parents(place).iter().any(|p| environments.contains(p)))
        });
        if let Some(place) = clash {
            return Err(format!("{place:?} and an environment want the same place"));
        }
        // A file or a link cannot also be a folder, and a library folder holds
        // nothing else.
        let folders = folders.iter().chain(&libraries).map(|f| (f, false));
        for (place, is_library) in placed.iter().map(|(p, l)| (p, *l)).chain(folders) {
            let mut inside = !is_library && libraries.contains(place) && placed.contains_key(place);
            let mut parent = place.as_str();
            while let Some((folder, _)) = parent.rsplit_once('/') {
                require(!placed.contains_key(folder), || {
                    format!("{folder:?} is both a file and a folder")
                })?;
                inside = inside || libraries.contains(folder);
                parent = folder;
            }
            require(inside == is_library, || {
                format!("{place:?} does not belong in or outside of its library folder")
            })?;
        }
        Ok(())
    }

    fn check_git(&self) -> Check {
        let git = &self.git;
        let ids = git.head.iter().chain(&git.requires).chain(&git.roots);
        let ids = ids.chain(&git.newest).chain(git.refs.iter().map(|r| &r.id));
        let mut lengths = BTreeSet::new();
        for id in ids {
            require(valid_object_id(id), || "a commit id is not valid".into())?;
            lengths.insert(id.len());
        }
        require(lengths.len() <= 1, || "commit ids are mixed up".into())?;
        require(git.branch.as_deref().is_none_or(valid_ref_name), || {
            "the branch name is not valid".into()
        })?;
        require(git.head.is_some() || git.branch.is_some(), || {
            "it has neither a commit nor a branch".into()
        })?;
        let mut names = BTreeSet::new();
        for GitRef { name, .. } in &git.refs {
            let short = ["refs/heads/", "refs/tags/"]
                .iter()
                .find_map(|p| name.strip_prefix(p));
            require(
                short.is_some_and(valid_ref_name) && names.insert(name),
                || format!("the branch or tag {name:?} is not valid"),
            )?;
        }
        if let Some(remote) = &git.remote {
            require(
                remote::sanitize(&remote.url).as_deref() == Some(remote.url.as_str()),
                || "the address of the repository is not a plain https or ssh address".into(),
            )?;
            require(valid_ref_name(&remote.name), || {
                "the name of the remote is not valid".into()
            })?;
        }
        let consistent = match git.commits {
            Commits::None => git.head.is_none() || git.remote.is_some(),
            Commits::Unpushed => git.head.is_some() && git.remote.is_some(),
            Commits::Full => git.head.is_some() && git.requires.is_empty(),
        };
        require(
            consistent
                && self.has(GIT_BUNDLE) == (git.commits != Commits::None)
                && git.newest.len() <= MAX_NEWEST
                && (git.newest.is_empty() == (git.commits == Commits::None))
                && git
                    .newest
                    .first()
                    .is_none_or(|id| git.head.as_ref() == Some(id))
                && (git.refs.is_empty() || git.commits == Commits::Full),
            || "its Git information does not fit together".into(),
        )
    }

    fn check_agents(&self) -> Check {
        let mut unused: BTreeMap<&str, ()> = self
            .entries
            .iter()
            .filter(|e| e.kind == EntryKind::Session)
            .map(|e| (e.path.as_str(), ()))
            .collect();
        let mut kinds = Vec::new();
        for info in &self.agents {
            require(!kinds.contains(&info.agent), || {
                format!("{} appears twice", info.agent)
            })?;
            kinds.push(info.agent);
            let mut ids = BTreeSet::new();
            for session in &info.sessions {
                let id = &session.id;
                // Also refuses other spellings of the same id.
                let valid = id.parse::<Uuid>().is_ok_and(|u| u.to_string() == *id);
                require(valid && ids.insert(id), || {
                    "a chat id is not valid or appears twice".into()
                })?;
                let folder = &session.folder;
                require(
                    folder.is_empty() || entry_path::check(folder).is_ok(),
                    || format!("the folder of chat {id} is not valid"),
                )?;
                require(info.agent.valid_entries(session), || {
                    format!("the files of chat {id} are in the wrong place")
                })?;
                for path in &session.entries {
                    require(unused.remove(path.as_str()).is_some(), || {
                        format!("the files of chat {id} do not match")
                    })?;
                }
            }
        }
        require(unused.is_empty(), || "a chat file has no chat".into())
    }
}

#[cfg(test)]
mod tests {
    use super::valid_ref_name;

    #[test]
    fn checks_ref_names() {
        for name in ["main", "feature/x-1", "origin", "ü/日本"] {
            assert!(valid_ref_name(name), "{name}");
        }
        for name in [
            "", "-x", "a b", "a..b", "a/", "/a", "a//b", ".a", "a/.b", "a.lock", "a.LOCK/b", "a.",
            "@", "a@{1}", "a:b", "a\\b", "a\nb", "a*", "HEAD", "a^", "a~1", "a?", "a[",
        ] {
            assert!(!valid_ref_name(name), "{name}");
        }
    }
}
