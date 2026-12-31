//! Puts the contents of a bundle in place on this computer.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};

use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::agent::{AgentAdapter, AgentKind, AgentRoots};
use crate::bundle::{Bundle, Listing};
use crate::entry_path::collision_key;
use crate::fsutil::{changed_recently, is_folder, look};
use crate::git::{Git, GitState, Remote};
use crate::hash::{hash_file, hex};
use crate::library;
use crate::manifest::{
    Commits, Entry, EntryKind, GitInfo, GitRef, MAX_NEWEST, Manifest, STAGED_PATCH, SessionInfo,
    UNSTAGED_PATCH,
};
use crate::paths::PathStyle;
use crate::project::canonical;
use crate::restore::RepoChange;
use crate::rewrite::{PathMap, Rewriter};
use crate::runtime::{self, Install, Installed, Requirement, Runtime};
use crate::select::is_local_settings;
use crate::setup::SetupPlan;
use crate::state::StateDir;
use crate::warning::{Warning, WarningCode, count, list};
use crate::{Error, Result};

#[derive(Debug, Clone)]
pub struct UnpackOptions {
    /// The project folder on this computer.
    pub target: PathBuf,
    pub agents: AgentRoots,
    pub state: StateDir,
    /// Restore commits, changes, and new files.
    pub code: bool,
    /// Replace env files and other files that differ, after backing them up.
    pub replace: bool,
    /// Also bring `.claude/settings.local.json`, which can run commands.
    pub local_settings: bool,
    /// Plan what else the project needs to run here.
    pub setup: bool,
}

impl UnpackOptions {
    pub fn new(target: impl Into<PathBuf>, agents: AgentRoots, state: StateDir) -> Self {
        Self {
            target: target.into(),
            agents,
            state,
            code: true,
            replace: false,
            local_settings: false,
            setup: true,
        }
    }
}

/// What happens to the code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "action", rename_all = "kebab-case")]
pub enum CodePlan {
    LeftOut,
    /// A new folder, with the history from the network.
    Clone {
        remote: Remote,
    },
    /// A new folder, with the history from the bundle.
    Restore,
    /// A new folder without any commits.
    NewRepository,
    /// The target has the same code already.
    AlreadyThere,
    /// The target has everything and newer commits.
    KeepNewer,
    Update {
        /// Commits that are new to the target's branch, if they can be counted.
        commits: Option<u64>,
        /// There are uncommitted changes to bring over.
        changes: bool,
        /// The branch that is checked out now, if it is another one.
        leaves: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "action", rename_all = "kebab-case")]
