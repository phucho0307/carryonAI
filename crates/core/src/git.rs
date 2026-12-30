//! Reads Git state through the system `git`, always with argument lists and
//! never through a shell. Nothing here writes to the repository or uses the
//! network.

use std::collections::BTreeSet;
use std::fmt;
use std::fs::File;
use std::io::{self, Seek};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use crate::hash::Hashed;
use crate::manifest::{GitRef, MAX_NEWEST};
use crate::project::canonical;
use crate::remote;
use crate::warning::{Warning, WarningCode, count, list};
use crate::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum GitOperation {
    Merge,
    Rebase,
    CherryPick,
    Revert,
}

impl fmt::Display for GitOperation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Merge => "merge",
            Self::Rebase => "rebase",
            Self::CherryPick => "cherry pick",
            Self::Revert => "revert",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Remote {
    pub name: String,
    /// Never contains credentials.
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GitState {
    /// `None` before the first commit.
    pub head: Option<String>,
    /// `None` when HEAD is detached.
    pub branch: Option<String>,
    /// `None` when there is no remote that another computer could clone.
    pub remote: Option<Remote>,
    /// Commits on HEAD that the remote does not have, as of the last fetch.
    pub unpushed_commits: u64,
    pub staged: Vec<String>,
    pub unstaged: Vec<String>,
    /// Untracked files that are not ignored.
    pub untracked: Vec<String>,
    pub operation: Option<GitOperation>,
    pub unmerged: Vec<String>,
    #[serde(skip)]
    pub(crate) commits_size: u64,
    /// Other repositories inside this one, except submodules.
    #[serde(skip)]
    pub(crate) nested: Vec<String>,
    #[serde(skip)]
    pub(crate) warnings: Vec<Warning>,
}

#[derive(Debug, Clone)]
pub struct Git {
    root: PathBuf,
    /// Used instead of the real index.
    index: Option<PathBuf>,
    /// Where new objects go, and where the repository keeps its own.
    quarantine: Option<(PathBuf, PathBuf)>,
}

impl Git {
    /// Finds the repository that contains `dir`.
    pub fn open(dir: &Path) -> Result<Self> {
        let here = Self::at(dir);
        let found = here.output(
            "find the repository",
            &["rev-parse", "--is-bare-repository"],
        );
        match found {
            Ok(out) if out.starts_with(b"true") => {
                return Err(Error::BareRepository(dir.to_path_buf()));
            }
            Ok(_) => {}
            Err(Error::GitFailed { stderr, .. }) if stderr.contains("not a git repository") => {
                return Err(Error::NotARepository(dir.to_path_buf()));
            }
            Err(e) => return Err(e),
        }
        let top = here.text("find the repository", &["rev-parse", "--show-toplevel"])?;
        Ok(Self::at(&canonical(Path::new(&top))?))
    }

    pub(crate) fn at(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            index: None,
            quarantine: None,
        }
    }

    /// The same repository with another index file, to try something out.
    pub(crate) fn with_index(&self, index: &Path) -> Self {
        Self {
            index: Some(index.to_path_buf()),
            ..self.clone()
        }
    }

    /// The same repository, but everything new is stored in `dir`, which must
    /// not exist yet. The repository itself does not change.
    pub(crate) fn quarantined(&self, dir: &Path) -> Result<Self> {
        let objects = self.text("find its data", &["rev-parse", "--git-path", "objects"])?;
        let objects = canonical(&self.root.join(objects))?;
        crate::fsutil::create_private_dir(dir)?;
        Ok(Self {
            quarantine: Some((dir.to_path_buf(), objects)),
            ..self.with_index(&dir.join("index"))
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new("git");
        for (name, _) in std::env::vars_os() {
            // These can point Git at another repository or change its output.
            let keep = [
                "GIT_CONFIG_GLOBAL",
                "GIT_CONFIG_SYSTEM",
                "GIT_CONFIG_NOSYSTEM",
                "GIT_CEILING_DIRECTORIES",
                "GIT_EXEC_PATH",
            ];
            if name
                .to_str()
                .is_some_and(|n| n.starts_with("GIT_") && !keep.contains(&n))
            {
                command.env_remove(name);
            }
        }
        command
            .current_dir(&self.root)
            .env("LC_ALL", "C")
            // Do not refresh the index file: a scan must not write anything.
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_TERMINAL_PROMPT", "0")
            // No network: a partial clone could otherwise download objects.
            .env("GIT_ALLOW_PROTOCOL", "none")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_LFS_SKIP_SMUDGE", "1")
            .args(["--no-pager", "-c", "core.fsmonitor=false"])
            // A repository must not be able to run its own scripts.
            .args(["-c", "core.hooksPath=/dev/null"])
            // Refuse names that other systems would treat as `.git`.
            .args(["-c", "core.protectHFS=true", "-c", "core.protectNTFS=true"])
            .args(["-c", "submodule.recurse=false"])
            .args(["-c", "gc.auto=0", "-c", "maintenance.auto=false"])
            .args(["-c", "core.quotePath=false"])
            .args(args)
            .stdin(Stdio::null());
        if let Some(index) = &self.index {
            command.env("GIT_INDEX_FILE", index);
        }
        if let Some((new, own)) = &self.quarantine {
            // Quoted, because a plain `:` or `;` would end the path.
            let own = own.to_string_lossy();
            let own = if cfg!(windows) {
                own.replace('\\', "/")
            } else {
                own.replace('\\', "\\\\").replace('"', "\\\"")
            };
            command
                .env("GIT_OBJECT_DIRECTORY", new)
                .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", format!("\"{own}\""));
        }
        command
    }

    /// Runs Git and returns whether it succeeded, with both outputs.
    pub(crate) fn run(&self, args: &[&str]) -> Result<std::process::Output> {
        self.command(args).output().map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => Error::GitNotInstalled,
            _ => Error::io("run git in", &self.root)(e),
        })
    }

    pub(crate) fn output(&self, action: &'static str, args: &[&str]) -> Result<Vec<u8>> {
        let out = self.run(args)?;
        if out.status.success() {
            return Ok(out.stdout);
        }
        Err(Error::GitFailed {
            action,
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_owned(),
        })
    }

    pub(crate) fn text(&self, action: &'static str, args: &[&str]) -> Result<String> {
        let out =
            String::from_utf8(self.output(action, args)?).map_err(|_| Error::GitOutput(action))?;
        Ok(out.trim_end_matches(['\n', '\r']).to_owned())
    }

    /// Like `text`, but a failure means that the value does not exist.
    pub(crate) fn optional(&self, args: &[&str]) -> Result<Option<String>> {
        let out = self.run(args)?;
        let text = String::from_utf8_lossy(&out.stdout).trim_end().to_owned();
        Ok((out.status.success() && !text.is_empty()).then_some(text))
    }

    /// Runs Git with its output going to a nameless temporary file, which
    /// disappears even when this process is killed.
    fn to_file(&self, action: &'static str, args: &[&str]) -> Result<File> {
        let failed = || Error::io("create a file in", std::env::temp_dir());
        let mut file = tempfile::tempfile().map_err(failed())?;
        let out = self
            .command(args)
            .stdout(file.try_clone().map_err(failed())?)
            .output()
            .map_err(Error::io("run git in", &self.root))?;
        if !out.status.success() {
            return Err(Error::GitFailed {
                action,
                stderr: String::from_utf8_lossy(&out.stderr).trim().to_owned(),
            });
        }
        file.rewind().map_err(failed())?;
        Ok(file)
    }

    /// A patch from HEAD to the index, or from the index to the files. The
    /// options undo user settings that would make it impossible to apply.
    pub(crate) fn patch(&self, staged: bool) -> Result<File> {
        self.to_file("save your changes", &patch_arguments(staged))
    }

    /// The hash of the same patch, without storing it anywhere.
    pub(crate) fn patch_hash(&self, staged: bool) -> Result<Option<String>> {
        let failed = || Error::io("run git in", &self.root);
        let mut child = self
            .command(&patch_arguments(staged))
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(failed())?;
        let Some(output) = child.stdout.take() else {
            return Err(Error::GitOutput("compare changes"));
        };
        let mut output = Hashed::new(output);
        io::copy(&mut output, &mut io::sink()).map_err(failed())?;
        if !child.wait().map_err(failed())?.success() {
            return Err(Error::GitOutput("compare changes"));
        }
        let (size, hash) = output.finish();
        Ok((size > 0).then_some(hash))
    }

    /// Puts commits into a Git bundle. Returns `None` when there are none.
    pub(crate) fn bundle(&self, state: &GitState, full: bool) -> Result<Option<CommitBundle>> {
        let action = "save your commits";
        if state.head.is_none() {
            return Ok(None);
        }
        let known = state
            .remote
            .as_ref()
            .filter(|_| !full)
            .map(|r| format!("--remotes={}", r.name));
        let current = state.branch.as_ref().map(|b| format!("refs/heads/{b}"));
        let mut range = vec!["HEAD"];
        match &known {
            Some(known) => {
                range.extend(current.as_deref());
                range.extend(["--not", known]);
            }
            // Naming the current branch as well would store it twice.
            None => range.extend(["--branches", "--tags"]),
        }
        let commits = self.text(
            action,
            &[&["rev-list", "--boundary"][..], &range[..]].concat(),
        )?;
        let (requires, commits): (Vec<&str>, Vec<&str>) =
            commits.lines().partition(|l| l.starts_with('-'));
        if commits.is_empty() {
            return Ok(None);
        }
        // The parents of these commits are missing, so a bundle that holds one
        // of them could not be opened.
        let shallow = self.text(action, &["rev-parse", "--git-path", "shallow"])?;
        let shallow = std::fs::read_to_string(self.root.join(shallow)).unwrap_or_default();
        let shallow: BTreeSet<&str> = shallow.lines().collect();
        if commits.iter().any(|c| shallow.contains(c)) {
            return Err(Error::ShallowRepository);
        }
        let requires = requires.iter().map(|l| l[1..].to_owned()).collect();
        let count = format!("--max-count={MAX_NEWEST}");
        let mut newest = vec!["rev-list", &count, "HEAD"];
        newest.extend(known.iter().flat_map(|known| ["--not", known]));
        let newest = self.text(action, &newest)?;
        let args = [&["bundle", "create", "--quiet", "-"][..], &range[..]].concat();
        Ok(Some(CommitBundle {
            file: self.to_file(action, &args)?,
            requires,
            newest: newest.lines().map(str::to_owned).collect(),
            refs: if full { self.refs()? } else { Vec::new() },
        }))
    }

    pub(crate) fn number(&self, action: &'static str, args: &[&str]) -> Result<u64> {
        self.text(action, args)?
            .parse()
            .map_err(|_| Error::GitOutput(action))
    }

    /// Every branch and tag.
    pub(crate) fn refs(&self) -> Result<Vec<GitRef>> {
        let action = "list branches";
        let format = "--format=%(objectname) %(refname)";
        let out = self.text(action, &["for-each-ref", format, "refs/heads", "refs/tags"])?;
        let refs = out.lines().map(|line| {
            let (id, name) = line.split_once(' ').ok_or(Error::GitOutput(action))?;
            Ok(GitRef {
                name: name.to_owned(),
                id: id.to_owned(),
            })
        });
        refs.collect()
    }

    pub(crate) fn has_commit(&self, id: &str) -> Result<bool> {
        let found = self.run(&["cat-file", "-e", &format!("{id}^{{commit}}")])?;
        Ok(found.status.success())
    }

    /// Both commits must exist.
    pub(crate) fn is_ancestor(&self, older: &str, newer: &str) -> Result<bool> {
        let found = self.run(&["merge-base", "--is-ancestor", older, newer])?;
        Ok(found.status.success())
    }

    /// Every path that Git tracks.
    /// The size of the whole history on disk.
    pub(crate) fn history_size(&self) -> Result<u64> {
        let action = "measure the history";
        let text = self.text(action, &["count-objects", "-v"])?;
        let field = |name| {
            let value = text.lines().find_map(|l| l.strip_prefix(name));
            value.and_then(|v| v.trim().parse::<u64>().ok())
        };
        let kib = field("size:").unwrap_or(0) + field("size-pack:").unwrap_or(0);
        Ok(kib * 1024)
    }

    pub(crate) fn tracked(&self) -> Result<BTreeSet<String>> {
        let out = self.output("list tracked files", &["ls-files", "-z"])?;
        Ok(fields(&out).collect())
    }

    /// The first commits of the history, which identify the repository.
    pub(crate) fn roots(&self) -> Result<Vec<String>> {
        let roots = self.optional(&["rev-list", "--max-parents=0", "HEAD"])?;
        Ok(roots.map_or_else(Vec::new, |r| r.lines().map(str::to_owned).collect()))
    }

    /// Other checkouts of the same repository that lie inside this one.
    pub(crate) fn inner_worktrees(&self) -> Result<Vec<PathBuf>> {
        let out = self.text("list worktrees", &["worktree", "list", "--porcelain"])?;
        Ok(out
            .lines()
            .filter_map(|l| l.strip_prefix("worktree "))
            .filter_map(|p| canonical(Path::new(p)).ok())
            .filter(|p| *p != self.root && p.starts_with(&self.root))
            .collect())
    }

    pub fn state(&self) -> Result<GitState> {
        let mut warnings = Vec::new();
        let head = self.optional(&["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])?;
        let branch = self.optional(&["symbolic-ref", "--short", "--quiet", "HEAD"])?;
        let operation = self.operation()?;
        if let Some(operation) = operation {
            warnings.push(Warning::new(
                WarningCode::GitOperationInProgress,
                format!("A {operation} is in progress. Finish or abort it before packing."),
            ));
        }
        let changes = self.changes()?;
        if !changes.unmerged.is_empty() {
            warnings.push(Warning::new(
                WarningCode::UnmergedFiles,
                format!(
                    "These files have unresolved conflicts: {}. Resolve them before packing.",
                    list(&changes.unmerged)
                ),
            ));
        }
        if !changes.nested.is_empty() {
            warnings.push(Warning::new(
                WarningCode::FileSkipped,
                format!(
                    "Other Git repositories inside this one are not included: {}.",
                    list(&changes.nested)
                ),
            ));
        }
        if !changes.unreadable.is_empty() {
            warnings.push(Warning::new(
                WarningCode::FileSkipped,
                format!(
                    "Untracked files whose names are not valid Unicode are not included: {}.",
                    list(&changes.unreadable)
                ),
            ));
        }
        let remote = self.remote(branch.as_deref(), &mut warnings)?;
        let (unpushed_commits, commits_size) = match &head {
            Some(_) => self.unpushed(remote.as_ref())?,
            None => (0, 0),
        };
        if let Some(remote) = &remote {
            self.warn_other_branches(branch.as_deref(), remote, &mut warnings)?;
        }
        self.warn_untransferable(&changes, &mut warnings)?;
        Ok(GitState {
            head,
            branch,
            remote,
            unpushed_commits,
            staged: changes.staged,
            unstaged: changes.unstaged,
            untracked: changes.untracked,
            operation,
            unmerged: changes.unmerged,
            commits_size,
            nested: changes.nested,
            warnings,
        })
    }

    fn operation(&self) -> Result<Option<GitOperation>> {
        for (file, operation) in [
            ("rebase-merge", GitOperation::Rebase),
            ("rebase-apply", GitOperation::Rebase),
            ("MERGE_HEAD", GitOperation::Merge),
            ("CHERRY_PICK_HEAD", GitOperation::CherryPick),
            ("REVERT_HEAD", GitOperation::Revert),
        ] {
            // Asking Git gives the right place in linked worktrees too.
            let path = self.text(
                "check for unfinished operations",
                &["rev-parse", "--git-path", file],
            )?;
            if self.root.join(path).exists() {
                return Ok(Some(operation));
            }
        }
        Ok(None)
    }

    fn changes(&self) -> Result<Changes> {
        let action = "read the status";
        let out = self.output(
            action,
            &[
                "status",
                "--porcelain=v2",
                "-z",
                "--no-renames",
                "--untracked-files=all",
                "--ignore-submodules=dirty",
            ],
        )?;
        let mut changes = Changes::default();
        for record in out.split(|b| *b == 0).filter(|r| !r.is_empty()) {
            let raw = |from: usize| record.splitn(from + 1, |b| *b == b' ').nth(from);
            let path = |from: usize| {
                raw(from)
                    .map(|p| String::from_utf8_lossy(p).into_owned())
                    .ok_or(Error::GitOutput(action))
            };
            match record[0] {
                b'1' => {
                    let path = path(8)?;
                    let (x, y) = (record.get(2), record.get(3));
                    if x.is_some_and(|x| *x != b'.') {
                        changes.staged.push(path.clone());
                    }
                    if y.is_some_and(|y| *y != b'.') {
                        changes.unstaged.push(path);
                    }
                }
                b'u' => changes.unmerged.push(path(10)?),
                b'?' => {
                    let path = path(1)?;
                    if raw(1).is_some_and(|p| std::str::from_utf8(p).is_err()) {
                        changes.unreadable.push(path);
                    } else if path.ends_with('/') {
                        changes.nested.push(path);
                    } else {
                        changes.untracked.push(path);
                    }
                }
                _ => return Err(Error::GitOutput(action)),
            }
        }
        Ok(changes)
    }

    /// The remote another computer should clone: the one the branch follows,
    /// then `origin`, then the first one.
    fn remote(&self, branch: Option<&str>, warnings: &mut Vec<Warning>) -> Result<Option<Remote>> {
        let names = self.text("list remotes", &["remote"])?;
        let names: Vec<&str> = names.lines().collect();
        let followed = match branch {
            Some(b) => self.optional(&["config", "--get", &format!("branch.{b}.remote")])?,
            None => None,
        };
        let Some(name) = followed
            .as_deref()
            .into_iter()
            .chain(["origin"])
            .find(|n| names.contains(n))
            .or(names.first().copied())
        else {
            return Ok(None);
        };
        let url = self.optional(&["remote", "get-url", "--", name])?;
        let url = url.as_deref().and_then(remote::sanitize);
        if url.is_none() {
            // The address itself could hold a password, so do not repeat it.
            warnings.push(Warning::new(
                WarningCode::RemoteNotTransferable,
                format!(
                    "The remote '{name}' is not an https or ssh address, so another computer \
                     cannot be told to clone it. The full history will be packed instead."
                ),
            ));
        }
        Ok(url.map(|url| Remote {
            name: name.to_owned(),
            url,
        }))
    }

    fn unpushed(&self, remote: Option<&Remote>) -> Result<(u64, u64)> {
        let known = remote.map(|r| format!("--remotes={}", r.name));
        let mut range = vec!["HEAD"];
        if let Some(known) = &known {
            range.extend(["--not", known]);
        } else {
            range.extend(["--branches", "--tags"]);
        }
        let with = |first: &[&'static str]| [first, &range].concat();
        let commits = self.number("count unpushed commits", &with(&["rev-list", "--count"]))?;
        if commits == 0 {
            return Ok((0, 0));
        }
        // Only an estimate, and older Git versions cannot give it.
        let size = self
            .optional(&with(&["rev-list", "--disk-usage", "--objects"]))?
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        Ok((commits, size))
    }

    fn warn_other_branches(
        &self,
        current: Option<&str>,
        remote: &Remote,
        warnings: &mut Vec<Warning>,
    ) -> Result<()> {
        let action = "list branches";
        let known = format!("--remotes={}", remote.name);
        let refs = self.text(
            action,
            &["for-each-ref", "--format=%(refname)", "refs/heads"],
        )?;
        let mut unpushed = Vec::new();
        for full in refs.lines() {
            let name = full.trim_start_matches("refs/heads/");
            if Some(name) == current {
                continue;
            }
            let args = ["rev-list", "-n", "1", full, "--not", "HEAD", &known];
            if self.optional(&args)?.is_some() {
                unpushed.push(name.to_owned());
            }
        }
        if !unpushed.is_empty() {
            warnings.push(Warning::new(
                WarningCode::OtherBranchesUnpushed,
                format!(
                    "Only the current branch is included. Other branches also have unpushed \
                     commits: {}.",
                    list(&unpushed)
                ),
            ));
        }
        Ok(())
    }

    fn warn_untransferable(&self, changes: &Changes, warnings: &mut Vec<Warning>) -> Result<()> {
        let staged = self.output("list submodules", &["ls-files", "-s", "-z"])?;
        let submodules: Vec<String> = fields(&staged)
            .filter(|r| r.starts_with("160000 "))
            .filter_map(|r| r.split_once('\t').map(|(_, path)| path.to_owned()))
            .collect();
        if !submodules.is_empty() {
            warnings.push(Warning::new(
                WarningCode::Submodules,
                format!(
                    "Work inside submodules is not included: {}.",
                    list(&submodules)
                ),
            ));
        }

        let lfs = self.output(
            "list Git LFS files",
            &["ls-files", "-z", "--", ":(attr:filter=lfs)"],
        )?;
        let lfs: Vec<String> = fields(&lfs).collect();
        if !lfs.is_empty() {
            let changed: Vec<String> = lfs
                .into_iter()
                .filter(|p| changes.staged.contains(p) || changes.unstaged.contains(p))
                .collect();
            let message = if changed.is_empty() {
                "This repository uses Git LFS. LFS files are not included, so run 'git lfs pull' \
                 on the other computer."
                    .to_owned()
            } else {
                format!(
                    "Your changes to these Git LFS files will be LOST, because only their \
                     pointers can be packed: {}. Push them or copy them yourself.",
                    list(&changed)
                )
            };
            warnings.push(Warning::new(WarningCode::LfsChanges, message));
        }

        let stashes = self
            .optional(&["stash", "list", "--format=%H"])?
            .map_or(0, |s| s.lines().count());
        if stashes > 0 {
            warnings.push(Warning::new(
                WarningCode::Stashes,
                format!(
                    "{} will not be included.",
                    count(stashes, "Git stash", "Git stashes")
                ),
            ));
        }

        // `S` is skip-worktree and lower case is assume-unchanged. Git does not
        // report changes to these files, so they would be left behind silently.
        let flags = self.output("list tracked files", &["ls-files", "-v", "-z"])?;
        let hidden: Vec<String> = fields(&flags)
            .filter_map(|r| r.split_once(' ').map(|(t, p)| (t.to_owned(), p.to_owned())))
            .filter(|(tag, path)| {
                let hidden = tag == "S" || tag.chars().all(|c| c.is_ascii_lowercase());
                hidden && self.root.join(path).exists()
            })
            .map(|(_, path)| path)
            .collect();
        if !hidden.is_empty() {
            warnings.push(Warning::new(
                WarningCode::HiddenChanges,
                format!(
                    "Git was told to ignore changes to these files, so any changes will not be \
                     included: {}.",
                    list(&hidden)
                ),
            ));
        }
        Ok(())
    }
}

pub(crate) struct CommitBundle {
    pub file: File,
    /// Commits the target must already have, from the remote.
    pub requires: Vec<String>,
    pub newest: Vec<String>,
    pub refs: Vec<GitRef>,
}

#[derive(Default)]
struct Changes {
    staged: Vec<String>,
    unstaged: Vec<String>,
    unmerged: Vec<String>,
    untracked: Vec<String>,
    nested: Vec<String>,
    unreadable: Vec<String>,
}

pub(crate) fn fields(out: &[u8]) -> impl Iterator<Item = String> {
    out.split(|b| *b == 0)
        .filter(|f| !f.is_empty())
        .map(|f| String::from_utf8_lossy(f).into_owned())
}

fn patch_arguments(staged: bool) -> Vec<&'static str> {
    let mut args = vec![
        "diff",
        "--binary",
        "--full-index",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--no-renames",
        "--no-relative",
        "--submodule=short",
        "--ignore-submodules=dirty",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        "-U3",
    ];
    if staged {
        args.push("--cached");
    }
    args
}
