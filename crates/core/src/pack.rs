//! Writes a project into one encrypted file: tar, then zstd, then age.

use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Seek, Write};
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::Serialize;

use crate::agent::AgentFile;
use crate::envfiles::ProjectFile;
use crate::git::{Git, GitState};
use crate::hash::Hashed;
use crate::manifest::{
    AgentInfo, Commits, Entry, EntryKind, FORMAT_VERSION, GitInfo, Library, MANIFEST_NAME,
    Manifest, SessionInfo, Source,
};
use crate::passphrase::Passphrase;
use crate::paths::PathStyle;
use crate::project::{Project, canonical};
use crate::scan::{ScanOptions, ScanReport, scan_project};
use crate::state::StateDir;
use crate::warning::{Warning, WarningCode, list};
use crate::{BUNDLE_EXTENSION, Error, Result, VERSION, entry_path};

/// The usual strength for age files, about a second of work. Fixed, so that a
/// fast computer cannot make a file that is too slow to open on another one.
const SCRYPT_LOG_N: u8 = 18;

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub entries: usize,
    /// Total bytes before compression.
    pub size: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            entries: 200_000,
            size: 10 << 30,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PackOptions {
    pub scan: ScanOptions,
    pub limits: Limits,
}

/// What will be packed. Nothing has been written yet.
#[derive(Debug)]
pub struct PackPlan {
    pub report: ScanReport,
    git: Git,
    state: GitState,
    limits: Limits,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PackReport {
    pub path: PathBuf,
    /// Size of the encrypted file.
    pub size: u64,
    pub entries: usize,
    /// The file is in the repository, where it could be committed by mistake.
    pub inside_project: bool,
}

/// Checks that the project can be packed and lists what would be included.
pub fn plan(options: &PackOptions) -> Result<PackPlan> {
    let (project, git) = Project::open(&options.scan.path)?;
    let git = git?;
    let mut report = scan_project(project, Some(&git), &options.scan)?;
    let state = report
        .git
        .clone()
        .ok_or(Error::GitOutput("read the status"))?;
    if let Some(operation) = state.operation {
        return Err(Error::OperationInProgress(operation));
    }
    if !state.unmerged.is_empty() {
        return Err(Error::UnmergedFiles(list(&state.unmerged)));
    }
    if report.agents.iter().any(|a| !a.sessions.is_empty()) {
        report.warnings.push(Warning::new(
            WarningCode::ChatsMayHoldSecrets,
            "Chats can contain passwords and keys that were pasted or printed in them. They are \
             packed as they are.",
        ));
    }
    Ok(PackPlan {
        report,
        git,
        state,
        limits: options.limits,
    })
}

impl PackPlan {
    /// Where the bundle goes when `output` is not given or is a folder. Fails
    /// early if a file is already there.
    pub fn output_path(&self, output: Option<&Path>, overwrite: bool) -> Result<PathBuf> {
        let name = format!("{}.{BUNDLE_EXTENSION}", self.report.project.name);
        let path = match output {
            None => PathBuf::from(name),
            Some(folder) if folder.is_dir() => folder.join(name),
            Some(file) => file.to_path_buf(),
        };
        if !overwrite && path.symlink_metadata().is_ok() {
            return Err(Error::OutputExists(path));
        }
        Ok(path)
    }