pub enum ChatAction {
    Add,
    AlreadyThere,
    /// The chat here is an earlier version, and gets the newer messages.
    Update,
    /// The chat here has newer messages.
    KeepNewer,
    /// The chat went on differently on both computers. The one from the bundle
    /// is stored next to it with a new id.
    AddCopy {
        new_id: String,
    },
    /// Such a copy is here already.
    HasCopy {
        new_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChatPlan {
    pub agent: AgentKind,
    pub id: String,
    pub folder: String,
    #[serde(flatten)]
    pub action: ChatAction,
}

impl UnpackPlan {
    /// Everything is here already, or stays as it is.
    pub fn is_empty(&self) -> bool {
        self.writes.is_empty()
            && self.repo.is_none()
            && !self.creates_target
            && self.folders.is_empty()
            && !self.libraries.iter().any(LibraryPlan::is_written)
    }
}

impl ChatPlan {
    /// The id to resume the chat from the bundle with.
    pub fn resume_id(&self) -> &str {
        match &self.action {
            ChatAction::AddCopy { new_id } | ChatAction::HasCopy { new_id } => new_id,
            _ => &self.id,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FileAction {
    Add,
    AlreadyThere,
    /// The file here is different and stays.
    KeepYours,
    /// The file here is different and is replaced, after a backup.
    Replace,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FilePlan {
    /// Location in the project, or in the memory folder.
    pub path: String,
    pub kind: EntryKind,
    pub action: FileAction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum LibraryAction {
    Add,
    AlreadyThere,
    /// The code here is newer, so the packages here stay too.
    KeepYours,
    /// The packages here are different and are replaced, after a backup.
    Replace,
    /// They were made for another system or processor.
    WrongSystem,
}

/// What happens to a folder with installed packages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LibraryPlan {
    pub path: String,
    pub files: usize,
    pub size: u64,
    pub action: LibraryAction,
}

impl LibraryPlan {
    pub(crate) fn is_written(&self) -> bool {
        matches!(self.action, LibraryAction::Add | LibraryAction::Replace)
    }
}

/// Everything that unpacking would do. Nothing has been changed yet.
#[derive(Debug, Serialize)]
pub struct UnpackPlan {
    pub target: PathBuf,
    /// The folder does not exist yet, or is empty.
    pub creates_target: bool,
    pub branch: Option<String>,
    pub code: CodePlan,
    pub files: Vec<FilePlan>,
    pub libraries: Vec<LibraryPlan>,
    /// Empty folders that are missing here.
    pub folders: Vec<String>,
    pub chats: Vec<ChatPlan>,
    /// Runtime versions the project asks for.
    pub required: Vec<Requirement>,
    /// Runtime versions on the other computer.
    pub other_computer: Vec<Installed>,
    /// Commands to run afterwards.
    pub installs: Vec<Install>,
    /// Does the same as these commands, and also gets missing tools. `None`
    /// when it was not asked for.
    pub setup: Option<SetupPlan>,
    /// Programs that are needed and not found here.
    pub missing_programs: Vec<String>,
    pub warnings: Vec<Warning>,
    #[serde(skip)]
    pub(crate) writes: Vec<PlannedWrite>,
    #[serde(skip)]
    pub(crate) repo: Option<RepoChange>,
    #[serde(skip)]
    pub(crate) options: UnpackOptions,
    #[serde(skip)]
    pub(crate) paths: PathMap,
}

/// The folder that a file is placed in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Base {
    Project,
    Agent(AgentKind),
}

/// One file to put in place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlannedWrite {
    /// Name in the bundle.
    pub entry: String,
    pub base: Base,
    /// Location below the base.
    pub place: String,
    /// The hash of the file that is there now.
    pub before: Option<String>,
    /// Old and new id, for a chat that is stored as a copy.
    pub id: Option<(String, String)>,
    /// A compressed version of the same chat to remove.
    pub removes: Option<(String, String)>,
}

pub(crate) enum Target {
    /// Does not exist, or is an empty folder.
    New,
    Repository(Git),
    Folder,
}

/// Resolves the target. Its last parts may not exist yet.
pub(crate) fn resolve(path: &Path) -> Result<PathBuf> {
    let full = std::path::absolute(path).map_err(Error::io("find", path))?;
    let mut missing = Vec::new();
    let mut existing = full.as_path();
    loop {
        match existing.symlink_metadata() {
            Ok(_) => break,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                // There is no name when it ends in `..`, and nobody can say
                // where that is below a folder that does not exist.
                let (Some(name), Some(parent)) = (existing.file_name(), existing.parent()) else {
                    return Err(Error::InTheWay(full));
                };
                missing.push(name.to_owned());
                existing = parent;
            }
            Err(e) => return Err(Error::io("find", path)(e)),
        }
    }
    let mut out = canonical(existing)?;
    if !out.is_dir() {
        return Err(Error::NotADirectory(out));
    }
    out.extend(missing.iter().rev());
    if out.to_str().is_none() {
        return Err(Error::NonUnicodePath(out));
    }
    Ok(out)
}

pub(crate) fn inspect(target: &Path, code: bool) -> Result<Target> {
    if !target.exists() {
        return Ok(Target::New);
    }
    let mut entries = fs::read_dir(target).map_err(Error::io("read the folder", target))?;
    if entries.next().is_none() {
        return Ok(Target::New);
    }
    match Git::open(target) {
        Ok(git) if git.root() == target => Ok(Target::Repository(git)),
        _ if !code => Ok(Target::Folder),
        Ok(git) => Err(Error::TargetInsideRepository {
            target: target.to_path_buf(),
            root: git.root().to_path_buf(),
        }),
        Err(Error::NotARepository(_) | Error::BareRepository(_)) => {
            Err(Error::TargetNotARepository(target.to_path_buf()))
        }
        Err(e) => Err(e),
    }
}

/// How a file from the bundle compares to the one that is here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Found {
    Missing,
    Same,
    /// The one here is the start of the one from the bundle.
    Older,
    /// The one from the bundle is the start of the one here.
    Newer,
    Different,
}

/// Compares everything written to it with a file.
struct Compare {
    here: Option<Box<dyn BufRead>>,
    hash: Sha256,
    found: Found,
    buffer: Vec<u8>,
}

impl Compare {
    fn new(path: Option<&Path>) -> Result<Self> {
        let here = match path {
            Some(path) => {
                let file = File::open(path).map_err(Error::io("open", path))?;
                let compressed = path.extension().is_some_and(|e| e == "zst");
                Some(if compressed {
                    let plain = zstd::Decoder::new(file).map_err(Error::io("read", path))?;
                    Box::new(BufReader::new(plain)) as Box<dyn BufRead>
                } else {
                    Box::new(BufReader::new(file))
                })
            }
            None => None,
        };
        Ok(Self {
            found: if here.is_some() {
                Found::Same
            } else {
                Found::Missing
            },
            here,
            hash: Sha256::new(),
            buffer: Vec::new(),
        })
    }

    fn finish(mut self) -> io::Result<(Found, [u8; 32])> {
        if self.found == Found::Same
            && let Some(here) = &mut self.here
            && !here.fill_buf()?.is_empty()
        {
            self.found = Found::Newer;
        }
        Ok((self.found, self.hash.finalize().into()))
    }
}

impl Write for Compare {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.hash.update(data);
        if self.found == Found::Same
            && let Some(here) = &mut self.here
        {
            self.buffer.clear();
            let limit = data.len() as u64;
            here.take(limit).read_to_end(&mut self.buffer)?;
            if !data.starts_with(&self.buffer) {
                self.found = Found::Different;
            } else if self.buffer.len() < data.len() {
                self.found = Found::Older;
            }
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Checks the target and works out every change. Writes nothing to disk, not
/// even temporary files, because the user has not agreed to anything yet. What
/// needs unpacked Git data is checked later, before the target is changed.
pub fn plan(bundle: &Bundle, options: &UnpackOptions) -> Result<UnpackPlan> {
    let plan = make_plan(bundle.manifest(), Some(bundle), options)?;
    plan.ok_or(Error::UnsafeBundle("it cannot be compared".into()))
}

/// The same with only the list of contents. `None` when chats that are already
/// here must be compared, which needs the bundle.
pub fn plan_from_list(list: &Listing, options: &UnpackOptions) -> Result<Option<UnpackPlan>> {
    make_plan(list.manifest(), None, options)
}

fn make_plan(
    manifest: &Manifest,
    bundle: Option<&Bundle>,
    options: &UnpackOptions,
) -> Result<Option<UnpackPlan>> {
    // Its half-done changes would otherwise look like work of the user.
    if options.state.is_interrupted()? {
        return Err(Error::Interrupted);
    }
    let target = resolve(&options.target)?;
    let found = inspect(&target, options.code)?;
    if !options.code && !target.exists() {
        return Err(Error::TargetMissing(target));
    }
    let mut planner = Planner::new(manifest, options, target)?;
    // The code first, because it needs no slow reading of the bundle.
    let (code, repo) = match &found {
        _ if !options.code => (CodePlan::LeftOut, None),
        Target::New => (new_code(manifest), None),
        Target::Repository(git) => plan_update(git, manifest, &mut planner.warnings)?,
        Target::Folder => return Err(Error::TargetNotARepository(planner.target)),
    };
    planner.look_at_chats()?;
    let mut unknown = false;
    let mut look_at = |entry: &Entry, data: Option<&mut dyn BufRead>| match entry.kind {
        EntryKind::GitBundle
        | EntryKind::StagedPatch
        | EntryKind::UnstagedPatch
        | EntryKind::Library => Ok(()),
        EntryKind::Session => {
            unknown |= !planner.compare_chat_file(entry, data)?;
            Ok(())
        }
        EntryKind::Memory => planner.compare_memory(entry),
        EntryKind::Untracked | EntryKind::Env | EntryKind::Included => {
            planner.compare_project_file(entry)
        }
    };
    match bundle {
        Some(bundle) => bundle.read(|entry, data| look_at(entry, Some(data)))?,
        None => manifest.entries.iter().try_for_each(|e| look_at(e, None))?,
    }
    if unknown {
        return Ok(None);
    }
    planner.decide_chats(bundle)?;
    planner.finish_files()?;
    if options.code {
        planner.plan_libraries(&found, &code)?;
        planner.plan_folders(&found);
    }
    let is_new = matches!(found, Target::New);
    Ok(Some(planner.finish(is_new, code, repo)))
}

fn new_code(manifest: &Manifest) -> CodePlan {
    match (&manifest.git.remote, manifest.git.commits) {
        _ if manifest.git.head.is_none() => CodePlan::NewRepository,
        (_, Commits::Full) => CodePlan::Restore,
        (Some(remote), _) => CodePlan::Clone {
            remote: remote.clone(),
        },
        // Refused when the bundle was opened.
        (None, _) => CodePlan::NewRepository,
    }
}

/// Makes sure that nothing in the target can be lost.
fn check_clean(git: &Git, state: &GitState) -> Result<()> {
    if let Some(operation) = state.operation {
        return Err(Error::OperationInProgress(operation));
    }
    let hidden = state
        .warnings
        .iter()
        .find(|w| w.code == WarningCode::HiddenChanges);
    if let Some(warning) = hidden {
        return Err(Error::TargetNotClean(warning.message.clone()));
    }
    let changed = [&state.unmerged, &state.staged, &state.unstaged];
    let changed: BTreeSet<&String> = changed.into_iter().flatten().collect();
    if !changed.is_empty() {
        let changed: Vec<String> = changed.into_iter().cloned().collect();
        return Err(Error::TargetNotClean(list(&changed)));
    }
    let sparse = git.optional(&["config", "--type=bool", "--get", "core.sparseCheckout"])?;
    if sparse.as_deref() == Some("true") {
        return Err(Error::TargetSparse);
    }
    Ok(())
}

/// Whether the commit from the bundle builds on one that is here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Builds {
    Yes,
    No,
    /// There are too many commits to list, so it shows only after unpacking.
    Unknown,
}

fn builds_on(git: &Git, info: &GitInfo, commit: &str, old: &str, here: bool) -> Result<Builds> {
    let answer = |yes| if yes { Builds::Yes } else { Builds::No };
    if here {
        return Ok(answer(git.is_ancestor(old, commit)?));
    }
    if info.newest.iter().any(|id| id == old) {
        return Ok(Builds::Yes);
    }
    for id in &info.requires {
        if git.is_ancestor(old, id)? {
            return Ok(Builds::Yes);
        }
    }
    Ok(if info.newest.len() < MAX_NEWEST {
        Builds::No
    } else {
        Builds::Unknown
    })
}

/// Whether the target has the same commit, branches, and changes already.
fn has_same_code(git: &Git, manifest: &Manifest, state: &GitState) -> Result<bool> {
    let info = &manifest.git;
    let hash = |path: &str| {
        let entry = manifest.entries.iter().find(|e| e.path == path);
        entry.map(|e| e.sha256.clone())
    };
    if state.head != info.head || state.branch != info.branch {
        return Ok(false);
    }
    let refs = git.refs()?;
    Ok(info.refs.iter().all(|r| refs.contains(r))
        && !state
            .warnings
            .iter()
            .any(|w| w.code == WarningCode::HiddenChanges)
        && git.patch_hash(true)? == hash(STAGED_PATCH)
        && git.patch_hash(false)? == hash(UNSTAGED_PATCH))
}

/// Checks that the target can take the code without losing anything of its own.
pub(crate) fn plan_update(
    git: &Git,
    manifest: &Manifest,
    warnings: &mut Vec<Warning>,
) -> Result<(CodePlan, Option<RepoChange>)> {
    let info = &manifest.git;
    let state = git.state()?;
    let (Some(commit), Some(old_commit)) = (&info.head, &state.head) else {
        return Err(Error::DifferentRepository);
    };
    let here = git.has_commit(commit)?;
    let mut related = here;
    for id in info.roots.iter().chain(&info.requires) {
        related = related || git.has_commit(id)?;
    }
    if !related {
        return Err(Error::DifferentRepository);
    }
    if let Err(error) = check_clean(git, &state) {
        // The same bundle, or one with only newer chats.
        if matches!(error, Error::TargetNotClean(_)) && has_same_code(git, manifest, &state)? {
            return Ok((CodePlan::AlreadyThere, None));
        }
        return Err(error);
    }
    if info.commits == Commits::None && !here {
        return Err(Error::TargetNeedsFetch);
    }
    for id in &info.requires {
        if !git.has_commit(id)? {
            return Err(Error::TargetNeedsFetch);
        }
    }

    let refs = git.refs()?;
    // Some systems ignore letter case, and a name cannot also be a folder.
    let close = |a: &str, b: &str| {
        let (a, b) = (collision_key(a), collision_key(b));
        a == b || a.starts_with(&format!("{b}/")) || b.starts_with(&format!("{a}/"))
    };
    let short = info.branch.clone().unwrap_or_default();
    let branch = info.branch.as_ref().map(|b| format!("refs/heads/{b}"));
    let branch_before = branch
        .as_ref()
        .and_then(|b| refs.iter().find(|r| r.name == *b))
        .map(|r| r.id.clone());
    if let (Some(branch), None) = (&branch, &branch_before)
        && refs.iter().any(|r| close(&r.name, branch))
    {
        return Err(Error::BranchNameTaken(short));
    }
    let builds = |old: &str| builds_on(git, info, commit, old, here);
    if let Some(before) = &branch_before
        && builds(before)? == Builds::No
    {
        if here && git.is_ancestor(commit, before)? && !manifest.has_changes() {
            return Ok((CodePlan::KeepNewer, None));
        }
        return Err(Error::TargetHasOtherCommits(short));
    }
    let old_branch = git.optional(&["symbolic-ref", "--quiet", "HEAD"])?;
    if let Some(branch) = &branch
        && old_branch.as_ref() != Some(branch)
    {
        let trees = git.text("list worktrees", &["worktree", "list", "--porcelain"])?;
        if trees.lines().any(|l| l == format!("branch {branch}")) {
            return Err(Error::BranchInUse(short));
        }
    }
    if old_branch.is_none() && builds(old_commit)? != Builds::Yes {
        let holders = ["for-each-ref", "--count=1", "--contains", old_commit];
        if git.optional(&holders)?.is_none() {
            return Err(Error::HeadWouldBeLost);
        }
    }

    let mut new_refs: Vec<GitRef> = Vec::new();
    let mut kept = Vec::new();
    for new in &info.refs {
        if Some(&new.name) == branch.as_ref() || refs.contains(new) {
            continue;
        }
        let known = refs.iter().chain(&new_refs).map(|r| &r.name).chain(&branch);
        if known.into_iter().any(|name| close(name, &new.name)) {
            let name = new.name.splitn(3, '/').last().unwrap_or_default();
            kept.push(name.to_owned());
        } else {
            new_refs.push(new.clone());
        }
    }
    if !kept.is_empty() {
        warnings.push(Warning::new(
            WarningCode::BranchKept,
            format!(
                "These branches or tags are different here and stay as they are: {}.",
                list(&kept)
            ),
        ));
    }

    let same_place = old_branch == branch && old_commit == commit;
    if same_place && !manifest.has_changes() && new_refs.is_empty() {
        return Ok((CodePlan::AlreadyThere, None));
    }
    let leaves = (old_branch != branch).then(|| {
        let name = state.branch.clone();
        name.unwrap_or_else(|| old_commit[..10].to_owned())
    });
    let plan = CodePlan::Update {
        commits: new_commits(
            git,
            info,
            branch_before.as_ref().unwrap_or(old_commit),
            here,
        )?,
        changes: manifest.has_changes(),
        leaves,
    };
    let change = RepoChange {
        old_branch,
        old_commit: old_commit.clone(),
        branch,
        branch_before,
        commit: commit.clone(),
        new_refs,
    };
    Ok((plan, Some(change)))
}

/// Counts the commits that the target's branch gets. `None` when there are too
/// many to know before unpacking.
fn new_commits(git: &Git, info: &GitInfo, start: &str, here: bool) -> Result<Option<u64>> {
    let action = "count commits";
    let Some(commit) = &info.head else {
        return Ok(Some(0));
    };
    if here {
        let range = format!("{start}..{commit}");
        let count = git.number(action, &["rev-list", "--count", &range])?;
        return Ok(Some(count));
    }
    let position = info.newest.iter().position(|id| id == start);
    if let Some(position) = position {
        return Ok(Some(position as u64));
    }
    if info.newest.len() == MAX_NEWEST {
        return Ok(None);
    }
    // Pushed commits that the target has fetched but not merged yet.
    let mut args = vec!["rev-list", "--count", "--not", start, "--not"];
    args.extend(info.requires.iter().map(String::as_str));
    let fetched = git.number(action, &args)?;
    Ok(Some(fetched + info.newest.len() as u64))
}

struct ChatFile {
    found: Found,
    hash: [u8; 32],
    place: String,
}

struct Planner<'a> {
    manifest: &'a Manifest,
    options: &'a UnpackOptions,
    target: PathBuf,
    map: PathMap,
    adapters: Vec<Box<dyn AgentAdapter>>,
    /// Data folders with links resolved. `None` when one does not exist.
    roots: BTreeMap<AgentKind, Option<PathBuf>>,
    /// Which chat each file belongs to.
    owners: BTreeMap<&'a str, (AgentKind, &'a SessionInfo)>,
    stored: BTreeMap<String, String>,
    compared: BTreeMap<&'a str, ChatFile>,
    writes: Vec<PlannedWrite>,
    files: Vec<FilePlan>,
    libraries: Vec<LibraryPlan>,
    folders: Vec<String>,
    chats: Vec<ChatPlan>,
    warnings: Vec<Warning>,
}

impl<'a> Planner<'a> {
    fn new(manifest: &'a Manifest, options: &'a UnpackOptions, target: PathBuf) -> Result<Self> {
        let adapters = options.agents.adapters();
        let mut roots = BTreeMap::new();
        for adapter in &adapters {
            let root = adapter.root();
            let root = root.exists().then(|| canonical(root)).transpose()?;
            roots.insert(adapter.kind(), root);
        }
        let to = target
            .to_str()
            .ok_or_else(|| Error::NonUnicodePath(target.clone()))?;
        Ok(Self {
            map: PathMap {
                from: manifest.source.project_path.clone(),
                from_style: manifest.source.path_style,
                to: to.to_owned(),
                to_style: PathStyle::host(),
            },
            manifest,
            options,
            target,
            adapters,
            roots,
            owners: BTreeMap::new(),
            stored: BTreeMap::new(),
            compared: BTreeMap::new(),
            writes: Vec::new(),
            files: Vec::new(),
            libraries: Vec::new(),
            folders: Vec::new(),
            chats: Vec::new(),
            warnings: Vec::new(),
        })
    }

