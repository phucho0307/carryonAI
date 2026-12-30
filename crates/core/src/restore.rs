//! The Git half of unpacking. Patches are only ever applied to an index, never
//! directly to files, and Git itself then updates the files from the result.

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use serde::{Deserialize, Serialize};

use crate::entry_path::collision_key;
use crate::fsutil::create_private_file;
use crate::git::{Git, Remote, fields};
use crate::manifest::{Commits, Entry, GIT_BUNDLE, GitRef, Manifest, STAGED_PATCH, UNSTAGED_PATCH};
use crate::pack::Limits;
use crate::{Error, Result};

/// The two states that differ from HEAD, as Git tree ids.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Trees {
    /// What is staged.
    pub staged: String,
    /// The content of the tracked files, with unstaged changes.
    pub files: String,
}

/// How the code of an existing repository will change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RepoChange {
    /// The full name of the branch that is checked out before.
    pub old_branch: Option<String>,
    pub old_commit: String,
    pub branch: Option<String>,
    /// What `branch` points to before. `None` when it does not exist yet.
    pub branch_before: Option<String>,
    pub commit: String,
    /// Other branches and tags to create.
    pub new_refs: Vec<GitRef>,
}

/// Files that were taken out of the bundle.
#[derive(Debug, Default)]
pub(crate) struct GitFiles {
    commits: Option<PathBuf>,
    staged: Option<PathBuf>,
    unstaged: Option<PathBuf>,
}

impl GitFiles {
    /// Takes one of the Git files out of the bundle.
    pub fn extract(&mut self, entry: &Entry, data: &mut dyn BufRead, dir: &Path) -> Result<()> {
        let (name, slot) = match entry.path.as_str() {
            GIT_BUNDLE => ("commits.bundle", &mut self.commits),
            STAGED_PATCH => ("staged.patch", &mut self.staged),
            UNSTAGED_PATCH => ("unstaged.patch", &mut self.unstaged),
            _ => return Ok(()),
        };
        let path = dir.join(name);
        let mut file = create_private_file(&path)?;
        io::copy(data, &mut file).map_err(Error::io("write", &path))?;
        *slot = Some(path);
        Ok(())
    }
}

fn text(path: &Path) -> Result<&str> {
    path.to_str()
        .ok_or_else(|| Error::NonUnicodePath(path.to_path_buf()))
}

/// Adds up the files in the output of `git ls-tree`.
fn count(output: impl Read, known: &HashSet<&[u8]>, limits: Limits) -> Result<()> {
    let action = "list files";
    let mut output = BufReader::new(output);
    let mut line = Vec::new();
    let mut files = 0;
    let mut bytes = 0u64;
    loop {
        line.clear();
        let read = (&mut output).take(MAX_LINE).read_until(0, &mut line);
        if read.map_err(|_| Error::GitOutput(action))? == 0 {
            return Ok(());
        }
        if line.pop() != Some(0) {
            return Err(Error::GitOutput(action));
        }
        if known.contains(line.as_slice()) {
            continue;
        }
        // "<mode> <type> <id> <size>\t<path>", where a submodule has size "-".
        let end = line.iter().position(|b| *b == b'\t').unwrap_or(line.len());
        let size = String::from_utf8_lossy(&line[..end]);
        let size = size.split_whitespace().nth(3).and_then(|s| s.parse().ok());
        files += 1;
        bytes = bytes.saturating_add(size.unwrap_or(0));
        if files > limits.entries {
            return Err(Error::TooManyEntries {
                found: files,
                limit: limits.entries,
            });
        }
        if bytes > limits.size {
            return Err(Error::TooLarge {
                found: bytes,
                limit: limits.size,
            });
        }
    }
}

/// More than any system allows for a path.
const MAX_LINE: u64 = 1 << 20;

const REFLOG: &str = "carryon: unpack";