    /// Creates the encrypted file. It only appears under its final name when
    /// it is complete.
    pub fn write(
        &self,
        output: &Path,
        passphrase: &Passphrase,
        overwrite: bool,
    ) -> Result<PackReport> {
        self.check_unchanged(None)?;
        let (manifest, items) = self.collect()?;

        let folder = match output.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        // Only the current user can read this file.
        let mut file = tempfile::Builder::new()
            .prefix(&format!(".{BUNDLE_EXTENSION}-"))
            .tempfile_in(folder)
            .map_err(Error::io("create a file in", folder))?;
        write_bundle(
            file.as_file_mut(),
            passphrase,
            &to_json(&manifest)?,
            &manifest,
            items,
        )?;
        // The patches and the copied files must describe the same moment.
        self.check_unchanged(Some(file.path()))?;
        let written = file.as_file().sync_all();
        written.map_err(Error::WriteBundle)?;
        let size = file.as_file().metadata().map_err(Error::WriteBundle)?.len();
        let moved = if overwrite {
            file.persist(output)
        } else {
            file.persist_noclobber(output)
        };
        moved.map_err(|e| match e.error.kind() {
            io::ErrorKind::AlreadyExists => Error::OutputExists(output.to_path_buf()),
            _ => Error::WriteBundle(e.error),
        })?;
        Ok(PackReport {
            path: output.to_path_buf(),
            size,
            entries: manifest.entries.len(),
            inside_project: canonical(output)?.starts_with(self.git.root()),
        })
    }

    /// Creates the encrypted file without a name, so that it is gone when it is
    /// closed. Also returns the list of contents.
    pub(crate) fn write_unnamed(
        &self,
        state: &StateDir,
        passphrase: &Passphrase,
    ) -> Result<(File, Vec<u8>)> {
        self.check_unchanged(None)?;
        let (manifest, items) = self.collect()?;
        let json = to_json(&manifest)?;
        let mut file = state.unnamed_file()?;
        write_bundle(&mut file, passphrase, &json, &manifest, items)?;
        self.check_unchanged(None)?;
        Ok((file, json))
    }

    /// Compares Git's view of the project with the plan. `own` is the unfinished
    /// bundle, which can be inside the project.
    fn check_unchanged(&self, own: Option<&Path>) -> Result<()> {
        let mut now = self.git.state()?;
        if let Some(own) = own {
            let own = canonical(own)?;
            now.untracked.retain(|p| self.git.root().join(p) != own);
        }
        if now == self.state {
            Ok(())
        } else {
            Err(Error::ChangedSincePlan)
        }
    }