    fn adapter(&self, kind: AgentKind) -> Result<&dyn AgentAdapter> {
        let found = self.adapters.iter().find(|a| a.kind() == kind);
        found
            .map(AsRef::as_ref)
            .ok_or_else(|| Error::UnsafeBundle("it has chats of an unknown tool".into()))
    }

    /// The full path of a file below an agent's data folder, if it exists.
    fn existing(&self, kind: AgentKind, place: &str) -> Result<Option<PathBuf>> {
        let Some(Some(root)) = self.roots.get(&kind) else {
            return Ok(None);
        };
        Ok(look(root, place)?.map(|_| root.join(place)))
    }

    fn look_at_chats(&mut self) -> Result<()> {
        for info in &self.manifest.agents {
            for session in &info.sessions {
                for path in &session.entries {
                    self.owners.insert(path, (info.agent, session));
                }
            }
            let stored = self.adapter(info.agent)?.stored()?;
            self.stored.extend(stored);
        }
        Ok(())
    }

    fn compare(
        &self,
        kind: AgentKind,
        place: &str,
        id: Option<(&str, &str)>,
        data: &mut dyn BufRead,
    ) -> Result<(Found, [u8; 32])> {
        let here = self.existing(kind, place)?;
        let mut compare = Compare::new(here.as_deref())?;
        let name = here.unwrap_or_else(|| PathBuf::from(place));
        copy_chat_file(
            self.adapter(kind)?,
            &self.map,
            id,
            place,
            data,
            &mut compare,
        )?;
        compare.finish().map_err(Error::io("read", name))
    }

