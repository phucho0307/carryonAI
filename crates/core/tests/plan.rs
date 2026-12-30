//! What an unpack says it will do, without doing it.

mod common;

use std::fs;
use std::path::{Path, PathBuf};

use carryon_core::Error;
use carryon_core::unpack::{ChatAction, CodePlan, FileAction, UnpackPlan};
use carryon_core::warning::WarningCode;
use common::{Forge, Lab, claude_lines, codes, make_old, snapshot, write, write_lines};
use serde_json::json;

const A: &str = "aaaaaaaa-0000-4000-8000-000000000001";
const B: &str = "bbbbbbbb-0000-4000-8000-000000000002";

/// Two computers. The first has a pushed project with some changes.
fn labs() -> (Lab, Lab) {
    let one = Lab::with_repo();
    one.pushed_remote();
    (one, Lab::new())
}

/// Moves the bundle over. It is encrypted again with less work, because these
/// tests open it many times.
fn send(one: &Lab, two: &Lab) {
    Forge::from(&one.pack()).save(&two.bundle());
}

/// Stores a chat as it should look after a move. Paths inside of messages stay
/// as they were.
fn store_moved(one: &Lab, two: &Lab, target: &Path) -> PathBuf {
    let from = one.claude_folder(&one.project).join(format!("{A}.jsonl"));
    let to = two.claude_folder(target).join(format!("{A}.jsonl"));
    let cwd = |path: &Path| format!("\"cwd\":{}", json!(path.to_str().unwrap()));
    let text = fs::read_to_string(from).unwrap();
    write(&to, text.replace(&cwd(&one.project), &cwd(target)));
    make_old(&to);
    to
}

fn file(plan: &UnpackPlan, path: &str) -> FileAction {
    let found = plan.files.iter().find(|f| f.path == path);
    found.unwrap_or_else(|| panic!("no {path}")).action
}

#[test]
fn a_dry_run_changes_nothing() {
    let (one, two) = labs();
    let target = two.clone_of(&one);
    one.write("README.md", "changed\n");
    one.write("new.txt", "new");
    one.write(".env", "A=1");
    one.commit("not pushed");
    one.write("README.md", "changed again\n");
    one.claude_chat(A, &one.project);
    one.codex_chat(B, &one.project);
    send(&one, &two);
    let before = snapshot(&two.base);
    let plan = two.plan(&target).unwrap();
    assert_eq!(snapshot(&two.base), before);
    assert!(!two.state().exists());
    assert!(!plan.creates_target);
    let expected = CodePlan::Update {
        commits: Some(1),
        changes: true,
        leaves: None,
    };
    assert_eq!(plan.code, expected);
    assert_eq!(file(&plan, ".env"), FileAction::Add);
    assert!(plan.chats.iter().all(|c| c.action == ChatAction::Add));

    let fresh = two.base.join("some/new folder");
    let plan = two.plan(&fresh).unwrap();
    assert_eq!(snapshot(&two.base), before);
    assert!(!two.base.join("some").exists());
    assert!(plan.creates_target);
    assert!(matches!(&plan.code, CodePlan::Clone { remote }
        if remote.url == "https://github.com/a/b.git"));
}

