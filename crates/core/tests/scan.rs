mod common;

use std::fs;

use carryon_core::agent::Discovery;
use carryon_core::envfiles::ProjectFile;
use carryon_core::git::GitOperation;
use carryon_core::runtime::Runtime;
use carryon_core::warning::WarningCode;
use common::{CHAT_SECRET, ENV_SECRET, Lab, claude_lines, codes, snapshot, write, write_lines};

const A: &str = "aaaaaaaa-0000-4000-8000-000000000001";
const B: &str = "bbbbbbbb-0000-4000-8000-000000000002";
const C: &str = "cccccccc-0000-4000-8000-000000000003";

fn ids(found: &Discovery) -> Vec<(&str, &str)> {
    let mut ids: Vec<_> = found
        .sessions
        .iter()
        .map(|s| (s.id.as_str(), s.folder.as_str()))
        .collect();
    ids.sort_unstable();
    ids
}

#[test]
fn finds_claude_chats_of_the_project_and_its_subfolders() {
    let lab = Lab::with_repo();
    fs::create_dir_all(lab.path("src/ui")).unwrap();
    lab.claude_chat(A, &lab.project);
    lab.claude_chat(B, &lab.path("src/ui"));
    // A neighbour whose name starts the same way.
    let neighbour = lab.base.join("My app é-2");
    lab.claude_chat(C, &neighbour);

    let report = lab.scan_at(&lab.path("src"));
    assert_eq!(report.project.root, lab.project);
    let claude = &report.agents[0];
    assert_eq!(ids(claude), [(A, ""), (B, "src/ui")]);
    let session = &claude.sessions[0];
    assert_eq!(session.messages, 2);
    assert_eq!(session.malformed_lines, 0);
    assert!(!session.may_be_running);
    assert_eq!(
        session.last_activity.unwrap().to_string(),
        "2026-01-02T03:05:00Z"
    );
    assert_eq!(codes(&report.warnings), []);
}

#[test]
fn different_paths_with_the_same_folder_name_are_told_apart() {
    let lab = Lab::with_repo();
    // Both paths encode to the same folder name.
    let twin = lab.base.join("My-app é");
    assert_eq!(lab.claude_folder(&twin), lab.claude_folder(&lab.project));
    lab.claude_chat(A, &lab.project);
    lab.claude_chat(B, &twin);
    write(&lab.claude_folder(&twin).join("memory/MEMORY.md"), "note");

    let report = lab.scan();
    assert_eq!(ids(&report.agents[0]), [(A, "")]);
    // It is unknown which of the two projects the memory belongs to.
    assert!(report.agents[0].memory.is_empty());
    assert_eq!(codes(&report.warnings), [WarningCode::MemorySkipped]);
}

#[test]
fn a_chat_belongs_to_the_folder_it_started_in() {
    let lab = Lab::with_repo();
    let mut lines = claude_lines(A, &lab.project);
    // A resumed chat can start with lines from somewhere else.
    lines.insert(0, claude_lines(A, &lab.base)[1].clone());
    lines.extend(claude_lines(A, &lab.base.join("elsewhere")));
    let path = lab.claude_folder(&lab.project).join(format!("{A}.jsonl"));
    write_lines(&path, &lines);
    assert_eq!(ids(&lab.scan().agents[0]), [(A, "")]);
}

#[test]
fn includes_subagents_tool_results_and_memory() {
    let lab = Lab::with_repo();
    let main = lab.claude_chat(A, &lab.project);
    let folder = lab.claude_folder(&lab.project);
    write(&folder.join(A).join("subagents/agent-1.jsonl"), "{}\n");
    write(&folder.join(A).join("tool-results/x.txt"), "result");
    write(&folder.join(A).join("other.json"), "{}");
    write_lines(
        &folder.join("agent-old.jsonl"),
        &claude_lines(A, &lab.project),
    );
    write(&folder.join("memory/MEMORY.md"), "note");

    let report = lab.scan();
    let claude = &report.agents[0];
    let session = &claude.sessions[0];
    assert_eq!(session.extra_files, 3);
    let main = fs::metadata(main).unwrap().len();
    let old = fs::metadata(folder.join("agent-old.jsonl")).unwrap().len();
    assert_eq!(session.size, main + old + 3 + 6);
    // The extra files were written just now.
    assert!(session.may_be_running);
    assert_eq!(claude.memory[0].path, "agents/claude-code/memory/MEMORY.md");
    assert_eq!(
        codes(&report.warnings),
        [
            WarningCode::SessionFilesSkipped,
            WarningCode::SessionMayBeRunning
        ]
    );
}

