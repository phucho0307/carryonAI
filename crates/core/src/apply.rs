//! Carries out a plan. The order is: take everything out of the bundle into a
//! private folder, try the code changes, make backups, write the journal, and
//! only then change the target. A failure takes everything back.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::agent::AgentAdapter;
use crate::bundle::Bundle;
use crate::entry_path::collision_key;
use crate::fsutil::{
    create_new_private_dir, create_private_dir, create_private_file, look, remove_all,
};
use crate::git::Git;
use crate::hash::hash_file;
use crate::journal::{Backup, Contents, Journal, PROJECT, Step, SwapLibrary, WriteFile};
use crate::library;
use crate::manifest::{Commits, Entry, EntryKind, Library, Manifest};
use crate::pack::Limits;
use crate::restore::{GitFiles, RepoChange, Trees};
use crate::state::Locked;
use crate::unpack::{
    Base, CodePlan, PlannedWrite, Target, UnpackPlan, copy_chat_file, inspect, plan_update, resolve,
};
use crate::warning::list;
use crate::{Error, Result};

/// What an unpack is doing now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Reading the bundle and trying the changes. The target is unchanged.
    Preparing,
    /// Downloading the repository.
    Cloning,
    /// Changing the target.
    Writing,
    Finishing,
}

/// Called before each step. Everything is taken back when it returns `false`.
pub type Progress<'a> = &'a mut dyn FnMut(Stage) -> bool;

fn go_on(progress: Progress<'_>, stage: Stage) -> Result<()> {
    if progress(stage) {
        Ok(())
    } else {
        Err(Error::Cancelled)
    }
}

/// A file that was taken out of the bundle.
struct Staged {
    /// Name in the folder of this unpack.
    source: PathBuf,
    sha256: String,
}

impl UnpackPlan {
    /// Makes the changes that the plan describes. Returns a name for `undo`.
    pub fn apply(&self, bundle: &Bundle, progress: Progress<'_>) -> Result<String> {
        let locked = self.options.state.lock()?;
        let (id, dir) = locked.begin()?;
        let mut work = Work {
            limits: bundle.limits(),
            plan: self,
            manifest: bundle.manifest(),
            journal: Journal::new(&id, &self.target),
            id,
            dir,
            staged: BTreeMap::new(),
            git_files: GitFiles::default(),
            backups: 0,
            libraries: Vec::new(),
        };
        let result = work.run(bundle, progress);
        work.finish(&locked, result)
    }
}

struct Work<'a> {
    limits: Limits,
    plan: &'a UnpackPlan,
    manifest: &'a Manifest,
    journal: Journal,
    id: String,
    dir: PathBuf,
    staged: BTreeMap<String, Staged>,
    git_files: GitFiles,
    backups: usize,
    /// Library folders, and where they are written first.
    libraries: Vec<(Library, PathBuf)>,
}