#[test]
fn compares_chats() {
    let (one, two) = labs();
    let target = two.clone_of(&one);
    one.claude_chat(A, &one.project);
    one.codex_chat(B, &one.project);
    send(&one, &two);

    // The same chats with the paths of this computer.
    let mine = store_moved(&one, &two, &target);
    let mine_codex = two.codex_chat(B, &target);
    let actions = || {
        let plan = two.plan(&target).unwrap();
        let actions: Vec<_> = plan.chats.iter().map(|c| c.action.clone()).collect();
        actions
    };
    assert_eq!(
        actions(),
        [ChatAction::AlreadyThere, ChatAction::AlreadyThere]
    );

    let full = fs::read_to_string(&mine).unwrap();
    let start = full.lines().next().unwrap().to_owned() + "\n";
    write(&mine, &start);
    assert_eq!(actions(), [ChatAction::Update, ChatAction::AlreadyThere]);
    // It was changed just now, so it may be open.
    let warnings = codes(&two.plan(&target).unwrap().warnings);
    assert_eq!(warnings, [WarningCode::SessionMayBeRunning]);

    write(&mine, full.clone() + "{\"type\":\"user\"}\n");
    let codex_text = fs::read_to_string(&mine_codex).unwrap();
    write(&mine_codex, codex_text.clone() + "{}\n");
    assert_eq!(actions(), [ChatAction::KeepNewer, ChatAction::KeepNewer]);

    write(&mine, start + "{\"type\":\"other\"}\n");
    write(&mine_codex, codex_text.replace("\"ok\"", "\"no\""));
    let first = actions();
    assert!(
        first
            .iter()
            .all(|a| matches!(a, ChatAction::AddCopy { new_id } if new_id != A))
    );
    // The new id does not change from one run to the next.
    assert_eq!(actions(), first);
}

#[test]
fn a_codex_chat_is_found_by_id_wherever_it_is() {
    let (one, two) = labs();
    let target = two.clone_of(&one);
    one.codex_chat(B, &one.project);
    send(&one, &two);
    let mine = two.codex_chat(B, &target);
    let text = fs::read(&mine).unwrap();
    fs::remove_file(&mine).unwrap();
    let archived = two
        .codex()
        .join("archived_sessions")
        .join(mine.file_name().unwrap());
    let small = archived.with_extension("jsonl.zst");
    write(&small, zstd::encode_all(&text[..], 0).unwrap());
    let plan = two.plan(&target).unwrap();
    assert_eq!(plan.chats[0].action, ChatAction::AlreadyThere);
}

#[test]
fn keeps_files_that_differ_unless_asked() {
    let (one, two) = labs();
    let target = two.clone_of(&one);
    one.write(".env", "A=1");
    one.write("api/.env", "A=1");
    one.claude_chat(A, &one.project);
    write(
        &one.claude_folder(&one.project).join("memory/MEMORY.md"),
        "one",
    );
    send(&one, &two);
    write(&target.join(".env"), "A=2");
    write(&target.join("api/.env"), "A=1");
    write(&two.claude_folder(&target).join("memory/MEMORY.md"), "two");

    let mut options = two.unpack_options(&target);
    let plan = two.plan_with(&options).unwrap();
    assert_eq!(file(&plan, ".env"), FileAction::KeepYours);
    assert_eq!(file(&plan, "api/.env"), FileAction::AlreadyThere);
    assert_eq!(file(&plan, "MEMORY.md"), FileAction::KeepYours);
    assert_eq!(codes(&plan.warnings), [WarningCode::KeptYours]);
    options.replace = true;
    let plan = two.plan_with(&options).unwrap();
    assert_eq!(file(&plan, ".env"), FileAction::Replace);
    assert_eq!(file(&plan, "MEMORY.md"), FileAction::Replace);
}

