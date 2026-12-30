mod common;

use std::fs;
use std::path::Path;

use carryon_core::Error;
use carryon_core::pack::{Limits, plan};
use carryon_core::passphrase::Passphrase;
use carryon_core::warning::WarningCode;
use common::{Bundle, CHAT_SECRET, ENV_SECRET, Lab, PASSPHRASE, codes, snapshot, write};
use serde_json::json;
use sha2::{Digest, Sha256};

const A: &str = "aaaaaaaa-0000-4000-8000-000000000001";
const B: &str = "bbbbbbbb-0000-4000-8000-000000000002";

fn passphrase() -> Passphrase {
    Passphrase::from_user(PASSPHRASE.into()).unwrap()
}

/// Applies a bundle to a clone with plain Git commands.
fn restore(lab: &Lab, bundle: &Bundle, target: &Path) {
    let temporary = lab.base.join("restore");
    for (name, data) in &bundle.files {
        write(&temporary.join(name), data);
    }
    let file = |name: &str| temporary.join(name).to_str().unwrap().to_owned();
    if bundle.files.contains_key("git/commits.bundle") {
        let commits = file("git/commits.bundle");
        lab.git_in(target, &["bundle", "verify", "-q", &commits]);
        lab.git_in(target, &["fetch", "-q", &commits, "HEAD"]);
    }
    let head = bundle.manifest["git"]["head"].as_str().unwrap();
    lab.git_in(target, &["checkout", "-q", "-B", "main", head]);
    for (patch, arguments) in [
        ("git/staged.patch", &["apply", "--index"][..]),
        ("git/unstaged.patch", &["apply"]),
    ] {
        if bundle.files.contains_key(patch) {
            let patch = file(patch);
            lab.git_in(target, &[arguments, &[patch.as_str()]].concat());
        }
    }
    for name in bundle.below("files/") {
        write(&target.join(name), &bundle.files[&format!("files/{name}")]);
    }
}

fn status(lab: &Lab, dir: &Path) -> String {
    let arguments = ["status", "--porcelain=v2", "--untracked-files=all"];
    lab.git_in(dir, &arguments)
}

fn clone(lab: &Lab) -> std::path::PathBuf {
    let target = lab.base.join("other home/renamed");
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    let source = lab.project.to_str().unwrap();
    let arguments = ["clone", "-q", "--no-local", "-c", "core.autocrlf=false"];
    let places = [source, target.to_str().unwrap()];
    lab.git_in(&lab.base, &[&arguments[..], &places].concat());
    target
}

#[test]
fn every_kind_of_change_survives() {
    let lab = Lab::with_repo();
    let binary: Vec<u8> = (0..=255).cycle().take(5000).collect();
    lab.write("both.txt", "1\n2\n3\n");
    lab.write("binary.bin", &binary);
    lab.write("delete me.txt", "x\n");
    lab.write("delete staged.txt", "x\n");
    lab.write("no newline.txt", "x");
    lab.write("windows.txt", "a\r\nb\r\n");
    lab.commit("base");
    lab.pushed_remote();
    let target = clone(&lab);

    lab.write("pushed later.txt", "new commit\n");
    lab.commit("not pushed");
    lab.write("both.txt", "staged\n2\n3\n");
    lab.write("new staged ü.txt", "new\n");
    lab.git(&["rm", "-q", "delete staged.txt"]);
    lab.git(&["add", "."]);
    lab.write("both.txt", "staged\n2\nunstaged\n");
    let changed: Vec<u8> = binary.iter().rev().copied().collect();
    lab.write("binary.bin", &changed);
    lab.write("no newline.txt", "y");
    lab.write("windows.txt", "a\r\nc\r\n");
    fs::remove_file(lab.path("delete me.txt")).unwrap();
    lab.write("deep/un tracked/日本.bin", &binary);
    // Settings that change how patches look must not matter.
    for (key, value) in [
        ("diff.noprefix", "true"),
        ("diff.mnemonicPrefix", "true"),
        ("diff.context", "0"),
        ("diff.renames", "copies"),
        ("color.ui", "always"),
        ("diff.external", "false"),
    ] {
        lab.git(&["config", key, value]);
    }

    let bundle = lab.pack();
    assert_eq!(bundle.manifest["git"]["commits"], "unpushed");
    assert_eq!(
        bundle.manifest["git"]["requires"],
        json!([lab.git(&["rev-parse", "HEAD~1"])])
    );
    restore(&lab, &bundle, &target);
    assert_eq!(status(&lab, &target), status(&lab, &lab.project));
    for name in [
        "both.txt",
        "binary.bin",
        "no newline.txt",
        "windows.txt",
        "new staged ü.txt",
        "deep/un tracked/日本.bin",
        "pushed later.txt",
    ] {
        let (a, b) = (fs::read(target.join(name)), fs::read(lab.path(name)));
        assert_eq!(a.unwrap(), b.unwrap(), "{name}");
    }
    assert!(!target.join("delete me.txt").exists());
}

