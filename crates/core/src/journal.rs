//! A record of every change, written before the change is made. Each step can
//! be taken back, no matter whether it happened, or only partly.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::fsutil::{create_private_dir, create_private_file, look, remove_all, walk};
use crate::git::Git;
use crate::hash::hash_file;
use crate::manifest::GitRef;
use crate::restore::{RepoChange, Trees};
use crate::{Error, Result};

pub(crate) const JOURNAL: &str = "journal.json";
const VERSION: u32 = 1;

/// Folders that tools fill by themselves. They can be deleted with a project.
const GENERATED: &[&str] = &[
    "node_modules",
    ".venv",
    "venv",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".next",
    ".nuxt",
    ".gradle",
    "target",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Journal {
    version: u32,
    pub id: String,
    pub created_at: Timestamp,
    /// The project folder.
    pub target: PathBuf,
    /// Everything was done. If not, it was interrupted.
    pub finished: bool,
    pub steps: Vec<Step>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "kebab-case")]
pub(crate) enum Step {
    CreateDir {
        path: PathBuf,
        private: bool,
    },
    WriteFile(WriteFile),
    SwapLibrary(SwapLibrary),
    InstallFolder(InstallFolder),
    /// Used for a compressed chat that is replaced by a plain one.
    RemoveFile {
        base: PathBuf,
        place: String,
        backup: Backup,
    },
    CreateProject {
        path: PathBuf,
        /// A new folder next to it, in which the project is prepared.
        staging: PathBuf,
        /// An empty folder was there.
        existed: bool,
        /// Known when the project is complete.
        contents: Option<Contents>,
    },
    UpdateRepo {
        root: PathBuf,
        change: RepoChange,
        trees: Trees,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct WriteFile {
    /// Links are followed up to here, and never below it.
    pub base: PathBuf,
    pub place: String,
    /// Name in the folder of the unpack.
    pub source: PathBuf,
    pub before: Option<Backup>,
    /// The hash of the new contents.
    pub after: String,
    pub private: bool,
    pub executable: bool,
    pub modified: Option<Timestamp>,
}

/// Puts a folder with installed packages in place. The old one is kept in the
/// Git folder, because only a move on the same disk is quick and safe.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct SwapLibrary {
    pub path: PathBuf,
    /// A folder for this unpack in the Git folder.
    pub work: PathBuf,
    pub number: usize,
    /// There was one before.
    pub replaces: bool,
}

/// A folder that a package manager fills. What was there before is moved away
/// first, because the package manager would delete it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct InstallFolder {
    pub path: PathBuf,
    /// Where the old one is kept, in a folder for this unpack in the Git
    /// folder. `None` when there was nothing.
    pub old: Option<PathBuf>,
}

/// A copy of a file, in the folder of the unpack.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Backup {
    pub file: PathBuf,
    pub sha256: String,
    pub mode: Option<u32>,
    pub modified: Option<Timestamp>,
}

/// What a new project looked like when it was complete.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Contents {
    pub branch: Option<String>,
    pub commit: Option<String>,
    pub refs: Vec<GitRef>,
    pub trees: Trees,
    /// Files that Git does not track, and its settings, with their hashes.
    pub files: Vec<(String, String)>,
    /// Folders with installed packages.
    #[serde(default)]
    pub libraries: Vec<String>,
}

impl Journal {
    pub fn new(id: &str, target: &Path) -> Self {
        Self {
            version: VERSION,
            id: id.to_owned(),
            created_at: Timestamp::now(),
            target: target.to_path_buf(),
            finished: false,
            steps: Vec::new(),
        }
    }

    pub fn load(dir: &Path) -> Result<Self> {
        let path = dir.join(JOURNAL);
        let json = fs::read(&path).map_err(Error::io("read", &path))?;
        let journal: Self =
            serde_json::from_slice(&json).map_err(|_| Error::JournalUnreadable(path.clone()))?;
        if journal.version != VERSION {
            return Err(Error::JournalUnreadable(path));
        }
        Ok(journal)
    }

