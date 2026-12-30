//! Synthetic projects and chats in a temporary folder. Nothing here touches
//! the real home folder.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use carryon_core::agent::AgentRoots;
use carryon_core::bundle::Bundle as OpenBundle;
use carryon_core::pack::{self, Limits, PackOptions};
use carryon_core::passphrase::Passphrase;
use carryon_core::paths::encode_project_path;
use carryon_core::scan::{ScanOptions, ScanReport, scan};
use carryon_core::state::StateDir;
use carryon_core::unpack::{self, UnpackOptions, UnpackPlan};
use carryon_core::warning::{Warning, WarningCode};
use serde_json::{Value, json};
use tempfile::TempDir;

pub const CHAT_SECRET: &str = "FAKE-chat-secret-4f1d";
pub const PASSPHRASE: &str = "FAKE passphrase 7c2a";
pub const ENV_SECRET: &str = "FAKE-env-secret-9b7e";

pub struct Lab {
    pub dir: TempDir,
    pub base: PathBuf,
    pub project: PathBuf,
}

impl Lab {
    /// A temporary home with an empty project folder.
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(dir.path()).unwrap();
        // Windows adds a prefix that programs do not normally show.
        let base = PathBuf::from(base.to_str().unwrap().trim_start_matches(r"\\?\"));
        let project = base.join("My app é");
        fs::create_dir_all(&project).unwrap();
        Self { dir, base, project }
    }

    /// Also makes the project a repository with one commit.
    pub fn with_repo() -> Self {
        let lab = Self::new();
        lab.init(&lab.project);
        lab.write("README.md", "hello\n");
        lab.write(".gitignore", ".env\n.env.*\nnode_modules/\nignored/\n");
        lab.commit("first");
        lab
    }

    pub fn init(&self, dir: &Path) {
        fs::create_dir_all(dir).unwrap();
        self.git_in(dir, &["init", "-q", "-b", "main"]);
        self.git_in(dir, &["config", "core.autocrlf", "false"]);
    }

    pub fn path(&self, relative: &str) -> PathBuf {
        self.project.join(relative)
    }

    pub fn write(&self, relative: &str, contents: impl AsRef<[u8]>) {
        write(&self.path(relative), contents);
    }

    pub fn git(&self, args: &[&str]) -> String {
        self.git_in(&self.project, args)
    }

    pub fn git_in(&self, dir: &Path, args: &[&str]) -> String {
        let out = self.git_output(dir, args);
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    pub fn git_output(&self, dir: &Path, args: &[&str]) -> std::process::Output {
        Command::new("git")
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", self.base.join("no-git-config"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(["-c", "protocol.file.allow=always"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap()
    }

    pub fn commit(&self, message: &str) -> String {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", message]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// Installed packages like npm makes them, with links on Unix.
    pub fn libraries(&self, version: &str) {
        let index = format!("module.exports = {version}");
        self.write("node_modules/vite/bin/vite.js", "#!/usr/bin/env node\n");
        self.write("node_modules/vite/index.js", index);
        self.write("node_modules/vite/.env", "SAMPLE=1");
        self.write(&format!("node_modules/only-{version}/x.js"), version);
        self.write("web/node_modules/a/index.js", "a");
        self.write("packages/own/index.js", "own");
        #[cfg(unix)]
        for (target, path) in [
            ("../vite/bin/vite.js", "node_modules/.bin/vite"),
            ("../packages/own", "node_modules/own"),
        ] {
            use std::os::unix::fs::{PermissionsExt, symlink};
            fs::create_dir_all(self.path("node_modules/.bin")).unwrap();
            let _ = fs::remove_file(self.path(path));
            symlink(target, self.path(path)).unwrap();
            let mode = fs::Permissions::from_mode(0o755);
            fs::set_permissions(self.path("node_modules/vite/bin/vite.js"), mode).unwrap();
        }
    }

    /// Pretends that `origin` was cloned from GitHub and has the current HEAD.
    pub fn pushed_remote(&self) {
        self.git(&[
            "remote",
            "add",
            "origin",
            "https://me:FAKE-token@github.com/a/b.git",
        ]);
        self.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
        self.git(&["config", "branch.main.remote", "origin"]);
    }

    pub fn claude(&self) -> PathBuf {
        self.base.join("claude")
    }

    pub fn codex(&self) -> PathBuf {
        self.base.join("codex")
    }

    /// The folder Claude Code would use for chats started in `cwd`.
    pub fn claude_folder(&self, cwd: &Path) -> PathBuf {
        let name = encode_project_path(cwd.to_str().unwrap());
        self.claude().join("projects").join(name)
    }

    /// Stores a small Claude Code chat that is an hour old.
    pub fn claude_chat(&self, id: &str, cwd: &Path) -> PathBuf {
        let path = self.claude_folder(cwd).join(format!("{id}.jsonl"));
        write_lines(&path, &claude_lines(id, cwd));
        path
    }

    pub fn codex_chat(&self, id: &str, cwd: &Path) -> PathBuf {
        let path = self
            .codex()
            .join("sessions/2026/01/02")
            .join(format!("rollout-2026-01-02T03-04-05-{id}.jsonl"));
        write_lines(&path, &codex_lines(id, cwd));
        path
    }

    pub fn roots(&self) -> AgentRoots {
        AgentRoots {
            claude: self.claude(),
            codex: self.codex(),
        }
    }

    pub fn scan(&self) -> ScanReport {
        self.scan_at(&self.project)
    }

    pub fn scan_at(&self, path: &Path) -> ScanReport {
        scan(&ScanOptions::light(path, self.roots())).unwrap()
    }

    /// Clones the project of another computer at the commit it has pushed.
    pub fn clone_of(&self, other: &Self) -> PathBuf {
        let target = self.base.join("renamed project");
        let source = other.project.to_str().unwrap();
        let options = ["clone", "-q", "--no-local", "-c", "core.autocrlf=false"];
        let places = [source, target.to_str().unwrap()];
        self.git_in(&self.base, &[&options[..], &places].concat());
        target
    }

    /// Everything on this computer, except what carryon and Git keep to
    /// themselves. Includes the state of each repository in `repos`.
    pub fn view(&self, repos: &[&Path]) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        let mut pending = vec![self.base.clone()];
        while let Some(dir) = pending.pop() {
            for entry in fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path == self.bundle() {
                    continue;
                }
                let name = path.strip_prefix(&self.base).unwrap();
                let metadata = path.symlink_metadata().unwrap();
                let mode = mode(&metadata);
                let text = if metadata.is_dir() {
                    if path.ends_with(".git") || path == self.state() {
                        continue;
                    }
                    pending.push(path.clone());
                    "folder".to_owned()
                } else if metadata.is_file() {
                    sha2_hex(&fs::read(&path).unwrap())
                } else {
                    format!("{:?}", fs::read_link(&path).unwrap())
                };
                let name = name.to_str().unwrap().replace('\\', "/");
                out.insert(name, format!("{mode:o} {text}"));
            }
        }
        for repo in repos {
            for args in [
                &[
                    "status",
                    "--porcelain=v2",
                    "--branch",
                    "--untracked-files=all",
                ][..],
                &["for-each-ref"],
                &["diff", "--binary"],
                &["diff", "--binary", "--cached"],
                &["config", "--local", "--list"],
            ] {
                let name = format!("{} {args:?}", repo.display());
                out.insert(name, self.git_in(repo, args));
            }
        }
        out
    }

    /// Copies the bundle of another computer here.
    pub fn receive(&self, other: &Self) {
        fs::copy(other.bundle(), self.bundle()).unwrap();
    }

    pub fn plan(&self, target: &Path) -> carryon_core::Result<UnpackPlan> {
        self.plan_with(&self.unpack_options(target))
    }

    pub fn plan_with(&self, options: &UnpackOptions) -> carryon_core::Result<UnpackPlan> {
        unpack::plan(&self.open().unwrap(), options)
    }

    pub fn state(&self) -> PathBuf {
        self.base.join("state")
    }

    pub fn unpack_options(&self, target: &Path) -> UnpackOptions {
        UnpackOptions::new(target, self.roots(), StateDir::new(self.state()))
    }

    pub fn open(&self) -> carryon_core::Result<OpenBundle> {
        self.open_with(PASSPHRASE)
    }

    pub fn open_with(&self, passphrase: &str) -> carryon_core::Result<OpenBundle> {
        let passphrase = Passphrase::from_user(passphrase.into()).unwrap();
        OpenBundle::open(&self.bundle(), passphrase, Limits::default())
    }

    pub fn bundle(&self) -> PathBuf {
        self.base.join("out.carryon")
    }

    pub fn pack_options(&self) -> PackOptions {
        PackOptions {
            scan: ScanOptions::light(&self.project, self.roots()),
            limits: Limits::default(),
        }
    }

    /// Everything that makes the project the same on another computer.
    pub fn full_options(&self) -> PackOptions {
        PackOptions {
            scan: ScanOptions::new(&self.project, self.roots()),
            limits: Limits::default(),
        }
    }

    pub fn pack(&self) -> Bundle {
        self.pack_with(&self.pack_options())
    }

    pub fn pack_with(&self, options: &PackOptions) -> Bundle {
        let output = self.bundle();
        let passphrase = Passphrase::from_user(PASSPHRASE.into()).unwrap();
        let plan = pack::plan(options).unwrap();
        plan.write(&output, &passphrase, true).unwrap();
        Bundle::open(&output, PASSPHRASE)
    }
}

/// A bundle opened with the libraries alone, to check the file format.
pub struct Bundle {
    pub names: Vec<String>,
    pub files: BTreeMap<String, Vec<u8>>,
    pub modes: BTreeMap<String, u32>,
    pub manifest: Value,
}

impl Bundle {
    pub fn open(path: &Path, passphrase: &str) -> Self {
        let mut identity = age::scrypt::Identity::new(passphrase.to_owned().into());
        // Test programs are slower than the released one.
        identity.set_max_work_factor(20);
        let file = age::Decryptor::new(File::open(path).unwrap()).unwrap();
        let file = file.decrypt(std::iter::once(&identity as _)).unwrap();
        let mut tar = tar::Archive::new(zstd::Decoder::new(file).unwrap());
        let mut out = Self {
            names: Vec::new(),
            files: BTreeMap::new(),
            modes: BTreeMap::new(),
            manifest: Value::Null,
        };
        for entry in tar.entries().unwrap() {
            let mut entry = entry.unwrap();
            assert_eq!(entry.header().entry_type(), tar::EntryType::Regular);
            let name = entry.path().unwrap().to_str().unwrap().replace('\\', "/");
            let mut data = Vec::new();
            entry.read_to_end(&mut data).unwrap();
            out.modes
                .insert(name.clone(), entry.header().mode().unwrap());
            out.files.insert(name.clone(), data);
            out.names.push(name);
        }
        out.manifest = serde_json::from_slice(&out.files["manifest.json"]).unwrap();
        out
    }