impl Git {
    /// Makes an empty repository. `id` shows which kind of ids it uses.
    pub(crate) fn init(dir: &Path, id: Option<&str>) -> Result<Self> {
        fs::create_dir_all(dir).map_err(Error::io("create the folder", dir))?;
        let git = Self::at(dir);
        let format = match id {
            Some(id) if id.len() == 64 => "--object-format=sha256",
            _ => "--object-format=sha1",
        };
        git.output("create a repository", &["init", "--quiet", format])?;
        Ok(git)
    }

    /// The only place that uses the network. `parent` must exist.
    pub(crate) fn clone_from(remote: &Remote, parent: &Path, name: &str) -> Result<Self> {
        let action = "clone the repository";
        let args = [
            "clone",
            "--quiet",
            "--no-checkout",
            "--no-recurse-submodules",
            "--origin",
            &remote.name,
            "--",
            &remote.url,
            name,
        ];
        let mut command = Self::at(parent).command(&args);
        command.env("GIT_ALLOW_PROTOCOL", "https:ssh");
        // Lets the user log in, in the way that they set up.
        command.env_remove("GIT_TERMINAL_PROMPT");
        for name in ["GIT_SSH_COMMAND", "GIT_SSH", "GIT_ASKPASS"] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        let out = command.output().map_err(Error::io("run git in", parent))?;
        if !out.status.success() {
            return Err(Error::GitFailed {
                action,
                stderr: String::from_utf8_lossy(&out.stderr).trim().to_owned(),
            });
        }
        Ok(Self::at(&parent.join(name)))
    }

    /// Adds the packed commits, without changing any branch, and works out the
    /// packed changes. Uses and overwrites the index of this handle, which
    /// must not be the real one of an existing project.
    ///
    /// `known` is a version that is here already, and does not count towards
    /// the limits. A small bundle can hold huge files and endless folders.
    pub(crate) fn load(
        &self,
        manifest: &Manifest,
        files: &GitFiles,
        limits: Limits,
        known: Option<&str>,
    ) -> Result<Trees> {
        let info = &manifest.git;
        if let Some(commits) = &files.commits {
            let expected: BTreeSet<(&str, &str)> = match info.commits {
                Commits::Full => info.refs.iter().map(|r| (&*r.name, &*r.id)).collect(),
                _ => BTreeSet::new(),
            };
            let current = info.branch.as_ref().map(|b| format!("refs/heads/{b}"));
            let found = self.unbundle(commits)?;
            let mut others = BTreeSet::new();
            for (name, id) in &found {
                let is_current = name == "HEAD" || Some(name) == current.as_ref();
                if is_current && Some(id) != info.head.as_ref() {
                    return Err(Error::UnsafeBundle(
                        "its commits do not fit together".into(),
                    ));
                }
                if name != "HEAD" && (!is_current || info.commits == Commits::Full) {
                    others.insert((name.as_str(), id.as_str()));
                }
            }
            if others != expected {
                return Err(Error::UnsafeBundle(
                    "its branches do not match its list".into(),
                ));
            }
        }
        if let Some(commit) = &info.head
            && !self.has_commit(commit)?
        {
            return Err(Error::UnsafeBundle("its commits are missing".into()));
        }

        if let Some(commit) = &info.head {
            self.check_size(commit, known, limits)?;
        }

        let action = "apply the packed changes";
        self.output(
            action,
            &["read-tree", info.head.as_deref().unwrap_or("--empty")],
        )?;
        let apply = |patch: &Option<PathBuf>| -> Result<String> {
            if let Some(patch) = patch {
                let args = ["apply", "--cached", "--whitespace=nowarn", text(patch)?];
                let args = [&["-c", "apply.ignoreWhitespace=no"][..], &args].concat();
                self.output(action, &args)?;
            }
            self.text(action, &["write-tree"])
        };
        let trees = Trees {
            staged: apply(&files.staged)?,
            files: apply(&files.unstaged)?,
        };
        self.check_size(&trees.files, known, limits)?;
        Ok(trees)
    }