impl Work<'_> {
    fn run(&mut self, bundle: &Bundle, progress: Progress<'_>) -> Result<()> {
        go_on(progress, Stage::Preparing)?;
        let target = self.recheck()?;
        self.take_out(bundle)?;
        go_on(progress, Stage::Preparing)?;

        let mut writes = self.plan.writes.clone();
        let mut code = None;
        let mut rewritten = BTreeSet::new();
        match &target {
            Target::New if self.plan.options.code => {
                self.create_project(bundle, progress)?;
                writes.retain(|w| w.base != Base::Project);
            }
            Target::Repository(git) => {
                if let Some(change) = &self.plan.repo {
                    let (trees, removed) = self.try_update(git, change)?;
                    rewritten = self.add_removed(&mut writes, &removed);
                    // Now for real. This only adds data that nothing uses yet.
                    let index = self.dir.join("load-index");
                    let known = Some(change.old_commit.as_str());
                    let loaded = git.with_index(&index).load(
                        self.manifest,
                        &self.git_files,
                        self.limits,
                        known,
                    )?;
                    if loaded != trees {
                        return Err(Error::GitOutput("apply the packed changes"));
                    }
                    code = Some(Step::UpdateRepo {
                        root: git.root().to_path_buf(),
                        change: change.clone(),
                        trees,
                    });
                }
            }
            _ => {}
        }
        let mut steps = Vec::from_iter(code);
        steps.extend(self.file_steps(&writes, &rewritten)?);
        if let Target::Repository(git) = &target {
            steps.extend(self.library_steps(git)?);
        }
        self.execute(steps, bundle, progress)?;
        go_on(progress, Stage::Finishing)
    }

    /// The target can have changed while the user was reading the plan.
    fn recheck(&self) -> Result<Target> {
        let target = inspect(&self.plan.target, self.plan.options.code)?;
        if matches!(target, Target::New) != self.plan.creates_target {
            return Err(Error::ChangedSincePlan);
        }
        if let (Target::Repository(git), true) = (&target, self.plan.options.code) {
            let (code, repo) = plan_update(git, self.manifest, &mut Vec::new())?;
            if code != self.plan.code || repo != self.plan.repo {
                return Err(Error::ChangedSincePlan);
            }
        }
        Ok(target)
    }

    /// Writes what is needed from the bundle into the private folder.
    fn take_out(&mut self, bundle: &Bundle) -> Result<()> {
        let plan = self.plan;
        let adapters = plan.options.agents.adapters();
        let mut wanted: BTreeMap<&str, Option<&PlannedWrite>> = BTreeMap::new();
        // Also files that need no change now, because updating the code can
        // remove them.
        let files: BTreeSet<&str> = plan.files.iter().map(|f| f.path.as_str()).collect();
        for entry in &self.manifest.entries {
            if entry.project_path().is_some_and(|p| files.contains(p)) {
                wanted.insert(&entry.path, None);
            }
        }
        wanted.extend(plan.writes.iter().map(|w| (w.entry.as_str(), Some(w))));

        let new = self.dir.join("new");
        let git_dir = self.dir.join("git");
        create_private_dir(&git_dir)?;
        let git_files = &mut self.git_files;
        let staged = &mut self.staged;
        bundle.read(|entry, data| {
            if matches!(
                entry.kind,
                EntryKind::GitBundle | EntryKind::StagedPatch | EntryKind::UnstagedPatch
            ) {
                return if plan.options.code {
                    git_files.extract(entry, data, &git_dir)
                } else {
                    Ok(())
                };
            }
            let Some(write) = wanted.get(entry.path.as_str()) else {
                return Ok(());
            };
            let name = staged.len().to_string();
            let path = new.join(&name);
            let mut output = io::BufWriter::new(create_private_file(&path)?);
            match write {
                Some(write) if entry.kind == EntryKind::Session => {
                    let adapter = find(&adapters, write)?;
                    let id = write.id.as_ref().map(|(a, b)| (a.as_str(), b.as_str()));
                    copy_chat_file(adapter, &plan.paths, id, &write.place, data, &mut output)?;
                }
                _ => {
                    io::copy(data, &mut output).map_err(Error::io("write", &path))?;
                }
            }
            output.flush().map_err(Error::io("write", &path))?;
            let sha256 = hash_file(&path).map_err(Error::io("read", &path))?;
            let source = Path::new("new").join(name);
            staged.insert(entry.path.clone(), Staged { source, sha256 });
            Ok(())
        })
    }

    /// Does everything in a separate store first, so that a problem shows
    /// before the target changes. Returns the files that Git will remove.
    fn try_update(&self, git: &Git, change: &RepoChange) -> Result<(Trees, Vec<String>)> {
        let trial = git.quarantined(&self.dir.join("git/objects"))?;
        let known = Some(change.old_commit.as_str());
        let trees = trial.load(self.manifest, &self.git_files, self.limits, known)?;
        let short = self.manifest.git.branch.clone().unwrap_or_default();
        if let Some(before) = &change.branch_before
            && !trial.is_ancestor(before, &change.commit)?
        {
            return Err(Error::TargetHasOtherCommits(short));
        }
        let names = self.project_names();
        trial.check_overlap(&trees.files, names.iter().map(String::as_str))?;

        let mut in_the_way = Vec::new();
        let mut removed = Vec::new();
        for (path, before, after) in trial.differences(&change.old_commit, &trees.files)? {
            // Git may silently replace files that it ignores.
            if !before && !matches!(look(git.root(), &path), Ok(None)) && is_untracked(git, &path)?
            {
                in_the_way.push(path.clone());
            }
            if !after {
                removed.push(path);
            }
        }
        if !in_the_way.is_empty() {
            return Err(Error::TargetNotClean(list(&in_the_way)));
        }
        Ok((trees, removed))
    }

    /// Files that are tracked here, but no longer on the other computer, are
    /// removed by Git. They have to be written again afterwards. Returns their
    /// names in the bundle.
    fn add_removed(&self, writes: &mut Vec<PlannedWrite>, removed: &[String]) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let removed: BTreeSet<String> = removed.iter().map(|p| collision_key(p)).collect();
        for entry in &self.manifest.entries {
            let Some(place) = entry.project_path() else {
                continue;
            };
            if !removed.contains(&collision_key(place)) || !self.staged.contains_key(&entry.path) {
                continue;
            }
            writes.retain(|w| w.entry != entry.path);
            writes.push(PlannedWrite {
                entry: entry.path.clone(),
                base: Base::Project,
                place: place.to_owned(),
                before: None,
                id: None,
                removes: None,
            });
            out.insert(entry.path.clone());
        }
        out
    }

    fn written_libraries(&self) -> impl Iterator<Item = &Library> {
        let planned = self.plan.libraries.iter().filter(|l| l.is_written());
        planned.filter_map(|p| self.manifest.libraries.iter().find(|l| l.path == p.path))
    }

    /// Empty folders, and libraries that are swapped in at the end.
    fn library_steps(&mut self, git: &Git) -> Result<Vec<Step>> {
        let target = &self.plan.target;
        let mut steps = Vec::new();
        for folder in &self.plan.folders {
            steps.extend(missing_dirs(&target.join(folder), false));
        }
        let libraries: Vec<Library> = self.written_libraries().cloned().collect();
        if libraries.is_empty() {
            return Ok(steps);
        }
        // On the same disk as the project, and out of sight for Git.
        let git_dir = git.text("find its folder", &["rev-parse", "--absolute-git-dir"])?;
        let work = Path::new(&git_dir).join("carryon").join(&self.id);
        for (n, library) in libraries.into_iter().enumerate() {
            let path = target.join(&library.path);
            steps.extend(missing_dirs(path.parent().unwrap_or(target), false));
            let step = SwapLibrary {
                replaces: path.symlink_metadata().is_ok(),
                path,
                work: work.clone(),
                number: n,
            };
            self.libraries.push((library, step.new_folder()));
            steps.push(Step::SwapLibrary(step));
        }
        Ok(steps)
    }

    /// Prepares a complete project next to the target, and moves it there.
    fn create_project(&mut self, bundle: &Bundle, progress: Progress<'_>) -> Result<()> {
        let target = self.plan.target.clone();
        let parent = target
            .parent()
            .ok_or_else(|| Error::InTheWay(target.clone()))?
            .to_path_buf();
        let staging = parent.join(format!(".carryon-{}", self.id));
        let mut steps = missing_dirs(&parent, false);
        steps.push(Step::CreateProject {
            path: target.clone(),
            staging: staging.clone(),
            existed: target.exists(),
            contents: None,
        });
        self.journal.steps = steps;
        self.journal.save(&self.dir)?;
        for step in &self.journal.steps {
            if let Step::CreateDir { .. } = step {
                step.run(&self.dir, &self.id)?;
            }
        }
        create_new_private_dir(&staging)?;

        let info = &self.manifest.git;
        let project = staging.join(PROJECT);
        let git = if let CodePlan::Clone { remote } = &self.plan.code {
            go_on(progress, Stage::Cloning)?;
            let git = Git::clone_from(remote, &staging, PROJECT)?;
            let needed = match info.commits {
                Commits::None => Vec::from_iter(info.head.clone()),
                _ => info.requires.clone(),
            };
            for id in &needed {
                if !git.has_commit(id)? {
                    return Err(Error::RemoteLacksCommits);
                }
            }
            git
        } else {
            let git = Git::init(&project, info.head.as_deref())?;
            if let Some(remote) = &info.remote {
                let args = ["remote", "add", "--", &remote.name, &remote.url];
                git.output("add the remote", &args)?;
            }
            git
        };
        go_on(progress, Stage::Preparing)?;
        let trees = git.load(self.manifest, &self.git_files, self.limits, None)?;
        let names = self.project_names();
        git.check_overlap(&trees.files, names.iter().map(String::as_str))?;
        // Git needs its rules for line endings before it writes the other files,
        // also when they are not committed yet.
        let mut own = self.write_own_files(&project, is_attributes)?;
        git.fill(self.manifest, &trees)?;
        own.extend(self.write_own_files(&project, |place| !is_attributes(place))?);

        for folder in &self.manifest.folders {
            for step in missing_dirs(&project.join(folder), false) {
                step.run(&self.dir, &self.id)?;
            }
        }
        let mut places = Vec::new();
        for library in self.written_libraries() {
            let place = project.join(&library.path);
            for step in missing_dirs(place.parent().unwrap_or(&project), false) {
                step.run(&self.dir, &self.id)?;
            }
            places.push((library.clone(), place));
        }
        library::write(bundle, &places)?;
        let libraries = places.into_iter().map(|(l, _)| l.path).collect();

        let recorded = Contents::record(&git, trees, own, libraries)?;
        if let Some(Step::CreateProject { contents, .. }) = self.journal.steps.last_mut() {
            *contents = Some(recorded);
        }
        self.journal.save(&self.dir)?;
        go_on(progress, Stage::Writing)?;
        let step = &self.journal.steps[self.journal.steps.len() - 1];
        step.run(&self.dir, &self.id)
    }

    /// Writes the files of a new project that are not in Git. Returns their
    /// places and hashes.
    fn write_own_files(
        &self,
        project: &Path,
        wanted: impl Fn(&str) -> bool,
    ) -> Result<Vec<(String, String)>> {
        let mut own = Vec::new();
        for entry in &self.manifest.entries {
            let (Some(place), Some(staged)) = (entry.project_path(), self.staged.get(&entry.path))
            else {
                continue;
            };
            if !wanted(place) {
                continue;
            }
            for step in missing_dirs(project.join(place).parent().unwrap_or(project), false) {
                step.run(&self.dir, &self.id)?;
            }
            let write = write_file(entry, staged, project, place, None);
            write.run(&self.dir, &self.id, entry.kind == EntryKind::Env)?;
            own.push((place.to_owned(), staged.sha256.clone()));
        }
        Ok(own)
    }

    /// Makes the backups, and lists the steps for single files.
    fn file_steps(
        &mut self,
        writes: &[PlannedWrite],
        removed: &BTreeSet<String>,
    ) -> Result<Vec<Step>> {
        let entries: BTreeMap<&str, &Entry> = self
            .manifest
            .entries
            .iter()
            .map(|e| (e.path.as_str(), e))
            .collect();
        let adapters = self.plan.options.agents.adapters();
        let mut dirs = Vec::new();
        let mut files = Vec::new();
        for write in writes {
            let base = match write.base {
                Base::Project => self.plan.target.clone(),
                Base::Agent(_) => resolve(find(&adapters, write)?.root())?,
            };
            let private = write.base != Base::Project;
            let path = base.join(&write.place);
            let parent = path.parent().unwrap_or(&base);
            let mut missing = missing_dirs(parent, private);
            if removed.contains(&write.entry) {
                // Git also removes the folder when it was the last file in it.
                let below = parent.ancestors().take_while(|p| **p != *base);
                missing = below.map(|p| create_dir(p, private)).collect();
                missing.reverse();
            }
            for step in missing {
                let is_same = |d: &Step| {
                    matches!((d, &step), (Step::CreateDir { path: a, .. },
                    Step::CreateDir { path: b, .. }) if a == b)
                };
                if !dirs.iter().any(is_same) {
                    dirs.push(step);
                }
            }
            let before = match &write.before {
                Some(hash) => Some(self.back_up(&base, &write.place, hash)?),
                None => None,
            };
            let (Some(entry), Some(staged)) = (
                entries.get(write.entry.as_str()),
                self.staged.get(&write.entry),
            ) else {
                return Err(Error::ChangedSincePlan);
            };
            files.push(Step::WriteFile(write_file(
                entry,
                staged,
                &base,
                &write.place,
                before,
            )));
            if let Some((place, hash)) = &write.removes {
                files.push(Step::RemoveFile {
                    backup: self.back_up(&base, place, hash)?,
                    base: base.clone(),
                    place: place.clone(),
                });
            }
        }
        dirs.extend(files);
        Ok(dirs)
    }

    fn back_up(&mut self, base: &Path, place: &str, hash: &str) -> Result<Backup> {
        self.backups += 1;
        Backup::create(base, place, hash, &self.dir, self.backups)
    }

    fn execute(&mut self, steps: Vec<Step>, bundle: &Bundle, progress: Progress<'_>) -> Result<()> {
        let done = self.journal.steps.len();
        self.journal.steps.extend(steps);
        self.journal.save(&self.dir)?;
        // The slow part comes first, while the target is still unchanged.
        for (_, place) in &self.libraries {
            create_private_dir(place.parent().unwrap_or(place))?;
        }
        library::write(bundle, &self.libraries)?;
        for step in &self.journal.steps[done..] {
            go_on(progress, Stage::Writing)?;
            step.run(&self.dir, &self.id)?;
        }
        Ok(())
    }

    fn project_names(&self) -> Vec<String> {
        let staged = self.manifest.entries.iter();
        staged
            .filter(|e| self.staged.contains_key(&e.path))
            .filter_map(|e| e.project_path().map(str::to_owned))
            .chain(self.written_libraries().map(|l| l.path.clone()))
            .chain(self.plan.folders.iter().cloned())
            .collect()
    }

    /// Marks the end, or takes everything back.
    fn finish(mut self, locked: &Locked, result: Result<()>) -> Result<String> {
        let result = result.and_then(|()| {
            self.journal.finished = true;
            self.journal.save(&self.dir)
        });
        let Err(reason) = result else {
            // The work is done. What is left over here is deleted next time.
            for name in ["new", "git", "load-index"] {
                let _ = remove_all(&self.dir.join(name));
            }
            let _ = locked.prune();
            return Ok(self.id);
        };
        self.journal.finished = false;
        let undone = if self.journal.steps.is_empty() {
            Ok(())
        } else {
            self.journal.undo(&self.dir)
        };
        match undone.and_then(|()| remove_all(&self.dir)) {
            Ok(()) => Err(reason),
            Err(source) => Err(Error::RollbackFailed {
                id: self.id,
                reason: Box::new(reason),
                source: Box::new(source),
            }),
        }
    }
}