#[test]
fn survives_damaged_and_unusual_lines() {
    let lab = Lab::with_repo();
    let path = lab.claude_chat(A, &lab.project);
    let mut text = fs::read(&path).unwrap();
    text.extend(b"{\"cut off\n\n[1,2]\n{\"cwd\":5,\"type\":null}\n\xff\xfe\n{\"type\":\"user\"}");
    write(&path, text);
    // Only a queue line: nothing says which folder this belongs to.
    let folder = lab.claude_folder(&lab.project);
    write_lines(
        &folder.join(format!("{B}.jsonl")),
        &claude_lines(B, &lab.project)[..1],
    );
    write(&folder.join("not-a-session.jsonl"), "{}");

    let report = lab.scan();
    let session = &report.agents[0].sessions[0];
    // The cut off line, the empty line, and the line that is not text.
    assert_eq!(session.malformed_lines, 3);
    assert_eq!(session.messages, 3);
    assert_eq!(report.agents[0].sessions.len(), 1);
    assert_eq!(
        codes(&report.warnings),
        [
            WarningCode::SessionNotConfirmed,
            WarningCode::SessionMayBeRunning,
            WarningCode::SessionMalformedLines
        ]
    );
}

#[test]
fn finds_codex_chats_plain_archived_and_compressed() {
    let lab = Lab::with_repo();
    let plain = lab.codex_chat(A, &lab.project);
    lab.codex_chat(
        "dddddddd-0000-4000-8000-000000000004",
        &lab.base.join("other"),
    );

    let archived = lab.codex_chat(B, &lab.path("api"));
    let target = lab
        .codex()
        .join("archived_sessions")
        .join(archived.file_name().unwrap());
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    fs::rename(archived, target).unwrap();

    let packed = lab.codex_chat(C, &lab.project);
    let text = fs::read(&packed).unwrap();
    let small = packed.with_extension("jsonl.zst");
    fs::write(&small, zstd::encode_all(&text[..], 0).unwrap()).unwrap();
    common::make_old(&small);
    fs::remove_file(packed).unwrap();
    write(&plain.with_file_name("rollout-broken.jsonl"), "nope\n");

    let report = lab.scan();
    let codex = &report.agents[1];
    assert_eq!(ids(codex), [(A, ""), (B, "api"), (C, "")]);
    let size = text.len() as u64;
    assert!(codex.sessions.iter().all(|s| s.messages == 2));
    assert_eq!(
        codex.sessions.iter().find(|s| s.id == C).unwrap().size,
        size
    );
    assert_eq!(codes(&report.warnings), [WarningCode::SessionUnreadable]);
}

#[test]
fn leaves_out_chats_of_other_worktrees() {
    let lab = Lab::with_repo();
    let tree = lab.path("ignored/tree");
    lab.git(&[
        "worktree",
        "add",
        "-q",
        tree.to_str().unwrap(),
        "-b",
        "side",
    ]);
    lab.claude_chat(A, &lab.project);
    lab.claude_chat(B, &tree);
    lab.codex_chat(C, &tree);

    let report = lab.scan();
    assert_eq!(ids(&report.agents[0]), [(A, "")]);
    assert_eq!(ids(&report.agents[1]), []);
    assert_eq!(
        codes(&report.warnings),
        [
            WarningCode::SessionOtherWorktree,
            WarningCode::SessionOtherWorktree
        ]
    );
    // From inside the worktree it is the other way round.
    assert_eq!(ids(&lab.scan_at(&tree).agents[0]), [(B, "")]);
}

#[test]
fn reports_git_state() {
    let lab = Lab::with_repo();
    lab.pushed_remote();
    lab.write("new.txt", "1");
    let head = lab.commit("second");
    lab.write("staged ü.txt", "1");
    lab.git(&["add", "."]);
    lab.write("staged ü.txt", "2");
    fs::remove_file(lab.path("new.txt")).unwrap();
    lab.write("dir/loose file.txt", "1");

    let git = lab.scan().git.unwrap();
    assert_eq!(git.head.as_deref(), Some(head.as_str()));
    assert_eq!(git.branch.as_deref(), Some("main"));
    assert_eq!(git.remote.unwrap().url, "https://github.com/a/b.git");
    assert_eq!(git.unpushed_commits, 1);
    assert_eq!(git.staged, ["staged ü.txt"]);
    assert_eq!(git.unstaged, ["new.txt", "staged ü.txt"]);
    assert_eq!(git.untracked, ["dir/loose file.txt"]);
    assert_eq!(git.operation, None);
}