    /// Returns whether it could be compared. Without `data` that only works
    /// when nothing is here.
    fn compare_chat_file(&mut self, entry: &Entry, data: Option<&mut dyn BufRead>) -> Result<bool> {
        let Some((path, (kind, session))) = self.owners.get_key_value(entry.path.as_str()) else {
            return Ok(true);
        };
        let (path, kind, session) = (*path, *kind, *session);
        let adapter = self.adapter(kind)?;
        let usual = adapter.destination(&self.map.to, session, path, &session.id);
        let is_main = session.entries.first().is_some_and(|m| m == path);
        let place = match self.stored.get(&session.id) {
            Some(place) if is_main && kind == AgentKind::Codex => Some(place.clone()),
            _ => usual,
        };
        let place = place.ok_or_else(|| Error::UnsafeBundle("a chat file has no place".into()))?;
        let (found, hash) = match data {
            Some(data) => self.compare(kind, &place, None, data)?,
            None if self.existing(kind, &place)?.is_some() => return Ok(false),
            // The hash only matters when something else is here.
            None => (Found::Missing, [0; 32]),
        };
        self.compared.insert(path, ChatFile { found, hash, place });
        Ok(true)
    }

    fn decide_chats(&mut self, bundle: Option<&Bundle>) -> Result<()> {
        let manifest = self.manifest;
        // First the chats that went on differently on both computers: find
        // their new places, and compare again if something is there.
        let mut copies: BTreeMap<&str, (AgentKind, &SessionInfo, String)> = BTreeMap::new();
        for info in &manifest.agents {
            for session in &info.sessions {
                let main = &self.compared[session.entries[0].as_str()];
                if main.found == Found::Different {
                    let new_id = copy_id(&session.id, &main.hash);
                    for path in &session.entries {
                        copies.insert(path, (info.agent, session, new_id.clone()));
                    }
                }
            }
        }
        if let (false, Some(bundle)) = (copies.is_empty(), bundle) {
            bundle.read(|entry, data| {
                let Some((path, (kind, session, new_id))) = copies.get_key_value(&*entry.path)
                else {
                    return Ok(());
                };
                let place = self
                    .adapter(*kind)?
                    .destination(&self.map.to, session, path, new_id);
                let Some(place) = place else {
                    self.compared.remove(path);
                    return Ok(());
                };
                let id = Some((session.id.as_str(), new_id.as_str()));
                let (found, hash) = self.compare(*kind, &place, id, data)?;
                self.compared.insert(path, ChatFile { found, hash, place });
                Ok(())
            })?;
        }

        let mut kept = 0;
        for info in &manifest.agents {
            for session in &info.sessions {
                let main_path = session.entries[0].as_str();
                let new_id = copies.get(main_path).map(|(_, _, id)| id.clone());
                let main = self.compared[main_path].found;
                let action = match (main, &new_id) {
                    (Found::Missing, None) => ChatAction::Add,
                    (Found::Missing, Some(new_id)) => ChatAction::AddCopy {
                        new_id: new_id.clone(),
                    },
                    (_, Some(new_id)) => ChatAction::HasCopy {
                        new_id: new_id.clone(),
                    },
                    (Found::Older, None) => ChatAction::Update,
                    (Found::Newer, None) => ChatAction::KeepNewer,
                    _ => ChatAction::AlreadyThere,
                };
                for path in &session.entries {
                    let Some(file) = self.compared.get(path.as_str()) else {
                        kept += 1;
                        continue;
                    };
                    let write = match file.found {
                        Found::Missing => true,
                        Found::Older => action == ChatAction::Update,
                        Found::Different => {
                            kept += 1;
                            false
                        }
                        Found::Same | Found::Newer => false,
                    };
                    if write {
                        let id = new_id.clone().map(|new| (session.id.clone(), new));
                        let write = self.chat_write(info.agent, path, &file.place, id)?;
                        self.writes.push(write);
                    }
                }
                if action == ChatAction::Update
                    && let Some(here) =
                        self.existing(info.agent, &self.compared[main_path].place)?
                    && let Ok(modified) = here.metadata().and_then(|m| m.modified())
                    && changed_recently(modified)
                {
                    self.warnings.push(Warning::new(
                        WarningCode::SessionMayBeRunning,
                        format!(
                            "{} chat {} changed here in the last 60 seconds. Close it first.",
                            info.agent, session.id
                        ),
                    ));
                }
                self.chats.push(ChatPlan {
                    agent: info.agent,
                    id: session.id.clone(),
                    folder: session.folder.clone(),
                    action,
                });
            }
        }
        if kept > 0 {
            self.warnings.push(Warning::new(
                WarningCode::KeptYours,
                format!(
                    "{} of a chat different here and not replaced.",
                    count(kept, "extra file is", "extra files are")
                ),
            ));
        }
        Ok(())
    }