    /// Names in the bundle that start with `prefix`, without it.
    pub fn below(&self, prefix: &str) -> Vec<&str> {
        let names = self.files.keys();
        names.filter_map(|n| n.strip_prefix(prefix)).collect()
    }
}

pub fn write(path: &Path, contents: impl AsRef<[u8]>) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

pub fn write_lines(path: &Path, lines: &[Value]) {
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    write(path, text);
    make_old(path);
}

/// Moves the change time back, so that the chat does not look like it is running.
pub fn make_old(path: &Path) {
    let old = SystemTime::now() - Duration::from_secs(3600);
    let file = File::options().write(true).open(path).unwrap();
    file.set_modified(old).unwrap();
}

/// Same fields as Claude Code 2.1.358, with invented contents.
pub fn claude_lines(id: &str, cwd: &Path) -> Vec<Value> {
    let cwd = cwd.to_str().unwrap();
    vec![
        json!({"type": "queue-operation", "operation": "enqueue", "sessionId": id,
               "timestamp": "2026-01-02T03:04:05.000Z", "content": CHAT_SECRET}),
        json!({"type": "user", "cwd": cwd, "sessionId": id, "parentUuid": null, "uuid": "u1",
               "timestamp": "2026-01-02T03:04:06.000Z", "version": "2.1.358",
               "message": {"role": "user", "content": CHAT_SECRET}}),
        json!({"type": "assistant", "cwd": cwd, "sessionId": id, "parentUuid": "u1", "uuid": "u2",
               "timestamp": "2026-01-02T03:05:00.000Z", "futureField": {"n": 1.10},
               "message": {"role": "assistant", "content": [{"type": "text", "text": cwd}]}}),
    ]
}

/// Same fields as Codex 0.180.0, with invented contents.
pub fn codex_lines(id: &str, cwd: &Path) -> Vec<Value> {
    let cwd = cwd.to_str().unwrap();
    let time = "2026-01-02T03:04:05.000Z";
    vec![
        json!({"timestamp": time, "type": "session_meta", "payload": {"id": id, "session_id": id,
               "cwd": cwd, "runtime_workspace_roots": [cwd], "cli_version": "0.180.0"}}),
        json!({"timestamp": time, "type": "turn_context", "payload": {"cwd": cwd}}),
        json!({"timestamp": time, "type": "response_item", "payload": {"type": "message",
               "role": "user", "content": [{"type": "input_text", "text": CHAT_SECRET}]}}),
        json!({"timestamp": time, "type": "response_item", "payload": {"type": "message",
               "role": "assistant", "content": [{"type": "output_text", "text": "ok"}]}}),
    ]
}

pub fn codes(warnings: &[Warning]) -> Vec<WarningCode> {
    warnings.iter().map(|w| w.code).collect()
}

/// Makes bundles by hand, also ones that the tool would never make.
pub struct Forge {
    pub manifest: Value,
    /// Contents by name, in order, without the manifest.
    pub files: Vec<(String, Vec<u8>)>,
}

impl Forge {
    /// Starts from a real bundle.
    pub fn from(bundle: &Bundle) -> Self {
        let files = bundle.names[1..].iter();
        Self {
            manifest: bundle.manifest.clone(),
            files: files
                .map(|n| (n.clone(), bundle.files[n].clone()))
                .collect(),
        }
    }