#[test]
fn reports_unusual_repositories() {
    let lab = Lab::new();
    lab.init(&lab.project);
    let git = lab.scan().git.unwrap();
    assert_eq!((git.head, git.branch.as_deref()), (None, Some("main")));

    lab.commit("first");
    lab.git(&["checkout", "-q", "--detach"]);
    let git = lab.scan().git.unwrap();
    assert_eq!((git.branch, git.unpushed_commits), (None, 1));

    let remote = lab.base.join("s3cret.git");
    lab.git(&["remote", "add", "origin", remote.to_str().unwrap()]);
    let report = lab.scan();
    assert_eq!(report.git.unwrap().remote, None);
    assert_eq!(
        codes(&report.warnings),
        [WarningCode::RemoteNotTransferable]
    );
    assert!(!report.warnings[0].message.contains("s3cret"));
}

#[test]
fn warns_about_what_cannot_be_moved() {
    let lab = Lab::with_repo();
    lab.write(".gitattributes", "*.bin filter=lfs\n");
    lab.write("big.bin", "pointer");
    lab.write("local.conf", "1");
    lab.write(".env.shared", "A=1");
    lab.git(&["add", "-f", ".env.shared"]);
    lab.commit("lfs");
    lab.pushed_remote();
    lab.git(&["branch", "same"]);
    lab.git(&["checkout", "-q", "-b", "idea"]);
    lab.commit("idea");
    lab.git(&["checkout", "-q", "main"]);

    lab.write("README.md", "stash me");
    lab.git(&["stash", "-q"]);
    lab.git(&["update-index", "--skip-worktree", "local.conf"]);
    lab.write("big.bin", "changed");
    lab.write(".env.shared", "A=2");
    let nested = lab.path("nested");
    lab.init(&nested);
    let head = lab.git(&["rev-parse", "HEAD"]);
    let link = format!("160000,{head},module");
    lab.git(&["update-index", "--add", "--cacheinfo", &link]);

    let report = lab.scan();
    let found = codes(&report.warnings);
    for code in [
        WarningCode::LfsChanges,
        WarningCode::Stashes,
        WarningCode::HiddenChanges,
        WarningCode::Submodules,
        WarningCode::OtherBranchesUnpushed,
        WarningCode::TrackedEnvChanged,
        WarningCode::FileSkipped,
    ] {
        assert_eq!(found.iter().filter(|c| **c == code).count(), 1, "{code:?}");
    }
    assert_eq!(found.len(), 7);
    let text = |code| {
        let found = report.warnings.iter().find(|w| w.code == code);
        &found.unwrap().message
    };
    assert!(text(WarningCode::OtherBranchesUnpushed).ends_with(": idea."));
    assert!(text(WarningCode::LfsChanges).contains("LOST"));
    assert!(text(WarningCode::FileSkipped).contains("nested/"));
}

#[test]
fn detects_unfinished_operations() {
    let lab = Lab::with_repo();
    lab.git(&["checkout", "-q", "-b", "side"]);
    lab.write("README.md", "side\n");
    let side = lab.commit("side");
    lab.git(&["checkout", "-q", "main"]);
    lab.write("README.md", "main\n");
    lab.commit("main");
    for (command, abort, expected) in [
        (vec!["merge", "side"], "merge", GitOperation::Merge),
        (vec!["rebase", "side"], "rebase", GitOperation::Rebase),
        (
            vec!["cherry-pick", &side],
            "cherry-pick",
            GitOperation::CherryPick,
        ),
        (
            vec!["revert", "--no-edit", &side],
            "revert",
            GitOperation::Revert,
        ),
    ] {
        assert!(!lab.git_output(&lab.project, &command).status.success());
        let report = lab.scan();
        assert_eq!(report.git.unwrap().operation, Some(expected));
        assert!(codes(&report.warnings).contains(&WarningCode::GitOperationInProgress));
        lab.git(&[abort, "--abort"]);
    }
    assert_eq!(lab.scan().git.unwrap().operation, None);
}