    /// Opens everything, and hashes it for the manifest.
    fn collect(&self) -> Result<(Manifest, Vec<Item>)> {
        let mut items = Vec::new();
        let full = self.report.full_history;
        let bundle = self.git.bundle(&self.state, full)?;
        let mut commits = Commits::None;
        let mut requires = Vec::new();
        let mut newest = Vec::new();
        let mut refs = Vec::new();
        if let Some(bundle) = bundle {
            commits = if full {
                Commits::Full
            } else {
                Commits::Unpushed
            };
            requires = bundle.requires;
            newest = bundle.newest;
            refs = bundle.refs;
            items.push(Item::git(
                "git/commits.bundle",
                EntryKind::GitBundle,
                bundle.file,
            ));
        }
        for (staged, path, kind) in [
            (true, "git/staged.patch", EntryKind::StagedPatch),
            (false, "git/unstaged.patch", EntryKind::UnstagedPatch),
        ] {
            let patch = self.git.patch(staged)?;
            if patch.metadata().map_err(Error::WriteBundle)?.len() > 0 {
                items.push(Item::git(path, kind, patch));
            }
        }
        for (folder, kind, files) in [
            ("files", EntryKind::Untracked, &self.report.untracked_files),
            ("env", EntryKind::Env, &self.report.env_files),
            ("include", EntryKind::Included, &self.report.included_files),
        ] {
            items.extend(files.iter().map(|f| Item::project(folder, kind, f)));
        }
        for library in &self.report.libraries {
            let files = library.contents.iter();
            items.extend(files.map(|f| Item::project("libraries", EntryKind::Library, f)));
        }
        let mut agents = Vec::new();
        for found in &self.report.agents {
            for session in &found.sessions {
                let files = session.files.iter();
                items.extend(files.map(|f| Item::agent(EntryKind::Session, f)));
            }
            let memory = found.memory.iter();
            items.extend(memory.map(|f| Item::agent(EntryKind::Memory, f)));
            agents.push(AgentInfo {
                agent: found.agent,
                sessions: found
                    .sessions
                    .iter()
                    .map(|s| SessionInfo {
                        id: s.id.clone(),
                        folder: s.folder.clone(),
                        entries: s.files.iter().map(|f| f.path.clone()).collect(),
                    })
                    .collect(),
            });
        }

        let libraries: Vec<Library> = self
            .report
            .libraries
            .iter()
            .map(|l| Library {
                path: l.path.clone(),
                links: l.links.clone(),
            })
            .collect();
        let folders = self.report.empty_folders.clone();
        let links = libraries.iter().map(|l| l.links.len() + 1);
        let count = items.len() + folders.len() + links.sum::<usize>();
        if count > self.limits.entries {
            return Err(Error::TooManyEntries {
                found: count,
                limit: self.limits.entries,
            });
        }
        let mut names = std::collections::BTreeSet::new();
        let mut entries = Vec::with_capacity(items.len());
        let mut total = 0u64;
        for item in &mut items {
            // Everything was filtered before, except names of chat files.
            let name = &item.path;
            if entry_path::check(name).is_err() || !names.insert(entry_path::collision_key(name)) {
                return Err(Error::InvalidEntryName(name.clone()));
            }
            let entry = item.describe()?;
            total = total.saturating_add(entry.size);
            if total > self.limits.size {
                return Err(Error::TooLarge {
                    found: total,
                    limit: self.limits.size,
                });
            }
            entries.push(entry);
        }
        let project = &self.report.project;
        let manifest = Manifest {
            format_version: FORMAT_VERSION,
            tool_version: VERSION.to_owned(),
            created_at: Timestamp::now(),
            source: Source {
                os: std::env::consts::OS.to_owned(),
                arch: std::env::consts::ARCH.to_owned(),
                path_style: PathStyle::host(),
                project_name: project.name.clone(),
                project_path: project.root_text().to_owned(),
            },
            git: GitInfo {
                head: self.state.head.clone(),
                branch: self.state.branch.clone(),
                remote: self.state.remote.clone(),
                commits,
                requires,
                roots: self.git.roots()?,
                newest,
                refs,
            },
            agents,
            runtimes: self.report.runtimes.clone(),
            environments: self.report.environments.clone(),
            libraries,
            folders,
            entries,
        };
        // The same check as when opening, so a bundle that cannot be opened is
        // never made.
        manifest.validate().map_err(Error::UnsafeBundle)?;
        Ok((manifest, items))
    }
}

/// One file on its way into the bundle.
struct Item {
    path: String,
    kind: EntryKind,
    from: From,
}

enum From {
    Disk { path: PathBuf, compressed: bool },
    Temporary(File),
}

impl Item {
    fn git(path: &str, kind: EntryKind, file: File) -> Self {
        Self {
            path: path.to_owned(),
            kind,
            from: From::Temporary(file),
        }
    }

    fn project(folder: &str, kind: EntryKind, file: &ProjectFile) -> Self {
        Self {
            path: format!("{folder}/{}", file.path),
            kind,
            from: From::Disk {
                path: file.source.clone(),
                compressed: false,
            },
        }
    }

    fn agent(kind: EntryKind, file: &AgentFile) -> Self {
        Self {
            path: file.path.clone(),
            kind,
            from: From::Disk {
                path: file.source.clone(),
                compressed: file.compressed,
            },
        }
    }

    fn name(&self) -> PathBuf {
        match &self.from {
            From::Disk { path, .. } => path.clone(),
            From::Temporary(_) => PathBuf::from(&self.path),
        }
    }

    /// Opens the file from its start, and says whether it can be executed.
    fn open(&mut self) -> Result<(Box<dyn Read + '_>, bool)> {
        let name = self.name();
        let failed = || Error::io("read", &name);
        match &mut self.from {
            From::Temporary(file) => {
                file.rewind().map_err(failed())?;
                Ok((Box::new(file), false))
            }
            From::Disk { path, compressed } => {
                let file = File::open(path).map_err(failed())?;
                let metadata = file.metadata().map_err(failed())?;
                if !metadata.is_file() {
                    return Err(Error::ChangedWhilePacking(name));
                }
                let executable = is_executable(&metadata);
                Ok(if *compressed {
                    let decoder = zstd::Decoder::new(file).map_err(failed())?;
                    (Box::new(decoder), executable)
                } else {
                    // A chat that is still running can grow. Take what is
                    // there now.
                    (Box::new(file.take(metadata.len())), executable)
                })
            }
        }
    }