#[test]
fn has_no_git_bundle_when_everything_is_pushed() {
    let lab = Lab::with_repo();
    lab.pushed_remote();
    let bundle = lab.pack();
    assert_eq!(bundle.names, ["manifest.json"]);
    assert_eq!(bundle.manifest["git"]["commits"], "none");
    let url = &bundle.manifest["git"]["remote"]["url"];
    assert_eq!(url, "https://github.com/a/b.git");
}

#[test]
fn includes_all_history_without_a_remote_or_when_asked() {
    let lab = Lab::with_repo();
    lab.git(&["branch", "idea"]);
    lab.git(&["tag", "v1"]);
    let refs = |bundle: &Bundle| {
        assert_eq!(bundle.manifest["git"]["commits"], "full");
        assert_eq!(bundle.manifest["git"]["requires"], json!([]));
        let file = lab.base.join("commits");
        write(&file, &bundle.files["git/commits.bundle"]);
        let heads = lab.git(&["bundle", "list-heads", file.to_str().unwrap()]);
        let names = heads.lines().map(|l| l.split(' ').nth(1).unwrap());
        let mut names: Vec<_> = names.map(str::to_owned).collect();
        names.sort();
        let target = lab.base.join("from bundle");
        let places = [file.to_str().unwrap(), target.to_str().unwrap()];
        lab.git_in(&lab.base, &["clone", "-q", places[0], places[1]]);
        fs::remove_dir_all(target).unwrap();
        names
    };
    let all = ["HEAD", "refs/heads/idea", "refs/heads/main", "refs/tags/v1"];
    assert_eq!(refs(&lab.pack()), all);
    lab.pushed_remote();
    let mut options = lab.pack_options();
    options.scan.full_history = true;
    assert_eq!(refs(&lab.pack_with(&options)), all);
}

#[test]
fn packs_unusual_repositories() {
    let lab = Lab::new();
    lab.init(&lab.project);
    lab.write("a.txt", "staged\n");
    lab.git(&["add", "."]);
    let bundle = lab.pack();
    assert_eq!(bundle.names, ["manifest.json", "git/staged.patch"]);
    assert_eq!(bundle.manifest["git"]["head"], json!(null));

    let head = lab.commit("first");
    lab.git(&["checkout", "-q", "--detach"]);
    let bundle = lab.pack();
    assert_eq!(bundle.names, ["manifest.json", "git/commits.bundle"]);
    assert_eq!(bundle.manifest["git"]["head"], head.as_str());
    assert_eq!(bundle.manifest["git"]["branch"], json!(null));
}