fn find<'a>(
    adapters: &'a [Box<dyn AgentAdapter>],
    write: &PlannedWrite,
) -> Result<&'a dyn AgentAdapter> {
    let found = adapters
        .iter()
        .find(|a| write.base == Base::Agent(a.kind()));
    found.map(AsRef::as_ref).ok_or(Error::ChangedSincePlan)
}

fn is_attributes(place: &str) -> bool {
    place.rsplit('/').next() == Some(".gitattributes")
}

fn write_file(
    entry: &Entry,
    staged: &Staged,
    base: &Path,
    place: &str,
    before: Option<Backup>,
) -> WriteFile {
    WriteFile {
        base: base.to_path_buf(),
        place: place.to_owned(),
        source: staged.source.clone(),
        before,
        after: staged.sha256.clone(),
        // Everything except normal source files can hold secrets.
        private: entry.kind != EntryKind::Untracked,
        executable: entry.executable,
        modified: entry.modified,
    }
}

fn create_dir(path: &Path, private: bool) -> Step {
    Step::CreateDir {
        path: path.to_path_buf(),
        private,
    }
}

/// Steps that create `path` and its missing parents.
fn missing_dirs(path: &Path, private: bool) -> Vec<Step> {
    let mut out: Vec<Step> = path
        .ancestors()
        .take_while(|p| p.symlink_metadata().is_err())
        .map(|p| create_dir(p, private))
        .collect();
    out.reverse();
    out
}

/// Something is at the place of a new file. It is only a problem when it is not
/// a tracked file or folder that Git will remove itself.
fn is_untracked(git: &Git, path: &str) -> Result<bool> {
    let mut place = path;
    loop {
        if git.root().join(place).symlink_metadata().is_ok() {
            let place = format!(":(literal){place}");
            let args = ["ls-files", "--error-unmatch", "--", &place];
            return Ok(!git.run(&args)?.status.success());
        }
        match place.rsplit_once('/') {
            Some((folder, _)) => place = folder,
            None => return Ok(false),
        }
    }
}