    fn describe(&mut self) -> Result<Entry> {
        let name = self.name();
        // Chat tools sort by this. For other files it would only be a detail
        // about you that nobody needs.
        let modified = match &self.from {
            From::Disk { path, .. } if self.kind == EntryKind::Session => path
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| Timestamp::try_from(t).ok()),
            _ => None,
        };
        let (reader, executable) = self.open()?;
        let mut input = Hashed::new(BufReader::with_capacity(1 << 16, reader));
        io::copy(&mut input, &mut io::sink()).map_err(Error::io("read", name))?;
        let (size, sha256) = input.finish();
        Ok(Entry {
            path: self.path.clone(),
            kind: self.kind,
            size,
            sha256,
            executable: executable
                && matches!(
                    self.kind,
                    EntryKind::Untracked | EntryKind::Included | EntryKind::Library
                ),
            modified,
        })
    }
}

#[cfg(unix)]
fn is_executable(metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o100 != 0
}

#[cfg(not(unix))]
fn is_executable(_: &std::fs::Metadata) -> bool {
    false
}

fn to_json(manifest: &Manifest) -> Result<Vec<u8>> {
    serde_json::to_vec(manifest).map_err(|e| Error::WriteBundle(io::Error::other(e)))
}

fn write_bundle(
    file: &mut File,
    passphrase: &Passphrase,
    json: &[u8],
    manifest: &Manifest,
    items: Vec<Item>,
) -> Result<()> {
    let mut recipient = age::scrypt::Recipient::new(passphrase.secret());
    recipient.set_work_factor(SCRYPT_LOG_N);
    let encryptor = age::Encryptor::with_recipients(std::iter::once(&recipient as _))
        .map_err(|e| Error::WriteBundle(io::Error::other(e)))?;
    let encrypted = encryptor
        .wrap_output(BufWriter::new(file))
        .map_err(Error::WriteBundle)?;
    let compressed = zstd::Encoder::new(encrypted, 0).map_err(Error::WriteBundle)?;
    let mut tar = tar::Builder::new(compressed);

    append(&mut tar, MANIFEST_NAME, json.len() as u64, false, json).map_err(Error::WriteBundle)?;
    for (mut item, entry) in items.into_iter().zip(&manifest.entries) {
        let name = item.name();
        let (reader, _) = item.open()?;
        let mut input = Hashed::new(BufReader::with_capacity(1 << 16, reader.take(entry.size)));
        append(
            &mut tar,
            &entry.path,
            entry.size,
            entry.executable,
            &mut input,
        )
        .map_err(Error::WriteBundle)?;
        if input.finish() != (entry.size, entry.sha256.clone()) {
            return Err(Error::ChangedWhilePacking(name));
        }
    }

    let compressed = tar.into_inner().map_err(Error::WriteBundle)?;
    let encrypted = compressed.finish().map_err(Error::WriteBundle)?;
    let mut file = encrypted.finish().map_err(Error::WriteBundle)?;
    file.flush().map_err(Error::WriteBundle)
}

fn append(
    tar: &mut tar::Builder<impl Write>,
    path: &str,
    size: u64,
    executable: bool,
    data: impl Read,
) -> io::Result<()> {
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Regular);
    header.set_size(size);
    header.set_mode(if executable { 0o700 } else { 0o600 });
    header.set_mtime(0);
    tar.append_data(&mut header, path, data)
}

/// A bundle without files, for tests.
#[cfg(test)]
pub(crate) fn write_empty(file: &mut File, passphrase: &Passphrase, json: &[u8]) -> Result<()> {
    let manifest = serde_json::from_slice(json).unwrap();
    write_bundle(file, passphrase, json, &manifest, Vec::new())
}