#[test]
fn manifest_describes_every_file() {
    let lab = Lab::with_repo();
    lab.pushed_remote();
    lab.write("README.md", "changed\n");
    lab.write("notes.txt", "note");
    lab.write(".env", "A=1");
    lab.write("ignored/key.pem", "key");
    let chat = lab.claude_chat(A, &lab.path("src"));
    write(
        &chat.with_extension("").join("subagents/agent-1.jsonl"),
        "{}\n",
    );
    lab.claude_chat(B, &lab.project);
    let memory = lab.claude_folder(&lab.project).join("memory/MEMORY.md");
    write(&memory, "note");
    lab.codex_chat(B, &lab.project);
    let mut options = lab.pack_options();
    options.scan.include = vec!["*.pem".into()];

    let bundle = lab.pack_with(&options);
    let manifest = &bundle.manifest;
    assert_eq!(manifest["format_version"], 2);
    assert_eq!(manifest["source"]["os"], std::env::consts::OS);
    let root = lab.project.to_str().unwrap();
    assert_eq!(manifest["source"]["project_path"], root);

    let claude = "agents/claude-code/sessions";
    let codex = format!("rollout-2026-01-02T03-04-05-{B}.jsonl");
    let mut kinds: Vec<(String, String)> = Vec::new();
    for entry in manifest["entries"].as_array().unwrap() {
        let path = entry["path"].as_str().unwrap();
        let data = &bundle.files[path];
        assert_eq!(entry["size"], data.len());
        let hash: String = Sha256::digest(data)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(entry["sha256"], hash);
        kinds.push((path.into(), entry["kind"].as_str().unwrap().into()));
    }
    // The manifest comes first and lists the rest in order.
    assert_eq!(bundle.names[0], "manifest.json");
    assert!(bundle.names[1..].iter().eq(kinds.iter().map(|k| &k.0)));
    kinds.sort();
    let mut expected = vec![
        ("git/unstaged.patch".to_owned(), "unstaged-patch"),
        ("files/notes.txt".to_owned(), "untracked"),
        ("env/.env".to_owned(), "env"),
        ("include/ignored/key.pem".to_owned(), "included"),
        (format!("{claude}/{A}.jsonl"), "session"),
        (format!("{claude}/{A}/subagents/agent-1.jsonl"), "session"),
        (format!("{claude}/{B}.jsonl"), "session"),
        ("agents/claude-code/memory/MEMORY.md".to_owned(), "memory"),
        (
            format!("agents/codex/sessions/2026/01/02/{codex}"),
            "session",
        ),
    ];
    expected.sort();
    assert!(
        kinds
            .iter()
            .map(|(p, k)| (p, k.as_str()))
            .eq(expected.iter().map(|(p, k)| (p, *k)))
    );

    // Chats are stored unchanged, with the folder they belong to.
    let name = format!("{claude}/{A}.jsonl");
    assert_eq!(bundle.files[&name], fs::read(chat).unwrap());
    let sessions = manifest["agents"][0]["sessions"].as_array().unwrap();
    let session = sessions.iter().find(|s| s["id"] == A).unwrap();
    assert_eq!(session["folder"], "src");
    assert_eq!(session["entries"].as_array().unwrap().len(), 2);
}

#[test]
fn compressed_codex_chats_are_stored_as_text() {
    let lab = Lab::with_repo();
    let path = lab.codex_chat(A, &lab.project);
    let text = fs::read(&path).unwrap();
    let small = path.with_extension("jsonl.zst");
    fs::write(small, zstd::encode_all(&text[..], 0).unwrap()).unwrap();
    fs::remove_file(path).unwrap();
    let bundle = lab.pack();
    let names = bundle.below("agents/codex/sessions/2026/01/02/");
    assert_eq!(names, [format!("rollout-2026-01-02T03-04-05-{A}.jsonl")]);
    assert!(bundle.files.values().any(|f| *f == text));
}

#[test]
fn env_files_and_chats_can_be_left_out() {
    let lab = Lab::with_repo();
    lab.write(".env", ENV_SECRET);
    // Not ignored, so Git reports it as an ordinary new file.
    lab.write("api/.env", ENV_SECRET);
    lab.write(".gitignore", "/.env\n");
    lab.claude_chat(A, &lab.project);
    lab.codex_chat(B, &lab.project);
    assert_eq!(lab.pack().below("env/"), [".env", "api/.env"]);
    assert!(lab.pack().below("files/").is_empty());

    let mut options = lab.pack_options();
    options.scan.env = false;
    options.scan.sessions = false;
    let bundle = lab.pack_with(&options);
    assert_eq!(bundle.names.len(), 3, "{:?}", bundle.names);
    let secrets = [ENV_SECRET, CHAT_SECRET];
    for (name, data) in &bundle.files {
        let text = String::from_utf8_lossy(data);
        assert!(!secrets.iter().any(|s| text.contains(s)), "{name}");
    }
}