    /// Counts the files that a version has and `known` does not. Reads the list
    /// piece by piece and stops early, because it can be endless.
    fn check_size(&self, tree: &str, known: Option<&str>, limits: Limits) -> Result<()> {
        let action = "list files";
        let args = ["ls-tree", "-r", "-l", "-z", "--full-tree"];
        let known = match known {
            Some(known) => self.output(action, &[&args[..], &[known]].concat())?,
            None => Vec::new(),
        };
        let known: HashSet<&[u8]> = known.split(|b| *b == 0).collect();
        let mut child = self
            .command(&[&args[..], &[tree]].concat())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(Error::io("run git in", self.root()))?;
        let output = child.stdout.take().ok_or(Error::GitOutput(action))?;
        let result = count(output, &known, limits);
        if result.is_err() {
            // It would go on for a long time.
            let _ = child.kill();
        }
        let status = child.wait();
        result?;
        if !status
            .map_err(Error::io("run git in", self.root()))?
            .success()
        {
            return Err(Error::GitOutput(action));
        }
        Ok(())
    }

    /// Returns the names in the Git bundle with their ids.
    fn unbundle(&self, bundle: &Path) -> Result<Vec<(String, String)>> {
        let action = "read the packed commits";
        let list = self.text(action, &["bundle", "unbundle", text(bundle)?])?;
        let refs = list.lines().map(|line| {
            let (id, name) = line.split_once(' ').ok_or(Error::GitOutput(action))?;
            Ok((name.to_owned(), id.to_owned()))
        });
        let refs = refs.collect::<Result<Vec<_>>>()?;
        // Makes sure that nothing is missing before anything points to it.
        let list = bundle.with_extension("ids");
        let ids: String = refs.iter().map(|(_, id)| format!("{id}\n")).collect();
        fs::write(&list, format!("{ids}--not\n--all\n")).map_err(Error::io("write", &list))?;
        let input = fs::File::open(&list).map_err(Error::io("open", &list))?;
        let out = self
            .command(&["rev-list", "--objects", "--quiet", "--stdin"])
            .stdin(input)
            .output()
            .map_err(Error::io("run git in", self.root()))?;
        if !out.status.success() {
            return Err(Error::GitFailed {
                action,
                stderr: String::from_utf8_lossy(&out.stderr).trim().to_owned(),
            });
        }
        Ok(refs)
    }

    /// Paths that differ between two versions, and whether each exists in the
    /// first and in the second.
    pub(crate) fn differences(&self, from: &str, to: &str) -> Result<Vec<(String, bool, bool)>> {
        let action = "compare versions";
        let args = ["diff-tree", "-r", "-z", "--no-renames", "--name-status"];
        let out = self.output(action, &[&args[..], &[from, to]].concat())?;
        let parts: Vec<String> = fields(&out).collect();
        Ok(parts
            .chunks(2)
            .filter_map(|c| Some((c.get(1)?.clone(), c[0] != "A", c[0] != "D")))
            .collect())
    }

    /// Every path in a version.
    pub(crate) fn names(&self, tree: &str) -> Result<Vec<String>> {
        let args = ["ls-tree", "-r", "-z", "--name-only", tree];
        Ok(fields(&self.output("list files", &args)?).collect())
    }