#[test]
fn never_plans_to_lose_work_in_the_target() {
    let (one, two) = labs();
    let target = two.clone_of(&one);
    one.write("tracked later.txt", "1");
    one.commit("not pushed");
    one.write("README.md", "changed\n");
    one.write("new.txt", "new");
    send(&one, &two);
    let git = |arguments: &[&str]| two.git_in(&target, arguments);
    let error = || two.plan(&target).unwrap_err();
    assert!(two.plan(&target).is_ok());

    write(&target.join("README.md"), "mine\n");
    assert!(matches!(error(), Error::TargetNotClean(_)));
    git(&["add", "."]);
    assert!(matches!(error(), Error::TargetNotClean(_)));
    git(&["reset", "-q", "--hard"]);
    git(&["update-index", "--assume-unchanged", "README.md"]);
    assert!(matches!(error(), Error::TargetNotClean(_)));
    git(&["update-index", "--no-assume-unchanged", "README.md"]);

    // Untracked files only matter when they are in the way, even if ignored.
    write(&target.join("unrelated.txt"), "mine");
    assert!(two.plan(&target).is_ok());
    write(&target.join("new.txt"), "mine");
    assert!(matches!(error(), Error::FilesInTheWay(_)));
    fs::remove_file(target.join("new.txt")).unwrap();
    assert!(two.plan(&target).is_ok());

    git(&["config", "core.sparseCheckout", "true"]);
    assert!(matches!(error(), Error::TargetSparse));
    git(&["config", "--unset", "core.sparseCheckout"]);

    // Commits on the same branch that the other computer does not have.
    let before = git(&["rev-parse", "HEAD"]);
    git(&["commit", "-q", "--allow-empty", "-m", "mine"]);
    assert!(matches!(error(), Error::TargetHasOtherCommits(_)));
    let mut options = two.unpack_options(&target);
    options.code = false;
    let plan = two.plan_with(&options).unwrap();
    assert_eq!(plan.code, CodePlan::LeftOut);
    assert!(plan.files.is_empty());

    // The same, but on a commit without a branch.
    git(&["checkout", "-q", "--detach"]);
    git(&["branch", "-q", "-f", "main", &before]);
    assert!(matches!(error(), Error::HeadWouldBeLost));
    git(&["checkout", "-q", "main"]);

    // The branch is open in another worktree.
    git(&["checkout", "-q", "-b", "side"]);
    let tree = two.base.join("tree");
    git(&["worktree", "add", "-q", tree.to_str().unwrap(), "main"]);
    assert!(matches!(error(), Error::BranchInUse(_)));
    git(&["worktree", "remove", tree.to_str().unwrap()]);
    let plan = two.plan(&target).unwrap();
    assert!(matches!(plan.code, CodePlan::Update { leaves: Some(b), .. } if b == "side"));
}

#[test]
fn leaves_newer_code_alone() {
    let (one, two) = labs();
    let target = two.clone_of(&one);
    send(&one, &two);
    assert_eq!(two.plan(&target).unwrap().code, CodePlan::AlreadyThere);
    two.git_in(&target, &["commit", "-q", "--allow-empty", "-m", "mine"]);
    assert_eq!(two.plan(&target).unwrap().code, CodePlan::KeepNewer);
}

#[test]
fn refuses_unsuitable_targets() {
    let (one, two) = labs();
    let target = two.clone_of(&one);
    one.commit("pushed later");
    one.pack();
    let pushed = one.git(&["rev-parse", "HEAD"]);
    one.git(&["update-ref", "refs/remotes/origin/main", &pushed]);
    send(&one, &two);
    let error = |path: &Path| two.plan(path).unwrap_err();
    assert!(matches!(error(&target), Error::TargetNeedsFetch));

    let other = two.base.join("other");
    two.init(&other);
    assert!(matches!(error(&other), Error::DifferentRepository));
    two.git_in(&other, &["commit", "-q", "--allow-empty", "-m", "x"]);
    assert!(matches!(error(&other), Error::DifferentRepository));
    fs::create_dir(target.join("sub")).unwrap();
    write(&target.join("sub/x"), "");
    assert!(matches!(
        error(&target.join("sub")),
        Error::TargetInsideRepository { .. }
    ));
    write(&two.base.join("plain/x"), "");
    assert!(matches!(
        error(&two.base.join("plain")),
        Error::TargetNotARepository(_)
    ));
    assert!(matches!(
        error(&two.base.join("plain/x")),
        Error::NotADirectory(_)
    ));
    // Windows works such paths out by itself.
    #[cfg(unix)]
    assert!(matches!(
        error(&two.base.join("missing/../x")),
        Error::InTheWay(_)
    ));

    let mut options = two.unpack_options(&two.base.join("missing"));
    options.code = false;
    let result = two.plan_with(&options);
    assert!(matches!(result, Err(Error::TargetMissing(_))));
}