    fn chat_write(
        &self,
        kind: AgentKind,
        entry: &str,
        place: &str,
        id: Option<(String, String)>,
    ) -> Result<PlannedWrite> {
        let here = self.existing(kind, place)?;
        let before = here
            .as_deref()
            .map(|p| hash_file(p).map_err(Error::io("read", p)))
            .transpose()?;
        let mut write = PlannedWrite {
            entry: entry.to_owned(),
            base: Base::Agent(kind),
            place: place.to_owned(),
            before,
            id,
            removes: None,
        };
        // A compressed chat is replaced by a plain one.
        if let Some(plain) = place.strip_suffix(".zst")
            && let Some(hash) = write.before.take()
        {
            write.removes = Some((place.to_owned(), hash));
            write.place = plain.to_owned();
            if self.existing(kind, plain)?.is_some() {
                return Err(Error::InTheWay(PathBuf::from(plain)));
            }
        }
        Ok(write)
    }

    fn plan_file(
        &mut self,
        entry: &Entry,
        base: Base,
        name: &str,
        place: String,
        here: Option<&Path>,
    ) -> Result<()> {
        let before = here
            .map(|p| hash_file(p).map_err(Error::io("read", p)))
            .transpose()?;
        let action = match &before {
            None => FileAction::Add,
            Some(hash) if *hash == entry.sha256 => FileAction::AlreadyThere,
            Some(_) if self.options.replace => FileAction::Replace,
            Some(_) => FileAction::KeepYours,
        };
        if matches!(action, FileAction::Add | FileAction::Replace) {
            self.writes.push(PlannedWrite {
                entry: entry.path.clone(),
                base,
                place,
                before,
                id: None,
                removes: None,
            });
        }
        self.files.push(FilePlan {
            path: name.to_owned(),
            kind: entry.kind,
            action,
        });
        Ok(())
    }