    /// Replaces the journal on disk in one step.
    pub fn save(&self, dir: &Path) -> Result<()> {
        let path = dir.join(JOURNAL);
        let save = || -> io::Result<()> {
            let mut file = NamedTempFile::new_in(dir)?;
            serde_json::to_writer(&mut file, self)?;
            file.as_file().sync_all()?;
            file.persist(&path)?;
            sync_dir(dir)
        };
        save().map_err(Error::io("write", &path))
    }

    /// Takes back every step, last one first. Checks before it starts that
    /// this does not lose anything that was changed since.
    pub fn undo(&mut self, dir: &Path) -> Result<()> {
        let edited = self.edited(dir)?;
        if !edited.is_empty() {
            return Err(Error::EditedSince(crate::warning::list(&edited)));
        }
        // If this is interrupted, it has to be possible to run it again. After
        // a failure that is known already, and the disk may be full.
        if self.finished {
            self.finished = false;
            self.save(dir)?;
        }
        for step in self.steps.iter().rev() {
            step.revert(dir, &self.id)?;
        }
        Ok(())
    }

    /// Everything that differs from what the unpack made and from what was
    /// there before it.
    fn edited(&self, dir: &Path) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for step in &self.steps {
            match step {
                // Like all installed packages, libraries do not count.
                Step::CreateDir { .. } | Step::SwapLibrary(_) | Step::InstallFolder(_) => {}
                Step::WriteFile(write) => {
                    let known = [Some(&write.after), write.before.as_ref().map(|b| &b.sha256)];
                    let now = hash_at(&write.base, &write.place)?;
                    if now.is_some() && !known.contains(&now.as_ref()) {
                        out.push(write.base.join(&write.place).display().to_string());
                    }
                }
                Step::RemoveFile {
                    base,
                    place,
                    backup,
                } => {
                    if hash_at(base, place)?.is_some_and(|h| h != backup.sha256) {
                        out.push(base.join(place).display().to_string());
                    }
                }
                Step::CreateProject {
                    path,
                    staging,
                    contents,
                    ..
                } => {
                    let Some(contents) = contents.as_ref().filter(|_| is_moved(staging, path))
                    else {
                        continue;
                    };
                    if path.join(".git").is_dir() {
                        out.extend(contents.edited(path, &self.installed(path), dir)?);
                    } else {
                        out.push(path.display().to_string());
                    }
                }
                Step::UpdateRepo {
                    root,
                    change,
                    trees,
                } => {
                    let own = self.steps.iter().filter_map(|s| match s {
                        Step::WriteFile(w) if w.base == *root => Some(w.place.as_str()),
                        _ => None,
                    });
                    let own = own.collect();
                    let git = Git::at(root);
                    out.extend(git.edited(change, trees, &own, self.finished, dir)?);
                }
            }
        }
        Ok(out)
    }
}

/// The project inside of its staging folder.
pub(crate) const PROJECT: &str = "project";

impl Journal {
    /// Deletes backups that are not in the folder of the unpack.
    pub fn forget(&self) {
        for step in &self.steps {
            match step {
                Step::SwapLibrary(swap) => {
                    let _ = remove_all(&swap.work);
                    swap.clean();
                }
                Step::InstallFolder(InstallFolder { old: Some(old), .. }) => {
                    let _ = remove_all(old);
                    clean_parents(old);
                }
                _ => {}
            }
        }
    }

    /// The folders in a project that package managers filled.
    fn installed(&self, root: &Path) -> Vec<String> {
        let paths = self.steps.iter().filter_map(|s| match s {
            Step::InstallFolder(install) => install.path.strip_prefix(root).ok(),
            _ => None,
        });
        paths
            .filter_map(|p| Some(p.to_str()?.replace('\\', "/")))
            .collect()
    }