    /// Fails when a file outside of Git has the name of a tracked file, or is
    /// in a folder with such a name. That could be a link to somewhere else.
    pub(crate) fn check_overlap<'a>(
        &self,
        tree: &str,
        names: impl Iterator<Item = &'a str>,
    ) -> Result<()> {
        let tracked = self.names(tree)?;
        let tracked: BTreeSet<String> = tracked.iter().map(|p| collision_key(p)).collect();
        for name in names {
            let mut place = collision_key(name);
            let inside = format!("{place}/");
            let mut next = tracked.range(inside.clone()..);
            let mut overlap = next.next().is_some_and(|t| t.starts_with(&inside));
            loop {
                overlap = overlap || tracked.contains(&place);
                let Some(end) = place.rfind('/') else { break };
                place.truncate(end);
            }
            if overlap {
                return Err(Error::UnsafeBundle(format!(
                    "{name:?} is both in Git and outside of it"
                )));
            }
        }
        Ok(())
    }

    /// Fills a new project folder, and sets its branches.
    pub(crate) fn fill(&self, manifest: &Manifest, trees: &Trees) -> Result<()> {
        let action = "write the files of the project";
        let info = &manifest.git;
        self.output(action, &["read-tree", "--reset", "-u", &trees.files])?;
        self.output(action, &["read-tree", "-m", &trees.staged])?;
        let branch = info.branch.as_ref().map(|b| format!("refs/heads/{b}"));
        if let Some(branch) = &branch {
            self.output("switch branches", &["symbolic-ref", "HEAD", branch])?;
        }
        if let Some(commit) = &info.head {
            let args = ["update-ref", "--no-deref", "-m", REFLOG];
            let name = branch.as_deref().unwrap_or("HEAD");
            self.output("switch branches", &[&args[..], &[name, commit]].concat())?;
        }
        for GitRef { name, id } in &info.refs {
            if Some(name) != branch.as_ref() {
                self.output("create a branch", &["update-ref", "-m", REFLOG, name, id])?;
            }
        }
        // So that `git pull` works, if the branch was pushed.
        if let (Some(remote), Some(short)) = (&info.remote, &info.branch) {
            let upstream = format!("{}/{short}", remote.name);
            let full = format!("refs/remotes/{upstream}");
            if self
                .run(&["show-ref", "--verify", "--quiet", &full])?
                .status
                .success()
            {
                self.run(&["branch", "--quiet", "--set-upstream-to", &upstream, short])?;
            }
        }
        Ok(())
    }

    /// Changes an existing, clean project. Stopping halfway is fine as long as
    /// `revert` is called afterwards.
    pub(crate) fn update(&self, change: &RepoChange, trees: &Trees) -> Result<()> {
        let action = "update the files of the project";
        self.run(&["update-index", "-q", "--refresh"])?;
        // Fails without changing anything when a file would be lost.
        self.output(
            action,
            &["read-tree", "-m", "-u", &change.old_commit, &trees.files],
        )?;
        let args = ["update-ref", "--no-deref", "-m", REFLOG];
        let update = |name: &str, id: &str, old: &str| {
            let place = [name, id, old];
            self.output("move a branch", &[&args[..], &place].concat())
        };
        // Makes sure that nobody changed them in the meantime.
        let none = "0".repeat(change.commit.len());
        for GitRef { name, id } in &change.new_refs {
            update(name, id, &none)?;
        }
        match &change.branch {
            Some(branch) => {
                let before = change.branch_before.as_deref().unwrap_or(&none);
                update(branch, &change.commit, before)?;
                let args = ["symbolic-ref", "-m", REFLOG, "HEAD", branch];
                self.output("switch branches", &args)?;
            }
            None => {
                update("HEAD", &change.commit, &change.old_commit)?;
            }
        }
        self.output(action, &["read-tree", "-m", &trees.staged])?;
        Ok(())
    }

    fn ref_id(&self, name: &str) -> Result<Option<String>> {
        self.optional(&["rev-parse", "--verify", "--quiet", name])
    }

    /// The branch that is checked out, with its full name.
    pub(crate) fn current_branch(&self) -> Result<Option<String>> {
        self.optional(&["symbolic-ref", "--quiet", "HEAD"])
    }

    /// Lists what was changed since `update`, or while it was running. Leaves
    /// out `own` paths, which are checked separately.
    pub(crate) fn edited(
        &self,
        change: &RepoChange,
        trees: &Trees,
        own: &BTreeSet<&str>,
        finished: bool,
        scratch: &Path,
    ) -> Result<Vec<String>> {
        let mut out = Vec::new();
        let branch = self.current_branch()?;
        let head = self.ref_id("HEAD")?;
        let after = branch == change.branch && head.as_ref() == Some(&change.commit);
        let before = branch == change.old_branch && head.as_ref() == Some(&change.old_commit);
        if !after && (finished || !before) {
            out.push("the current branch or its commits".to_owned());
        }
        if let Some(name) = &change.branch {
            let id = self.ref_id(name)?;
            if id.as_ref() != Some(&change.commit) && (finished || id != change.branch_before) {
                out.push(format!("the branch {name}"));
            }
        }
        for new in &change.new_refs {
            if self.ref_id(&new.name)?.is_some_and(|id| id != new.id) {
                out.push(format!("the branch or tag {}", new.name));
            }
        }
        if finished && !self.is_staged(&trees.staged)? {
            out.push("staged changes".to_owned());
        }
        // A file is fine when it is as before or as after. Then it can be
        // found in Git, and nothing is lost by changing it.
        let not_after = self.changed_from(&trees.files, scratch)?;
        let not_before = self.changed_from(&change.old_commit, scratch)?;
        let old: BTreeSet<String> = self.names(&change.old_commit)?.into_iter().collect();
        let new: BTreeSet<String> = self.names(&trees.files)?.into_iter().collect();
        for path in old.union(&new) {
            let is_after = new.contains(path) && !not_after.contains(path);
            let is_before = old.contains(path) && !not_before.contains(path);
            let exists = || self.root().join(path).symlink_metadata().is_ok();
            if !is_after && !is_before && !own.contains(path.as_str()) && exists() {
                out.push(path.clone());
            }
        }
        Ok(out)
    }

    /// Whether the index holds exactly this version.
    pub(crate) fn is_staged(&self, tree: &str) -> Result<bool> {
        let args = ["diff-index", "--cached", "--quiet", tree];
        Ok(self.run(&args)?.status.success())
    }

    /// Tracked files that differ from a version, or are missing.
    pub(crate) fn changed_from(&self, tree: &str, scratch: &Path) -> Result<BTreeSet<String>> {
        let action = "look for changes";
        let index = scratch.join("compare-index");
        crate::fsutil::remove_all(&index)?;
        // Starting from the real index saves reading every file again.
        let own = self.text(action, &["rev-parse", "--git-path", "index"])?;
        let own = self.root().join(own);
        if let Ok(modified) = own.metadata().and_then(|m| m.modified()) {
            let copy = || {
                fs::copy(&own, &index)?;
                // Git uses this time to notice very recent changes.
                fs::File::options()
                    .write(true)
                    .open(&index)?
                    .set_modified(modified)
            };
            copy().map_err(Error::io("copy", &own))?;
        }
        let git = self.with_index(&index);
        git.output(action, &["read-tree", "--reset", tree])?;
        git.run(&["update-index", "-q", "--refresh"])?;
        let args = ["diff-files", "--name-only", "-z", "--ignore-submodules=all"];
        let out = git.output(action, &args)?;
        crate::fsutil::remove_all(&index)?;
        Ok(fields(&out).collect())
    }

    /// Goes back to how the project was before `update`, no matter how far
    /// that got. `edited` must have found nothing.
    pub(crate) fn revert(&self, change: &RepoChange, trees: &Trees) -> Result<()> {
        let action = "put the files of the project back";
        self.output(action, &["read-tree", "--reset", &trees.files])?;
        self.run(&["update-index", "-q", "--refresh"])?;
        self.output(action, &["read-tree", "--reset", "-u", &change.old_commit])?;

        let action = "put the branches back";
        let args = ["update-ref", "--no-deref", "-m", "carryon: undo"];
        match &change.old_branch {
            Some(branch) => self.output(action, &["symbolic-ref", "HEAD", branch])?,
            None => self.output(action, &[&args[..], &["HEAD", &change.old_commit]].concat())?,
        };
        if let Some(branch) = &change.branch
            && self.ref_id(branch)?.as_ref() == Some(&change.commit)
        {
            match &change.branch_before {
                Some(id) => {
                    self.output(action, &[&args[..], &[branch, id, &change.commit]].concat())?
                }
                None => self.output(action, &["update-ref", "-d", branch, &change.commit])?,
            };
        }
        for GitRef { name, id } in &change.new_refs {
            if self.ref_id(name)?.as_ref() == Some(id) {
                self.output(action, &["update-ref", "-d", name, id])?;
            }
        }
        Ok(())
    }
}