    fn compare_memory(&mut self, entry: &Entry) -> Result<()> {
        let kind = AgentKind::ClaudeCode;
        let adapter = self.adapter(kind)?;
        let place = adapter
            .memory_destination(&self.map.to, &entry.path)
            .ok_or_else(|| Error::UnsafeBundle("a memory file has no place".into()))?;
        let name = entry.path.rsplit("/memory/").next().unwrap_or_default();
        let here = self.existing(kind, &place)?;
        self.plan_file(entry, Base::Agent(kind), name, place, here.as_deref())
    }

    /// Refuses a place in the project that is in the data folder of a chat tool.
    fn check_agent_roots(&self, name: &str) -> Result<()> {
        // Some systems ignore letter case, so compare without it.
        let key = |p: &Path| PathBuf::from(collision_key(&p.to_string_lossy()));
        let path = key(&self.target.join(name));
        let mut roots = self.roots.values().flatten().map(|r| key(r));
        if roots.any(|r| path.starts_with(r)) {
            return Err(Error::UnsafeBundle(format!(
                "{name:?} would change the settings of a chat tool"
            )));
        }
        Ok(())
    }

    fn plan_libraries(&mut self, found: &Target, code: &CodePlan) -> Result<()> {
        for library in &self.manifest.libraries {
            self.check_agent_roots(&library.path)?;
            let inside = self.target.join(&library.path);
            if self
                .roots
                .values()
                .flatten()
                .any(|r| r.starts_with(&inside))
            {
                return Err(Error::InTheWay(inside));
            }
            let files = self.manifest.library_files(library);
            let (files, size) = files.fold((0, 0), |(n, size), (_, e)| (n + 1, size + e.size));
            let is_here = match found {
                Target::New => false,
                _ => is_folder(&self.target, &library.path)?,
            };
            let action = if !library::fits_here(self.manifest, library) {
                LibraryAction::WrongSystem
            } else if *code == CodePlan::KeepNewer {
                LibraryAction::KeepYours
            } else if !is_here {
                LibraryAction::Add
            } else if library::is_same(&self.target, self.manifest, library)? {
                LibraryAction::AlreadyThere
            } else {
                LibraryAction::Replace
            };
            self.libraries.push(LibraryPlan {
                path: library.path.clone(),
                files,
                size,
                action,
            });
        }
        if let (Target::Repository(git), CodePlan::AlreadyThere) = (found, code) {
            // In the other cases this is checked with the new code.
            let names = self.libraries.iter().filter(|l| l.is_written());
            git.check_overlap("HEAD", names.map(|l| l.path.as_str()))?;
        }
        let wrong: Vec<String> = self
            .libraries
            .iter()
            .filter(|l| l.action == LibraryAction::WrongSystem)
            .map(|l| l.path.clone())
            .collect();
        if !wrong.is_empty() {
            let source = &self.manifest.source;
            self.warnings.push(Warning::new(
                WarningCode::LibrarySkipped,
                format!(
                    "These libraries were made for {} on {} and do not work here, so they are not \
                     copied but installed again: {}.",
                    source.os,
                    source.arch,
                    list(&wrong)
                ),
            ));
        }
        let modules = |l: &LibraryPlan| l.is_written() && l.path.ends_with("node_modules");
        if !self.options.setup
            && self.libraries.iter().any(modules)
            && let Some((there, here)) = runtime::other_node(&self.manifest.runtimes)
        {
            self.warnings.push(Warning::new(
                WarningCode::OtherVersion,
                format!(
                    "The other computer has Node.js {there}, but this one has {here}. If something \
                     does not start, install the libraries again."
                ),
            ));
        }
        Ok(())
    }