    /// What an installation changed next to its folders, such as Git settings
    /// or generated files, is not work of the user. `before` lists what was
    /// different already.
    pub fn accept(&mut self, before: &[String], dir: &Path) -> Result<()> {
        let mut accepted = Vec::new();
        for step in &self.steps {
            if let Step::CreateProject {
                path,
                contents: Some(contents),
                ..
            } = step
            {
                let git = Git::at(path);
                for name in contents.edited(path, &self.installed(path), dir)? {
                    let is_ignored = || -> Result<bool> {
                        let args = ["check-ignore", "-q", "--", &name];
                        Ok(name.starts_with(".git/") || git.run(&args)?.status.success())
                    };
                    if !before.contains(&name)
                        && let Ok(Some(hash)) = hash_at(path, &name)
                        && is_ignored()?
                    {
                        accepted.push((name, hash));
                    }
                }
            }
        }
        for step in &mut self.steps {
            if let Step::CreateProject {
                contents: Some(contents),
                ..
            } = step
            {
                let is_new = |name: &String| accepted.iter().any(|(n, _)| n == name);
                contents.files.retain(|(name, _)| !is_new(name));
                contents.files.append(&mut accepted);
            }
        }
        Ok(())
    }

    /// Everything that is different from what the unpack made.
    pub fn differences(&self, dir: &Path) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for step in &self.steps {
            if let Step::CreateProject {
                path,
                contents: Some(contents),
                ..
            } = step
            {
                out.extend(contents.edited(path, &self.installed(path), dir)?);
            }
        }
        Ok(out)
    }
}

impl Step {
    /// Makes the change. A new project must be ready in its staging folder.
    pub fn run(&self, dir: &Path, id: &str) -> Result<()> {
        match self {
            Self::CreateDir { path, private } => create_dir(path, *private),
            Self::WriteFile(write) => write.run(dir, id, true),
            Self::SwapLibrary(swap) => swap.run(),
            Self::InstallFolder(install) => install.run(),
            Self::RemoveFile {
                base,
                place,
                backup,
            } => {
                if hash_at(base, place)?.as_ref() != Some(&backup.sha256) {
                    return Err(Error::ChangedSincePlan);
                }
                remove_all(&base.join(place))
            }
            Self::CreateProject {
                path,
                staging,
                existed,
                ..
            } => {
                if *existed {
                    // Fails when something was added in the meantime.
                    fs::remove_dir(path).map_err(Error::io("replace the folder", path))?;
                } else if path.symlink_metadata().is_ok() {
                    return Err(Error::ChangedSincePlan);
                }
                let project = staging.join(PROJECT);
                fs::rename(&project, path).map_err(Error::io("create", path))?;
                remove_all(staging)
            }
            Self::UpdateRepo {
                root,
                change,
                trees,
            } => Git::at(root).update(change, trees),
        }
    }

    fn revert(&self, dir: &Path, id: &str) -> Result<()> {
        match self {
            Self::CreateDir { path, .. } => match fs::remove_dir(path) {
                Err(e)
                    if !matches!(
                        e.kind(),
                        // Something else is in it now, or it was never made.
                        io::ErrorKind::DirectoryNotEmpty | io::ErrorKind::NotFound
                    ) =>
                {
                    Err(Error::io("delete", path)(e))
                }
                _ => Ok(()),
            },
            Self::SwapLibrary(swap) => swap.revert(),
            Self::InstallFolder(install) => install.revert(),
            Self::WriteFile(write) => {
                let path = write.base.join(&write.place);
                remove_all(&temporary(&path, id))?;
                let now = hash_at(&write.base, &write.place)?;
                match &write.before {
                    Some(backup) if now.as_ref() != Some(&backup.sha256) => {
                        backup.restore(dir, &path, id)
                    }
                    None if now.as_ref() == Some(&write.after) => remove_all(&path),
                    _ => Ok(()),
                }
            }
            Self::RemoveFile {
                base,
                place,
                backup,
            } => {
                let path = base.join(place);
                remove_all(&temporary(&path, id))?;
                match hash_at(base, place)? {
                    None => backup.restore(dir, &path, id),
                    Some(_) => Ok(()),
                }
            }
            Self::CreateProject {
                path,
                staging,
                existed,
                contents,
            } => {
                if contents.is_some() && is_moved(staging, path) {
                    // One step, so that no half of a project can be left.
                    create_private_dir(staging)?;
                    let project = staging.join(PROJECT);
                    fs::rename(path, &project).map_err(Error::io("delete", path))?;
                }
                remove_all(staging)?;
                if *existed && !path.exists() {
                    fs::create_dir(path).map_err(Error::io("create the folder", path))?;
                }
                Ok(())
            }
            Self::UpdateRepo {
                root,
                change,
                trees,
            } => Git::at(root).revert(change, trees),
        }
    }
}