#[test]
fn finds_env_files_but_not_in_dependencies() {
    let lab = Lab::with_repo();
    lab.write(".env", "A=1");
    lab.write("api/.env.local", "A=1");
    lab.write("ignored/deep/.env", "A=1");
    lab.write(".environment", "no");
    lab.write("node_modules/x/.env", "no");
    lab.write("custom-env/pyvenv.cfg", "");
    lab.write("custom-env/.env", "no");
    lab.write(".env.example", "tracked");
    lab.git(&["add", "-f", ".env.example"]);
    lab.git(&["commit", "-qm", "example"]);

    let found: Vec<_> = lab.scan().env_files.into_iter().map(|f| f.path).collect();
    assert_eq!(found, [".env", "api/.env.local", "ignored/deep/.env"]);
}

#[cfg(unix)]
#[test]
fn does_not_follow_links() {
    let lab = Lab::with_repo();
    write(&lab.base.join("shared/.env"), "A=1");
    std::os::unix::fs::symlink(lab.base.join("shared/.env"), lab.path(".env")).unwrap();
    std::os::unix::fs::symlink(lab.base.join("shared"), lab.path("linked")).unwrap();
    let report = lab.scan();
    assert!(report.env_files.is_empty());
    assert_eq!(codes(&report.warnings), [WarningCode::FileSkipped]);

    // Opening the project through a link finds the same project.
    let link = lab.base.join("link");
    std::os::unix::fs::symlink(&lab.project, &link).unwrap();
    assert_eq!(lab.scan_at(&link).project.root, lab.project);
}