    fn plan_folders(&mut self, found: &Target) {
        let is_missing = |folder: &&String| {
            matches!(found, Target::New) || matches!(is_folder(&self.target, folder), Ok(false))
        };
        self.folders = self
            .manifest
            .folders
            .iter()
            .filter(is_missing)
            .cloned()
            .collect();
    }

    fn compare_project_file(&mut self, entry: &Entry) -> Result<()> {
        let Some(name) = entry.project_path() else {
            return Ok(());
        };
        if entry.kind == EntryKind::Untracked && !self.options.code {
            return Ok(());
        }
        if is_local_settings(name) && !self.options.local_settings {
            self.warnings.push(Warning::new(
                WarningCode::LocalSettingsSkipped,
                format!(
                    "Not brought over, because it can hold hooks that run commands: {name}. Add \
                     --local-settings if you trust it."
                ),
            ));
            return Ok(());
        }
        self.check_agent_roots(name)?;
        let path = self.target.join(name);
        let here = if self.target.is_dir() {
            look(&self.target, name)?.map(|_| path)
        } else {
            None
        };
        self.plan_file(entry, Base::Project, name, name.to_owned(), here.as_deref())
    }

    fn finish_files(&mut self) -> Result<()> {
        let kept = |code: bool| -> Vec<String> {
            let files = self.files.iter().filter(|f| {
                f.action == FileAction::KeepYours && (f.kind == EntryKind::Untracked) == code
            });
            files.map(|f| f.path.clone()).collect()
        };
        // A new source file that is silently left out would break the code.
        let code = kept(true);
        if !code.is_empty() {
            return Err(Error::FilesInTheWay(list(&code)));
        }
        let others = kept(false);
        if !others.is_empty() {
            self.warnings.push(Warning::new(
                WarningCode::KeptYours,
                format!(
                    "These files are different here and stay as they are: {}. Add --replace to \
                     back them up and replace them.",
                    list(&others)
                ),
            ));
        }
        let risky: Vec<String> = self
            .files
            .iter()
            .filter(|f| {
                f.kind != EntryKind::Memory
                    && matches!(f.action, FileAction::Add | FileAction::Replace)
                    && can_run_commands(&f.path)
            })
            .map(|f| f.path.clone())
            .collect();
        if !risky.is_empty() {
            self.warnings.push(Warning::new(
                WarningCode::CanRunCommands,
                format!(
                    "These files can make other programs run commands. Look at them first: {}.",
                    list(&risky)
                ),
            ));
        }
        Ok(())
    }