impl SwapLibrary {
    /// Where the new packages are prepared.
    pub fn new_folder(&self) -> PathBuf {
        self.work.join(format!("new-{}", self.number))
    }

    fn old_folder(&self) -> PathBuf {
        self.work.join(format!("old-{}", self.number))
    }

    /// Exists while the new packages can be at their place. Without it, a crash
    /// could make them look like the old ones.
    fn marker(&self) -> PathBuf {
        self.work.join(format!("swap-{}", self.number))
    }

    fn run(&self) -> Result<()> {
        let marker = self.marker();
        fs::create_dir(&marker).map_err(Error::io("create the folder", &marker))?;
        if self.path.symlink_metadata().is_ok() {
            move_folder(&self.path, &self.old_folder())?;
        }
        move_folder(&self.new_folder(), &self.path)
    }

    /// Works from what is there, so it can be run again after a crash.
    fn revert(&self) -> Result<()> {
        let (new, old, marker) = (self.new_folder(), self.old_folder(), self.marker());
        if marker.exists() {
            if !new.exists() && self.path.symlink_metadata().is_ok() {
                move_folder(&self.path, &new)?;
            }
            // From here on, what is at the place is the old one.
            fs::remove_dir(&marker).map_err(Error::io("delete", &marker))?;
        }
        if old.exists() {
            move_folder(&old, &self.path)?;
        }
        remove_all(&new)?;
        self.clean();
        Ok(())
    }

    /// Deletes the folders in the Git folder when they are empty.
    fn clean(&self) {
        let _ = fs::remove_dir(&self.work);
        let _ = self.work.parent().map(fs::remove_dir);
    }
}

impl InstallFolder {
    /// Makes room. The old folder can be gone already, after a try that failed.
    fn run(&self) -> Result<()> {
        match &self.old {
            Some(old) if old.symlink_metadata().is_err() => {
                if let Some(work) = old.parent() {
                    create_private_dir(work)?;
                }
                move_folder(&self.path, old)
            }
            _ => remove_all(&self.path),
        }
    }

    fn revert(&self) -> Result<()> {
        match &self.old {
            // Nothing happened yet.
            Some(old) if old.symlink_metadata().is_err() => {}
            Some(old) => {
                remove_all(&self.path)?;
                move_folder(old, &self.path)?;
            }
            None => remove_all(&self.path)?,
        }
        if let Some(old) = &self.old {
            clean_parents(old);
        }
        Ok(())
    }
}

/// Deletes the folders in the Git folder when they are empty.
fn clean_parents(old: &Path) {
    let work = old.parent();
    let _ = work.map(fs::remove_dir);
    let _ = work.and_then(Path::parent).map(fs::remove_dir);
}

fn move_folder(from: &Path, to: &Path) -> Result<()> {
    if to.symlink_metadata().is_ok() {
        return Err(Error::InTheWay(to.to_path_buf()));
    }
    fs::rename(from, to).map_err(Error::io("move", from))
}