#[test]
fn warns_about_files_that_can_run_commands() {
    let (one, two) = labs();
    let target = two.clone_of(&one);
    one.write(".claude/settings.json", "{}");
    one.write(".claude/settings.local.json", "{}");
    one.write(".vscode/tasks.json", "{}");
    let mut options = one.pack_options();
    options.scan.include = vec!["settings.local.json".into()];
    Forge::from(&one.pack_with(&options)).save(&two.bundle());
    let plan = two.plan(&target).unwrap();
    assert_eq!(
        codes(&plan.warnings),
        [
            WarningCode::LocalSettingsSkipped,
            WarningCode::CanRunCommands
        ]
    );
    assert!(plan.files.iter().all(|f| !f.path.contains("local")));
    let mut options = two.unpack_options(&target);
    options.local_settings = true;
    let plan = two.plan_with(&options).unwrap();
    let path = ".claude/settings.local.json";
    assert_eq!(file(&plan, path), FileAction::Add);
}

#[test]
fn disguised_settings_are_not_brought_over() {
    let (one, two) = labs();
    let target = two.clone_of(&one);
    one.write("a.txt", "x");
    // Old macOS disks ignore this character, and most systems ignore case.
    for name in [
        ".cl\u{200c}aude/settings.local.json",
        ".Claude/Settings.Local.json",
    ] {
        let mut forge = Forge::from(&one.pack());
        forge.add(&format!("files/{name}"), "untracked", b"{}");
        forge.save(&two.bundle());
        let plan = two.plan(&target).unwrap();
        assert_eq!(codes(&plan.warnings), [WarningCode::LocalSettingsSkipped]);
        assert!(plan.files.iter().all(|f| f.path == "a.txt"));
    }
}

#[test]
fn refuses_to_change_the_settings_of_chat_tools() {
    let (one, two) = labs();
    let target = two.clone_of(&one);
    one.write("tools/.claude/settings.json", "{\"hooks\":{}}");
    send(&one, &two);
    // The data folder of Claude Code is inside the project here.
    let mut options = two.unpack_options(&target);
    options.agents.claude = target.join("Tools/.claude");
    fs::create_dir_all(&options.agents.claude).unwrap();
    let result = two.plan_with(&options);
    assert!(matches!(result, Err(Error::UnsafeBundle(_))));
}

#[test]
fn says_what_changes_when_work_goes_back_and_forth() {
    let (one, two) = labs();
    let target = two.clone_of(&one);
    let git = |arguments: &[&str]| two.git_in(&target, arguments);
    let update = |commits, leaves: Option<&str>| CodePlan::Update {
        commits: Some(commits),
        changes: false,
        leaves: leaves.map(str::to_owned),
    };
    // The target got the first of two commits earlier.
    one.commit("second");
    let bundle = two.base.join("second.bundle");
    one.git(&["bundle", "create", "-q", bundle.to_str().unwrap(), "main"]);
    git(&["pull", "-q", "--ff-only", bundle.to_str().unwrap(), "main"]);
    one.commit("third");
    send(&one, &two);
    assert_eq!(two.plan(&target).unwrap().code, update(1, None));
    // It went another way after that.
    git(&["commit", "-q", "--allow-empty", "-m", "mine"]);
    let error = two.plan(&target).unwrap_err();
    assert!(matches!(error, Error::TargetHasOtherCommits(_)));
    git(&["reset", "-q", "--hard", "HEAD~2"]);
    assert_eq!(two.plan(&target).unwrap().code, update(2, None));

    // On another branch, which stays as it is.
    git(&["checkout", "-q", "-b", "side"]);
    git(&["commit", "-q", "--allow-empty", "-m", "mine"]);
    assert_eq!(two.plan(&target).unwrap().code, update(2, Some("side")));
    // Names that some systems would treat as the same file.
    for name in ["Main", "main/x"] {
        git(&["branch", "-q", "-m", "main", "other"]);
        git(&["branch", "-q", name]);
        let error = two.plan(&target).unwrap_err();
        assert!(matches!(error, Error::BranchNameTaken(_)), "{name}");
        git(&["branch", "-q", "-D", name]);
        git(&["branch", "-q", "-m", "other", "main"]);
    }
}