    fn finish(self, creates_target: bool, code: CodePlan, repo: Option<RepoChange>) -> UnpackPlan {
        let runtimes = &self.manifest.runtimes;
        // Not needed for packages that are brought over.
        let has_modules = |install: &Install| {
            let mut libraries = self.libraries.iter();
            install.runtime == Runtime::Node
                && libraries.any(|l| {
                    let folder = l.path.strip_suffix("node_modules");
                    folder.is_some_and(|f| f.trim_end_matches('/') == install.folder)
                        && l.action != LibraryAction::WrongSystem
                })
        };
        let installs = runtimes.installs.iter().filter(|i| !has_modules(i));
        let installs = installs.cloned().collect();
        let (setup, mut missing_programs) = if self.options.setup && self.options.code {
            let state = &self.options.state;
            let setup = SetupPlan::new(state, &self.target, self.manifest, has_modules);
            let missing = setup.missing.clone();
            (Some(setup), missing)
        } else {
            let mut missing = runtime::missing(runtimes);
            missing.extend(runtime::missing_programs(&runtimes.programs));
            (None, missing)
        };
        // To continue the chats.
        let agents = self.manifest.agents.iter();
        let programs: Vec<String> = agents
            .filter(|a| !a.sessions.is_empty())
            .map(|a| match a.agent {
                AgentKind::ClaudeCode => "claude".to_owned(),
                AgentKind::Codex => "codex".to_owned(),
            })
            .collect();
        missing_programs.extend(runtime::missing_programs(&programs));
        UnpackPlan {
            target: self.target,
            creates_target,
            branch: self.manifest.git.branch.clone(),
            code,
            files: self.files,
            libraries: self.libraries,
            folders: self.folders,
            chats: self.chats,
            required: runtimes.required.clone(),
            other_computer: runtimes.installed.clone(),
            installs,
            missing_programs,
            setup,
            warnings: self.warnings,
            writes: self.writes,
            repo,
            options: self.options.clone(),
            paths: self.map,
        }
    }
}

/// Copies a chat file with its paths and id changed. Files that are not chats,
/// such as saved tool results, are copied as they are.
pub(crate) fn copy_chat_file(
    adapter: &dyn AgentAdapter,
    paths: &PathMap,
    id: Option<(&str, &str)>,
    place: &str,
    data: &mut dyn BufRead,
    output: &mut dyn Write,
) -> Result<()> {
    let plain = place.trim_end_matches(".zst");
    let copied = if plain.ends_with(".jsonl") && !place.contains("/tool-results/") {
        let rewriter = Rewriter {
            fields: adapter.fields(),
            paths,
            id,
        };
        rewriter.copy(data, output)
    } else {
        io::copy(data, output).map(|_| ())
    };
    copied.map_err(Error::io("copy", place))
}

/// The id for a second version of a chat. It depends only on the contents, so
/// unpacking the same file twice does not make another copy.
fn copy_id(id: &str, hash: &[u8; 32]) -> String {
    let mut input = Sha256::new();
    input.update(id.as_bytes());
    input.update(hex(hash).as_bytes());
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&input.finalize()[..16]);
    uuid::Builder::from_random_bytes(bytes)
        .into_uuid()
        .to_string()
}

/// Well-known files that editors, shells, and chat tools act on.
fn can_run_commands(path: &str) -> bool {
    let path = format!("/{}", collision_key(path));
    [
        "/.claude/settings.json",
        "/.claude/settings.local.json",
        "/.mcp.json",
        "/.codex/config.toml",
        "/.envrc",
        "/.vscode/tasks.json",
        "/.vscode/settings.json",
        "/.vscode/launch.json",
        "/.devcontainer/devcontainer.json",
        "/.devcontainer.json",
        "/.npmrc",
        "/.yarnrc.yml",
        "/makefile",
    ]
    .iter()
    .any(|name| path.ends_with(name))
        || path.contains("/.husky/")
        || path.contains("/.githooks/")
        || path.contains("/.claude/hooks/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn copies_get_stable_valid_ids() {
        let id = "aaaaaaaa-0000-4000-8000-000000000001";
        let a = copy_id(id, &[1; 32]);
        assert_eq!(a, copy_id(id, &[1; 32]));
        assert_ne!(a, copy_id(id, &[2; 32]));
        assert_eq!(a.parse::<Uuid>().unwrap().get_version_num(), 4);
    }

    #[test]
    fn compares_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x");
        for (here, incoming, expected) in [
            ("abc", "abc", Found::Same),
            ("ab", "abc", Found::Older),
            ("", "abc", Found::Older),
            ("abc", "ab", Found::Newer),
            ("abd", "abc", Found::Different),
            ("abcd", "abd", Found::Different),
        ] {
            fs::write(&path, here).unwrap();
            let mut compare = Compare::new(Some(&path)).unwrap();
            for byte in incoming.as_bytes() {
                compare.write_all(&[*byte]).unwrap();
            }
            assert_eq!(compare.finish().unwrap().0, expected, "{here} {incoming}");
        }
        assert_eq!(
            Compare::new(None).unwrap().finish().unwrap().0,
            Found::Missing
        );
    }
}