/// Whether a finished project is at its place. Until then, nobody else knows
/// about it.
fn is_moved(staging: &Path, path: &Path) -> bool {
    let is_empty = || fs::read_dir(path).is_ok_and(|mut d| d.next().is_none());
    !staging.join(PROJECT).exists() && path.exists() && !is_empty()
}

/// The hash of the file, if there is one. Fails when there is a link.
fn hash_at(base: &Path, place: &str) -> Result<Option<String>> {
    let path = base.join(place);
    match look(base, place)? {
        Some(_) => hash_file(&path).map(Some).map_err(Error::io("read", &path)),
        None => Ok(None),
    }
}

fn create_dir(path: &Path, private: bool) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    if private {
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    }
    #[cfg(not(unix))]
    let _ = private;
    match builder.recursive(false).create(path) {
        // Git can have made it already.
        Err(_) if path.symlink_metadata().is_ok_and(|m| m.is_dir()) => Ok(()),
        result => result.map_err(Error::io("create the folder", path)),
    }
}

/// A file next to `path`, that can be found again after a crash.
fn temporary(path: &Path, id: &str) -> PathBuf {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    // Shortened, because names have a limited length.
    let hash = crate::hash::hash_text(&name);
    path.with_file_name(format!(".carryon-{id}-{}.tmp", &hash[..16]))
}

/// Copies a file to a temporary one next to `path`, and then moves it there.
fn place(
    source: &Path,
    path: &Path,
    id: &str,
    replace: bool,
    sync: bool,
    finish: impl FnOnce(&File) -> io::Result<()>,
) -> Result<()> {
    let temp = temporary(path, id);
    let mut output = create_private_file(&temp)?;
    // Deletes the file again when something fails.
    let temp = tempfile::TempPath::try_from_path(temp).map_err(Error::io("write", path))?;
    let mut input = File::open(source).map_err(Error::io("open", source))?;
    let write = |output: &mut File| {
        io::copy(&mut input, output)?;
        output.flush()?;
        finish(output)?;
        if sync { output.sync_all() } else { Ok(()) }
    };
    write(&mut output).map_err(Error::io("write", path))?;
    drop(output);
    let moved = if replace {
        temp.persist(path)
    } else {
        temp.persist_noclobber(path)
    };
    moved.map_err(|e| Error::io("write", path)(e.error))?;
    if sync && let Some(parent) = path.parent() {
        sync_dir(parent).map_err(Error::io("write", parent))?;
    }
    Ok(())
}

/// Makes sure that a renamed file is still there after a power cut.
#[cfg(unix)]
fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