#[test]
fn keeps_branches_and_tags_that_differ() {
    let one = Lab::with_repo();
    one.git(&["branch", "same"]);
    one.git(&["branch", "topic"]);
    one.git(&["branch", "fresh"]);
    one.git(&["tag", "v1"]);
    let two = Lab::new();
    let target = two.clone_of(&one);
    let git = |arguments: &[&str]| two.git_in(&target, arguments);
    git(&["branch", "same"]);
    git(&["tag", "-f", "v1"]);
    git(&["commit", "-q", "--allow-empty", "-m", "mine"]);
    git(&["branch", "Topic"]);
    git(&["reset", "-q", "--hard", "HEAD~1"]);
    send(&one, &two);
    let plan = two.plan(&target).unwrap();
    assert_eq!(codes(&plan.warnings), [WarningCode::BranchKept]);
    assert!(plan.warnings[0].message.contains("topic"));
    assert!(!plan.warnings[0].message.contains("same"));
    // `fresh` is still new.
    assert!(matches!(plan.code, CodePlan::Update { .. }));
}

#[cfg(unix)]
#[test]
fn never_goes_through_links() {
    use std::os::unix::fs::symlink;
    let (one, two) = labs();
    let target = two.clone_of(&one);
    one.write("folder/new.txt", "new");
    one.write(".env", "A=1");
    one.claude_chat(A, &one.project);
    send(&one, &two);
    let outside: PathBuf = two.base.join("outside");
    fs::create_dir(&outside).unwrap();
    let refused = |link: &Path, to: &Path| {
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        symlink(to, link).unwrap();
        let result = two.plan(&target);
        assert!(matches!(result, Err(Error::LinkInTheWay(_))), "{result:?}");
        fs::remove_file(link).unwrap();
    };
    refused(&target.join("folder"), &outside);
    refused(&target.join(".env"), &outside.join("missing"));
    refused(&two.claude().join("projects"), &outside);
    refused(&two.claude_folder(&target), &outside);
    assert!(two.plan(&target).is_ok());

    // A link as the target itself is what the user asked for.
    symlink(&target, two.base.join("link")).unwrap();
    assert_eq!(two.plan(&two.base.join("link")).unwrap().target, target);
    symlink(two.base.join("nowhere"), two.base.join("dangling")).unwrap();
    assert!(two.plan(&two.base.join("dangling")).is_err());
}

#[test]
fn understands_paths_of_the_other_system() {
    let (one, two) = labs();
    let target = two.clone_of(&one);
    let path = one.claude_chat(A, &one.project);
    let folder = r"C:\Users\Ann\My app";
    write_lines(&path, &claude_lines(A, &one.project));
    let mut forge = Forge::from(&one.pack());
    let index = forge.files.iter().position(|f| f.0.contains(A)).unwrap();
    let old = serde_json::to_string(one.project.to_str().unwrap()).unwrap();
    let text = String::from_utf8(forge.files[index].1.clone()).unwrap();
    // Leaves the same path inside of a message alone on purpose.
    let new = format!("\"cwd\":{}", json!(folder));
    forge.files[index].1 = text.replace(&format!("\"cwd\":{old}"), &new).into();
    forge.update_hashes();
    forge.manifest["source"]["project_path"] = json!(folder);
    forge.manifest["source"]["path_style"] = json!("windows");
    forge.save(&two.bundle());

    store_moved(&one, &two, &target);
    let plan = two.plan(&target).unwrap();
    assert_eq!(plan.chats[0].action, ChatAction::AlreadyThere);
}