#[test]
fn detects_runtimes() {
    let lab = Lab::with_repo();
    lab.write(".nvmrc", "v22.1.0\n");
    lab.write("package.json", r#"{"engines":{"node":">=20"}}"#);
    lab.write("package-lock.json", "{}");
    lab.write("web/yarn.lock", "");
    lab.write("web/.yarnrc.yml", "");
    lab.write(
        "py/pyproject.toml",
        "[project]\nrequires-python = '>=3.12'\n",
    );
    lab.write("py/uv.lock", "");
    lab.write("py/requirements.txt", "");
    lab.write("old/requirements.txt", "");
    lab.write("old/.tool-versions", "python 3.11.2\nruby 3\nnodejs 18\n");

    let found = lab.scan().runtimes;
    let wanted: Vec<_> = found
        .required
        .iter()
        .map(|r| (r.source.as_str(), r.runtime, r.version.as_str()))
        .collect();
    assert_eq!(
        wanted,
        [
            (".nvmrc", Runtime::Node, "v22.1.0"),
            ("old/.tool-versions", Runtime::Python, "3.11.2"),
            ("old/.tool-versions", Runtime::Node, "18"),
            ("package.json", Runtime::Node, ">=20"),
            ("py/pyproject.toml", Runtime::Python, ">=3.12"),
        ]
    );
    let installs: Vec<_> = found
        .installs
        .iter()
        .map(|i| (i.folder.as_str(), i.command.join(" ")))
        .collect();
    let expected = [
        ("old", "python -m pip install -r requirements.txt"),
        ("", "npm ci"),
        ("py", "uv sync --frozen"),
        ("web", "yarn install --immutable"),
    ];
    assert_eq!(installs, expected.map(|(f, c)| (f, c.to_owned())));
}

#[test]
fn works_without_a_repository() {
    let lab = Lab::new();
    lab.write(".env", "A=1");
    lab.write("package-lock.json", "{}");
    lab.claude_chat(A, &lab.project);
    let report = lab.scan();
    assert!(report.git.is_none());
    assert_eq!(report.env_files.len(), 1);
    assert_eq!(report.agents[0].sessions.len(), 1);
    assert_eq!(report.runtimes.installs.len(), 1);
    assert_eq!(codes(&report.warnings), [WarningCode::NotARepository]);
}

#[test]
fn changes_nothing_and_reveals_nothing() {
    let lab = Lab::with_repo();
    lab.pushed_remote();
    lab.write(".env", format!("KEY={ENV_SECRET}"));
    lab.write("README.md", "changed");
    lab.claude_chat(A, &lab.project);
    lab.codex_chat(B, &lab.project);
    let before = snapshot(&lab.base);
    let report = lab.scan();
    assert_eq!(snapshot(&lab.base), before);

    let text = format!("{report:?}{}", serde_json::to_string(&report).unwrap());
    for secret in [CHAT_SECRET, ENV_SECRET, "FAKE-token"] {
        assert!(!text.contains(secret), "{secret}");
    }
}

#[test]
fn everything_means_everything_that_works_elsewhere() {
    let lab = Lab::with_repo();
    lab.libraries("1");
    lab.write(".gitignore", "*\n!.gitignore\n!README.md\n");
    lab.commit("ignore");
    lab.write("data.sqlite", "rows");
    lab.write("dist/deep/app.js", "built");
    lab.write("build/.env", "A=1");
    lab.write("vendor/mine.txt", "written by hand");
    lab.write("php/vendor/composer/installed.json", "{}");
    lab.write("php/vendor/x/x.php", "x");
    fs::create_dir_all(lab.path("uploads/empty")).unwrap();
    // These are left out, and the report says so.
    lab.write("venv/pyvenv.cfg", "");
    lab.write("venv/lib/x.py", "x");
    lab.write("src/__pycache__/x.pyc", "x");
    lab.write(
        "target/CACHEDIR.TAG",
        "Signature: 8a477f597d28d172789f06886806bc55\n",
    );
    lab.write("target/debug/x", "x");
    lab.write(".claude/settings.local.json", "{}");
    lab.write("old.carryon", "x");
    lab.write("node_modules/.cache/x", "x");
    lab.write(".codex/auth.json", "{}");
    lab.init(&lab.path("other"));
    write(&lab.path("other/x"), "x");

    let options = lab.full_options().scan;
    let report = carryon_core::scan::scan(&options).unwrap();
    let paths =
        |files: &[ProjectFile]| -> Vec<String> { files.iter().map(|f| f.path.clone()).collect() };
    assert_eq!(paths(&report.env_files), ["build/.env"]);
    let included = [
        "data.sqlite",
        "dist/deep/app.js",
        "packages/own/index.js",
        "vendor/mine.txt",
    ];
    assert_eq!(paths(&report.included_files), included);
    let libraries: Vec<_> = report.libraries.iter().map(|l| l.path.as_str()).collect();
    let expected = ["node_modules", "php/vendor", "web/node_modules"];
    assert_eq!(libraries, expected);
    assert_eq!(report.empty_folders, ["uploads/empty"]);
    assert!(report.full_history);

    let all: String = report.warnings.iter().map(|w| w.message.as_str()).collect();
    for name in [
        "venv",
        "src/__pycache__",
        "target",
        ".claude/settings.local.json",
        "old.carryon",
        ".codex/auth.json",
        "other",
    ] {
        assert!(all.contains(name), "{name} is not mentioned in {all}");
    }

    // The packed names are the same as the listed ones.
    let bundle = lab.pack_with(&lab.full_options());
    let packed = bundle.files.keys();
    let hidden = [
        "pyvenv",
        "pycache",
        "CACHEDIR",
        "settings.local",
        "auth.json",
        ".cache",
        "other/",
    ];
    for name in packed {
        assert!(!hidden.iter().any(|h| name.contains(h)), "{name}");
    }
}

#[cfg(unix)]
#[test]
fn links_in_libraries_must_stay_in_the_project() {
    use std::os::unix::fs::symlink;
    let lab = Lab::with_repo();
    lab.libraries("1");
    write(&lab.base.join("secret/key"), "FAKE");
    let bad = [
        "/etc/hostname",
        "../../secret",
        "../../secret/key",
        "../.git/config",
    ];
    for (n, target) in bad.iter().enumerate() {
        symlink(target, lab.path(&format!("node_modules/bad{n}"))).unwrap();
    }
    let options = lab.full_options().scan;
    let report = carryon_core::scan::scan(&options).unwrap();
    let all: String = report.warnings.iter().map(|w| w.message.as_str()).collect();
    for n in 0..bad.len() {
        assert!(all.contains(&format!("node_modules/bad{n}")), "{all}");
    }
    let bundle = lab.pack_with(&lab.full_options());
    let links = bundle.manifest["libraries"][0]["links"].as_array().unwrap();
    let links: Vec<_> = links.iter().map(|l| l["path"].as_str().unwrap()).collect();
    assert_eq!(links, [".bin/vite", "own"]);
}