#[cfg(not(unix))]
#[expect(clippy::unnecessary_wraps, reason = "the same as on Unix")]
fn sync_dir(_: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn set_mode(file: &File, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
#[expect(clippy::unnecessary_wraps, reason = "the same as on Unix")]
fn set_mode(_: &File, _: u32) -> io::Result<()> {
    Ok(())
}

/// A time that does not fit is only a detail, and is left out.
fn set_time(file: &File, time: Timestamp) -> io::Result<()> {
    match time.try_into() {
        Ok(time) => file.set_modified(time),
        Err(_) => Ok(()),
    }
}

/// The permissions that new files normally get.
#[cfg(unix)]
fn usual_mode(dir: &Path) -> io::Result<u32> {
    use std::os::unix::fs::PermissionsExt;
    // The only safe way to learn the umask is to make something.
    let probe = dir.join("mode");
    let mode = File::create(&probe)?.metadata()?.permissions().mode();
    fs::remove_file(probe)?;
    Ok(mode & 0o666)
}

#[cfg(not(unix))]
#[expect(clippy::unnecessary_wraps, reason = "the same as on Unix")]
fn usual_mode(_: &Path) -> io::Result<u32> {
    Ok(0)
}

impl WriteFile {
    /// `sync` waits until the file is safe on the disk. This is slow, and only
    /// needed where a power cut could harm what was there before.
    pub fn run(&self, dir: &Path, id: &str, sync: bool) -> Result<()> {
        let now = hash_at(&self.base, &self.place)?;
        if now.as_ref() != self.before.as_ref().map(|b| &b.sha256) {
            return Err(Error::ChangedSincePlan);
        }
        let mode = if self.private {
            if self.executable { 0o700 } else { 0o600 }
        } else {
            let usual = usual_mode(dir).map_err(Error::io("write in", dir))?;
            // Whoever can read a program may also run it.
            usual
                | if self.executable {
                    (usual & 0o444) >> 2
                } else {
                    0
                }
        };
        let path = self.base.join(&self.place);
        place(
            &dir.join(&self.source),
            &path,
            id,
            now.is_some(),
            sync,
            |file| {
                set_mode(file, mode)?;
                // Chat tools sort by this. It must not be in the future.
                match self.modified {
                    Some(time) => set_time(file, time.min(Timestamp::now())),
                    None => Ok(()),
                }
            },
        )
    }
}

impl Backup {
    /// Copies a file into the folder of the unpack. It must have the hash that
    /// it had when the plan was made.
    pub fn create(base: &Path, place: &str, sha256: &str, dir: &Path, n: usize) -> Result<Self> {
        let path = base.join(place);
        let metadata = look(base, place)?.ok_or(Error::ChangedSincePlan)?;
        let file = Path::new("backup").join(n.to_string());
        let copy = dir.join(&file);
        let mut output = create_private_file(&copy)?;
        let mut input = File::open(&path).map_err(Error::io("open", &path))?;
        io::copy(&mut input, &mut output)
            .and_then(|_| output.sync_all())
            .map_err(Error::io("back up", &path))?;
        if hash_file(&copy).map_err(Error::io("read", &copy))? != sha256 {
            return Err(Error::ChangedSincePlan);
        }
        #[cfg(unix)]
        let mode = Some(std::os::unix::fs::PermissionsExt::mode(
            &metadata.permissions(),
        ));
        #[cfg(not(unix))]
        let mode = None;
        let modified = metadata.modified().ok();
        Ok(Self {
            file,
            sha256: sha256.to_owned(),
            mode,
            modified: modified.and_then(|t| Timestamp::try_from(t).ok()),
        })
    }

    fn restore(&self, dir: &Path, path: &Path, id: &str) -> Result<()> {
        place(&dir.join(&self.file), path, id, true, true, |file| {
            if let Some(mode) = self.mode {
                set_mode(file, mode & 0o777)?;
            }
            match self.modified {
                Some(time) => set_time(file, time),
                None => Ok(()),
            }
        })
    }
}

impl Contents {
    /// Records a project that was just made. `own` are the files that Git does
    /// not track.
    pub fn record(
        git: &Git,
        trees: Trees,
        own: Vec<(String, String)>,
        libraries: Vec<String>,
    ) -> Result<Self> {
        let mut files = own;
        for name in git_settings(git.root())? {
            let path = git.root().join(&name);
            let hash = hash_file(&path).map_err(Error::io("read", path))?;
            files.push((name, hash));
        }
        Ok(Self {
            branch: git.current_branch()?,
            commit: git.optional(&["rev-parse", "--verify", "--quiet", "HEAD"])?,
            refs: git.refs()?,
            trees,
            files,
            libraries,
        })
    }

    /// Lists everything that would be lost if the project was deleted.
    fn edited(&self, root: &Path, installed: &[String], scratch: &Path) -> Result<Vec<String>> {
        let git = Git::at(root);
        let mut out = Vec::new();
        let commit = git.optional(&["rev-parse", "--verify", "--quiet", "HEAD"])?;
        let same = git.current_branch()? == self.branch && commit == self.commit;
        if !same || git.refs()? != self.refs {
            out.push("its branches or commits".to_owned());
        }
        let stash = git.optional(&["rev-parse", "--verify", "--quiet", "refs/stash"])?;
        if stash.is_some() {
            out.push("stashed changes".to_owned());
        }
        let worktrees = git.text("list worktrees", &["worktree", "list", "--porcelain"])?;
        let count = worktrees.lines().filter(|l| l.starts_with("worktree "));
        if count.count() > 1 {
            out.push("its other worktrees".to_owned());
        }
        if !git.is_staged(&self.trees.staged)? {
            out.push("staged changes".to_owned());
        }
        let missing = |path: &String| root.join(path).symlink_metadata().is_err();
        let changed = git.changed_from(&self.trees.files, scratch)?;
        out.extend(changed.into_iter().filter(|p| !missing(p)));

        let mut known: BTreeSet<String> = git.names(&self.trees.files)?.into_iter().collect();
        for (path, hash) in &self.files {
            if hash_at(root, path)?.is_some_and(|now| now != *hash) {
                out.push(path.clone());
            }
            known.insert(path.clone());
        }
        let found = walk(root, |_, name| {
            if self.libraries.iter().chain(installed).any(|l| l == name) {
                return false;
            }
            let name = name.rsplit('/').next().unwrap_or_default();
            name != ".git" && !GENERATED.contains(&name)
        })?;
        let found = found.files.into_iter().map(|f| f.relative);
        let settings = git_settings(root)?;
        let new = found.chain(settings).filter(|p| !known.contains(p));
        out.extend(new);
        Ok(out)
    }
}

/// Settings and scripts of a repository that a person can edit.
fn git_settings(root: &Path) -> Result<Vec<String>> {
    let mut out: Vec<String> = [".git/config", ".git/info/exclude", ".git/info/attributes"]
        .iter()
        .filter(|name| root.join(name).is_file())
        .map(|name| (*name).to_owned())
        .collect();
    let hooks = root.join(".git/hooks");
    if hooks.is_dir() {
        let found = walk(&hooks, |_, _| true)?.files;
        out.extend(
            found
                .into_iter()
                .map(|f| format!(".git/hooks/{}", f.relative)),
        );
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Stops a swap, and then taking it back, after every single change.
    #[test]
    fn old_libraries_survive_a_crash_at_any_moment() {
        for replaces in [true, false] {
            for done in 0..=3 {
                for undone in 0..=4 {
                    let dir = tempfile::tempdir().unwrap();
                    let swap = SwapLibrary {
                        path: dir.path().join("node_modules"),
                        work: dir.path().join("git/carryon/id"),
                        number: 0,
                        replaces,
                    };
                    let (new, old, marker) = (swap.new_folder(), swap.old_folder(), swap.marker());
                    if replaces {
                        fs::create_dir(&swap.path).unwrap();
                        fs::write(swap.path.join("old"), "old").unwrap();
                    }
                    // Without new packages, it stopped before they were ready.
                    if done > 0 {
                        fs::create_dir_all(&new).unwrap();
                        fs::write(new.join("new"), "new").unwrap();
                        fs::create_dir(&marker).unwrap();
                    }
                    if done > 1 && replaces {
                        fs::rename(&swap.path, &old).unwrap();
                    }
                    if done > 2 {
                        fs::rename(&new, &swap.path).unwrap();
                    }

                    // The same order as in `revert`.
                    if undone > 0 && marker.exists() && !new.exists() && swap.path.exists() {
                        fs::rename(&swap.path, &new).unwrap();
                    }
                    if undone > 1 && marker.exists() {
                        fs::remove_dir(&marker).unwrap();
                    }
                    if undone > 2 && old.exists() {
                        fs::rename(&old, &swap.path).unwrap();
                    }
                    if undone > 3 {
                        remove_all(&new).unwrap();
                    }
                    swap.revert().unwrap();
                    swap.revert().unwrap();
                    let state = format!("{replaces} {done} {undone}");
                    assert_eq!(swap.path.join("old").exists(), replaces, "{state}");
                    assert_eq!(swap.path.exists(), replaces, "{state}");
                    assert!(!dir.path().join("git/carryon").exists(), "{state}");
                }
            }
        }
    }
}