#[test]
fn never_packs_logins_or_local_settings() {
    let lab = Lab::with_repo();
    lab.pushed_remote();
    // The data folders are inside the project, as in a home folder in Git.
    let mut options = lab.pack_options();
    options.scan.agents.claude = lab.path("home/.claude");
    options.scan.agents.codex = lab.path("home/.codex");
    lab.write("home/.claude/.credentials.json", "login");
    lab.write("home/.claude/history.jsonl", "data");
    lab.write("home/.claude.json", "login");
    lab.write("home/.codex/auth.json", "login");
    lab.write("copy/.codex/auth.json", "login");
    lab.write(".claude/settings.local.json", "{}");
    lab.write(".claude/commands/x.md", "fine");
    lab.write("old.carryon", "bundle");
    options.scan.include = vec!["**".into()];

    let plan = plan(&options).unwrap();
    let found = codes(&plan.report.warnings);
    assert!(found.contains(&WarningCode::LoginSkipped));
    assert!(found.contains(&WarningCode::LocalSettingsSkipped));
    assert_eq!(
        lab.pack_with(&options).below("files/"),
        [".claude/commands/x.md"]
    );

    options.scan.include = vec!["settings.local.json".into()];
    assert_eq!(
        lab.pack_with(&options).below("files/"),
        [".claude/commands/x.md", ".claude/settings.local.json"]
    );
}

#[test]
fn includes_only_what_was_asked_for() {
    let lab = Lab::with_repo();
    lab.write("ignored/a.conf", "1");
    lab.write("ignored/deep/a.conf", "1");
    lab.write("ignored/b.txt", "1");
    lab.write("node_modules/a.conf", "1");
    let with = |patterns: &[&str]| {
        let mut options = lab.pack_options();
        options.scan.include = patterns.iter().map(|p| (*p).to_owned()).collect();
        options
    };
    let names = |patterns: &[&str]| -> Vec<String> {
        let plan = plan(&with(patterns)).unwrap();
        let files = plan.report.included_files.into_iter();
        files.map(|f| f.path).collect()
    };
    assert_eq!(
        names(&["*.conf"]),
        ["ignored/a.conf", "ignored/deep/a.conf"]
    );
    assert_eq!(names(&["ignored/*.conf"]), ["ignored/a.conf"]);
    assert_eq!(names(&["/ignored/b.txt"]), ["ignored/b.txt"]);
    let plan_ = plan(&with(&["nothing"])).unwrap();
    assert_eq!(
        codes(&plan_.report.warnings),
        [WarningCode::PatternMatchedNothing]
    );
    assert!(matches!(
        plan(&with(&["a["])),
        Err(Error::InvalidPattern(_))
    ));
}

#[test]
fn refuses_projects_that_cannot_be_packed() {
    let lab = Lab::new();
    assert!(matches!(
        plan(&lab.pack_options()),
        Err(Error::NotARepository(_))
    ));

    let lab = Lab::with_repo();
    lab.git(&["checkout", "-q", "-b", "side"]);
    lab.write("README.md", "side\n");
    lab.commit("side");
    lab.git(&["checkout", "-q", "main"]);
    lab.write("README.md", "main\n");
    lab.commit("main");
    assert!(
        !lab.git_output(&lab.project, &["merge", "side"])
            .status
            .success()
    );
    assert!(matches!(
        plan(&lab.pack_options()),
        Err(Error::OperationInProgress(_))
    ));
    lab.git(&["merge", "--abort"]);

    // A stash that conflicts leaves conflicts without an unfinished operation.
    lab.write("README.md", "stash\n");
    lab.git(&["stash", "-q"]);
    lab.write("README.md", "other\n");
    lab.commit("other");
    lab.git_output(&lab.project, &["stash", "pop"]);
    assert!(matches!(
        plan(&lab.pack_options()),
        Err(Error::UnmergedFiles(_))
    ));
}

#[test]
fn refuses_a_shallow_clone_that_lacks_history() {
    let lab = Lab::with_repo();
    lab.commit("second");
    let target = lab.base.join("shallow");
    let url = format!("file://{}", lab.project.display()).replace('\\', "/");
    let url = if cfg!(windows) {
        url.replacen("file://", "file:///", 1)
    } else {
        url
    };
    lab.git_in(
        &lab.base,
        &[
            "clone",
            "-q",
            "--depth",
            "1",
            &url,
            target.to_str().unwrap(),
        ],
    );
    let mut options = lab.pack_options();
    options.scan.path = target;
    let result = plan(&options)
        .unwrap()
        .write(&lab.base.join("x"), &passphrase(), false);
    assert!(matches!(result, Err(Error::ShallowRepository)));
    assert!(!lab.base.join("x").exists());
}

#[test]
fn enforces_limits() {
    let lab = Lab::with_repo();
    lab.write("a.txt", "12345");
    let mut options = lab.pack_options();
    let mut write = |entries, size| {
        options.limits = Limits { entries, size };
        plan(&options)
            .unwrap()
            .write(&lab.base.join("x"), &passphrase(), false)
    };
    assert!(matches!(
        write(1, 1 << 30),
        Err(Error::TooManyEntries { found: 2, limit: 1 })
    ));
    assert!(matches!(
        write(2, 10),
        Err(Error::TooLarge { limit: 10, .. })
    ));
    assert!(write(2, 1 << 30).is_ok());
}