    /// Adds a file to the contents and the manifest.
    pub fn add(&mut self, name: &str, kind: &str, data: &[u8]) {
        let hash: String = sha2_hex(data);
        let entry = json!({"path": name, "kind": kind, "size": data.len(), "sha256": hash});
        self.manifest["entries"].as_array_mut().unwrap().push(entry);
        self.files.push((name.into(), data.into()));
    }

    /// Corrects sizes and hashes after the contents were changed.
    pub fn update_hashes(&mut self) {
        for (entry, (name, data)) in self.manifest["entries"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .zip(&self.files)
        {
            entry["path"] = json!(name);
            entry["size"] = json!(data.len());
            entry["sha256"] = json!(sha2_hex(data));
        }
    }

    pub fn tar(&self) -> Vec<u8> {
        let mut tar = tar::Builder::new(Vec::new());
        let manifest = serde_json::to_vec(&self.manifest).unwrap();
        append(
            &mut tar,
            "manifest.json",
            &manifest,
            tar::EntryType::Regular,
        );
        for (name, data) in &self.files {
            append(&mut tar, name, data, tar::EntryType::Regular);
        }
        tar.into_inner().unwrap()
    }

    pub fn save(&self, path: &Path) {
        encrypt(path, &zstd::encode_all(&self.tar()[..], 0).unwrap());
    }
}

#[cfg(unix)]
pub fn mode(metadata: &fs::Metadata) -> u32 {
    std::os::unix::fs::PermissionsExt::mode(&metadata.permissions()) & 0o777
}

#[cfg(not(unix))]
pub fn mode(_: &fs::Metadata) -> u32 {
    0
}

pub fn sha2_hex(data: &[u8]) -> String {
    use sha2::Digest;
    let hash = sha2::Sha256::digest(data);
    hash.iter().map(|b| format!("{b:02x}")).collect()
}

/// Writes a name into the header without any checks.
pub fn append(tar: &mut tar::Builder<Vec<u8>>, name: &str, data: &[u8], kind: tar::EntryType) {
    let mut header = tar::Header::new_gnu();
    header.set_size(data.len() as u64);
    header.set_mode(0o600);
    if name.len() > 100 {
        header.set_entry_type(tar::EntryType::GNULongName);
        header.set_size(name.len() as u64 + 1);
        header.set_cksum();
        tar.append(&header, [name.as_bytes(), b"\0"].concat().as_slice())
            .unwrap();
        header.set_size(data.len() as u64);
    }
    header.set_entry_type(kind);
    let bytes = name.as_bytes();
    let length = bytes.len().min(100);
    header.as_old_mut().name[..length].copy_from_slice(&bytes[..length]);
    header.set_cksum();
    tar.append(&header, data).unwrap();
}

/// Encrypts with little work, to keep tests fast.
pub fn encrypt(path: &Path, data: &[u8]) {
    let mut recipient = age::scrypt::Recipient::new(PASSPHRASE.to_owned().into());
    recipient.set_work_factor(4);
    let encryptor = age::Encryptor::with_recipients(std::iter::once(&recipient as _)).unwrap();
    let mut out = encryptor.wrap_output(File::create(path).unwrap()).unwrap();
    std::io::Write::write_all(&mut out, data).unwrap();
    out.finish().unwrap();
}

/// Every file below `dir` with its contents and change time.
pub fn snapshot(dir: &Path) -> Vec<(PathBuf, Vec<u8>, SystemTime)> {
    let mut out = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let metadata = path.symlink_metadata().unwrap();
            if metadata.is_dir() {
                pending.push(path);
            } else {
                let contents = fs::read(&path).unwrap_or_default();
                out.push((path, contents, metadata.modified().unwrap()));
            }
        }
    }
    out.sort();
    out
}