#[test]
fn notices_changes_after_the_plan() {
    let lab = Lab::with_repo();
    let plan = plan(&lab.pack_options()).unwrap();
    lab.write("late.txt", "1");
    let output = lab.base.join("x");
    let result = plan.write(&output, &passphrase(), false);
    assert!(matches!(result, Err(Error::ChangedSincePlan)));
    assert!(!output.exists());
}

#[test]
fn handles_the_output_file_with_care() {
    let lab = Lab::with_repo();
    let before = snapshot(&lab.project);
    let plan_ = plan(&lab.pack_options()).unwrap();
    let output = plan_.output_path(Some(&lab.project), false).unwrap();
    assert_eq!(output, lab.path("My app é.carryon"));
    // Writing into the project itself works too.
    let report = plan_.write(&output, &passphrase(), false).unwrap();
    assert!(report.inside_project);
    assert_eq!(report.size, fs::metadata(&output).unwrap().len());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&output).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let mut after = snapshot(&lab.project);
    after.retain(|f| f.0 != output);
    assert_eq!(after, before);

    let plan_ = plan(&lab.pack_options()).unwrap();
    assert!(matches!(
        plan_.output_path(Some(&output), false),
        Err(Error::OutputExists(_))
    ));
    assert!(matches!(
        plan_.write(&output, &passphrase(), false),
        Err(Error::OutputExists(_))
    ));
    assert!(plan_.output_path(Some(&output), true).is_ok());
    // The earlier bundle is not packed again.
    assert!(lab.pack().below("files/").is_empty());
}

#[test]
fn the_file_is_encrypted() {
    let lab = Lab::with_repo();
    lab.write(".env", ENV_SECRET);
    lab.pack();
    let raw = fs::read(lab.base.join("out.carryon")).unwrap();
    assert!(raw.starts_with(b"age-encryption.org/v1\n-> scrypt "));
    for text in [ENV_SECRET, "manifest.json", "README"] {
        let found = raw.windows(text.len()).any(|w| w == text.as_bytes());
        assert!(!found, "{text}");
    }
    let wrong = age::scrypt::Identity::new("wrong passphrase".to_owned().into());
    let file = age::Decryptor::new(&raw[..]).unwrap();
    assert!(file.decrypt(std::iter::once(&wrong as _)).is_err());
}

#[cfg(unix)]
#[test]
fn unix_only_files() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let lab = Lab::with_repo();
    lab.write("run.sh", "#!/bin/sh\n");
    fs::set_permissions(lab.path("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    symlink("/etc/passwd", lab.path("link")).unwrap();
    lab.write("what?.txt", "1");
    lab.write("con", "1");
    lab.write("name.txt", "1");
    #[cfg(target_os = "linux")]
    lab.write("NAME.txt", "1");
    let chat = lab.claude_chat(A, &lab.project).with_extension("");
    write(&chat.join("tool-results/a:b.txt"), "1");
    write(&chat.join("tool-results/ab.txt"), "1");

    let plan = plan(&lab.pack_options()).unwrap();
    let skipped: Vec<_> = codes(&plan.report.warnings);
    let count = |code| skipped.iter().filter(|c| **c == code).count();
    let expected = if cfg!(target_os = "linux") { 3 } else { 2 };
    assert_eq!(count(WarningCode::FileSkipped), expected);
    assert_eq!(count(WarningCode::SessionFilesSkipped), 1);
    let bundle = lab.pack();
    let names = bundle.below("files/");
    assert_eq!(names.len(), 2);
    assert!(names.contains(&"run.sh"));
    assert_eq!(bundle.modes["files/run.sh"], 0o700);
    assert_eq!(bundle.modes["git/commits.bundle"], 0o600);
    let entries = bundle.manifest["entries"].as_array().unwrap();
    let executable: Vec<_> = entries.iter().filter(|e| e["executable"] == true).collect();
    assert_eq!(executable.len(), 1);
    let results = format!("agents/claude-code/sessions/{A}/tool-results/");
    assert_eq!(bundle.below(&results), ["ab.txt"]);
}
