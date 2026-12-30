//! Moves projects between two invented computers, breaks it on purpose, and
//! takes it back.

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

use carryon_core::apply::Stage;
use carryon_core::unpack::{ChatAction, LibraryAction, LibraryPlan, UnpackOptions};
use carryon_core::warning::WarningCode;
use carryon_core::{Error, Result, undo};
use common::{Forge, Lab, make_old, write};
use serde_json::{Value, json};

const A: &str = "aaaaaaaa-0000-4000-8000-000000000001";
const B: &str = "bbbbbbbb-0000-4000-8000-000000000002";

/// Moves the bundle over, encrypted again with less work to keep this fast.
fn send(one: &Lab, two: &Lab) {
    let bundle = one.pack_with(&one.full_options());
    Forge::from(&bundle).save(&two.bundle());
}

fn apply(lab: &Lab, options: &UnpackOptions) -> Result<String> {
    let bundle = lab.open().unwrap();
    let plan = carryon_core::unpack::plan(&bundle, options)?;
    plan.apply(&bundle, &mut |_| true)
}

fn unpack(lab: &Lab, target: &Path) -> Result<String> {
    apply(lab, &lab.unpack_options(target))
}

fn take_back(lab: &Lab) -> Result<()> {
    undo::find(&lab.unpack_options(Path::new("x")).state, None)?.run()
}

/// A project with every kind of change.
fn busy_lab(pushed: bool) -> Lab {
    let lab = Lab::with_repo();
    // The same bytes on every system, whatever its Git settings are.
    lab.write(".gitattributes", "* -text\n");
    lab.write("gone.txt", "will be deleted\n");
    lab.write("old name.txt", "will be renamed\n1\n2\n3\n");
    lab.write("data.bin", [0, 1, 2, 255, 0]);
    lab.write("both.txt", "1\n");
    lab.commit("second");
    if pushed {
        lab.pushed_remote();
    }
    lab.write("src/later.txt", "not pushed\n");
    lab.commit("third");
    lab.git(&["mv", "old name.txt", "new name.txt"]);
    lab.git(&["rm", "-q", "gone.txt"]);
    lab.write("both.txt", "1\n2\n");
    lab.write("staged only.txt", "x\r\ny\r\n");
    lab.git(&["add", "both.txt", "staged only.txt"]);
    lab.write("both.txt", "1\n2\n3\n");
    lab.write("data.bin", [9, 0, 9]);
    lab.write("notes/idea ü.txt", "untracked");
    lab.write("notes/run.sh", "#!/bin/sh\n");
    lab.write(".env", "KEY=FAKE1");
    lab.write("api/.env.local", "KEY=FAKE2");
    lab.write("ignored/data.db", "rows");
    fs::create_dir_all(lab.path("uploads/new")).unwrap();
    lab.libraries("1");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let run = fs::Permissions::from_mode(0o755);
        fs::set_permissions(lab.path("notes/run.sh"), run).unwrap();
    }
    let chat = lab.claude_chat(A, &lab.project);
    let folder = chat.with_extension("");
    write(
        &folder.join("subagents/agent-1.jsonl"),
        fs::read(&chat).unwrap(),
    );
    write(&folder.join("tool-results/x.txt"), "result");
    write(&chat.with_file_name("memory/MEMORY.md"), "remember");
    make_old(&folder.join("subagents/agent-1.jsonl"));
    lab.codex_chat(B, &lab.path("api"));
    lab
}

/// The state of the code, which has to be the same on both computers.
fn code(lab: &Lab, repo: &Path) -> Vec<String> {
    [
        &["status", "--porcelain=v2", "--untracked-files=all"][..],
        &["symbolic-ref", "HEAD"],
        &["rev-parse", "HEAD"],
        &["diff", "--binary"],
        &["diff", "--binary", "--cached"],
        &["log", "--format=%H %s"],
    ]
    .iter()
    .map(|args| lab.git_in(repo, args))
    .collect()
}

/// Files of the project with their permissions, without Git's own.
fn files(lab: &Lab, repo: &Path) -> BTreeMap<String, String> {
    let start = repo.strip_prefix(&lab.base).unwrap().to_str().unwrap();
    let start = format!("{}/", start.replace('\\', "/"));
    lab.view(&[])
        .into_iter()
        .filter_map(|(name, text)| Some((name.strip_prefix(&start)?.to_owned(), text)))
        .filter(|(name, _)| !name.contains(".env") && name != "ignored/data.db")
        .collect()
}

fn assert_arrived(one: &Lab, two: &Lab, target: &Path) {
    assert_eq!(code(one, &one.project), code(two, target));
    assert_eq!(files(one, &one.project), files(two, target));
    // These can hold secrets, so only the user can read them.
    for name in [".env", "api/.env.local", "ignored/data.db"] {
        let path = target.join(name);
        assert_eq!(fs::read(&path).unwrap(), fs::read(one.path(name)).unwrap());
        #[cfg(unix)]
        assert_eq!(common::mode(&path.metadata().unwrap()), 0o600);
    }

    let chat = two.claude_folder(target).join(format!("{A}.jsonl"));
    let text = fs::read_to_string(&chat).unwrap();
    let lines: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let here = json!(target.to_str().unwrap());
    assert_eq!(lines[1]["cwd"], here);
    assert_eq!(lines[1]["sessionId"], A);
    // What was said is not changed, and neither are unknown fields.
    assert_eq!(
        lines[2]["message"]["content"][0]["text"],
        json!(one.project.to_str().unwrap())
    );
    assert_eq!(lines[2]["futureField"], json!({"n": 1.1}));
    let old = one.claude_folder(&one.project).join(format!("{A}.jsonl"));
    let modified = |path: &Path| {
        let time = path.metadata().unwrap().modified().unwrap();
        time.duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    };
    assert_eq!(modified(&old), modified(&chat));
    let folder = chat.with_extension("");
    let agent = fs::read_to_string(folder.join("subagents/agent-1.jsonl")).unwrap();
    assert_eq!(agent, text);
    assert_eq!(
        fs::read_to_string(folder.join("tool-results/x.txt")).unwrap(),
        "result"
    );
    let memory = chat.with_file_name("memory/MEMORY.md");
    assert_eq!(fs::read_to_string(memory).unwrap(), "remember");
    let name = format!("sessions/2026/01/02/rollout-2026-01-02T03-04-05-{B}.jsonl");
    let codex = fs::read_to_string(two.codex().join(name)).unwrap();
    let first: Value = serde_json::from_str(codex.lines().next().unwrap()).unwrap();
    assert_eq!(
        first["payload"]["cwd"],
        json!(target.join("api").to_str().unwrap())
    );

    #[cfg(unix)]
    for root in [two.claude(), two.codex()] {
        let prefix = format!("{}/", root.strip_prefix(&two.base).unwrap().display());
        for (name, text) in two.view(&[]) {
            if name.starts_with(&prefix) {
                let expected = if text.ends_with("folder") {
                    "700 "
                } else {
                    "600 "
                };
                assert!(text.starts_with(expected), "{name} {text}");
            }
        }
    }
}

#[test]
fn moves_everything_to_a_new_folder_and_back() {
    let one = busy_lab(false);
    one.git(&["branch", "topic", "HEAD~1"]);
    one.git(&["tag", "-a", "v1", "-m", "x", "HEAD~1"]);
    let two = Lab::new();
    send(&one, &two);
    let before = two.view(&[]);
    let target = two.base.join("some").join("new place").join("app");
    unpack(&two, &target).unwrap();
    assert_arrived(&one, &two, &target);
    let refs = |lab: &Lab, dir: &Path| lab.git_in(dir, &["for-each-ref"]);
    assert_eq!(refs(&one, &one.project), refs(&two, &target));
    // Nothing is left over, and unpacking again changes nothing.
    let after = two.view(&[&target]);
    assert!(!after.keys().any(|k| k.contains(".carryon-")), "{after:?}");
    assert!(
        two.plan(&target)
            .unwrap()
            .chats
            .iter()
            .all(|c| c.action == ChatAction::AlreadyThere)
    );

    take_back(&two).unwrap();
    assert_eq!(two.view(&[]), before);
    assert!(matches!(take_back(&two), Err(Error::NothingToUndo)));
}

#[test]
fn updates_an_existing_folder_and_takes_it_back() {
    let one = busy_lab(true);
    let two = Lab::new();
    let target = two.clone_of(&one);
    two.git_in(&target, &["reset", "-q", "--hard", "HEAD~1"]);
    write(&target.join("mine.txt"), "stays");
    send(&one, &two);
    let before = two.view(&[&target]);
    unpack(&two, &target).unwrap();
    assert_eq!(
        fs::read_to_string(target.join("mine.txt")).unwrap(),
        "stays"
    );
    fs::remove_file(target.join("mine.txt")).unwrap();
    assert_arrived(&one, &two, &target);
    write(&target.join("mine.txt"), "stays");
    take_back(&two).unwrap();
    assert_eq!(two.view(&[&target]), before);
}

#[test]
fn uses_an_empty_folder_and_a_project_without_commits() {
    let one = Lab::new();
    one.init(&one.project);
    one.write(".gitattributes", "* -text\n");
    one.write("a.txt", "1\n");
    one.git(&["add", "."]);
    one.write("a.txt", "2\n");
    one.write("b.txt", "untracked");
    let two = Lab::new();
    let target = two.base.join("empty");
    fs::create_dir(&target).unwrap();
    send(&one, &two);
    let before = two.view(&[]);
    unpack(&two, &target).unwrap();
    let status = |lab: &Lab, dir: &Path| lab.git_in(dir, &["status", "--porcelain=v2", "--branch"]);
    assert_eq!(status(&one, &one.project), status(&two, &target));
    assert_eq!(files(&one, &one.project), files(&two, &target));
    take_back(&two).unwrap();
    assert_eq!(two.view(&[]), before);
}

#[test]
fn switches_branches_and_back() {
    let one = Lab::with_repo();
    one.pushed_remote();
    let two = Lab::new();
    let target = two.clone_of(&one);
    one.git(&["checkout", "-q", "-b", "topic"]);
    one.commit("not pushed");
    let git = |args: &[&str]| two.git_in(&target, args);
    let cases: [(&[&str], &[&str]); 3] = [
        (&["checkout", "-q", "main"], &["checkout", "-q", "topic"]),
        (
            &["checkout", "-q", "--detach"],
            &["checkout", "-q", "topic"],
        ),
        (&["checkout", "-q", "main"], &["checkout", "-q", "--detach"]),
    ];
    for (theirs, ours) in cases {
        git(theirs);
        one.git(ours);
        send(&one, &two);
        let before = two.view(&[&target]);
        unpack(&two, &target).unwrap();
        assert_eq!(git(&["rev-parse", "HEAD"]), one.git(&["rev-parse", "HEAD"]));
        let head = |lab: &Lab, dir: &Path| lab.git_in(dir, &["rev-parse", "--abbrev-ref", "HEAD"]);
        assert_eq!(head(&one, &one.project), head(&two, &target));
        assert_eq!(git(&["status", "--porcelain"]), "");
        take_back(&two).unwrap();
        assert_eq!(two.view(&[&target]), before);
    }
}

#[test]
fn keeps_both_versions_of_a_chat() {
    let one = Lab::with_repo();
    one.pushed_remote();
    let two = Lab::new();
    let target = two.clone_of(&one);
    let source = one.claude_chat(A, &one.project);
    send(&one, &two);
    unpack(&two, &target).unwrap();
    let mine = two.claude_folder(&target).join(format!("{A}.jsonl"));
    let short = fs::read_to_string(&mine).unwrap();

    // The other computer went on: its messages are added.
    let more = |path: &Path, text: &str| {
        let line = format!(
            "{}\n",
            json!({"type": "user", "sessionId": A, "content": text})
        );
        write(path, fs::read_to_string(path).unwrap() + &line);
        make_old(path);
    };
    more(&source, "from one");
    send(&one, &two);
    let before = two.view(&[&target]);
    unpack(&two, &target).unwrap();
    let long = fs::read_to_string(&mine).unwrap();
    assert!(long.starts_with(&short) && long.contains("from one"));
    take_back(&two).unwrap();
    assert_eq!(two.view(&[&target]), before);
    unpack(&two, &target).unwrap();

    // This computer went on: nothing changes.
    more(&mine, "from two");
    let plan = two.plan(&target).unwrap();
    assert_eq!(plan.chats[0].action, ChatAction::KeepNewer);
    assert!(plan.is_empty());

    // Both went on: the one from the bundle gets a new id.
    more(&source, "also from one");
    send(&one, &two);
    let kept = fs::read_to_string(&mine).unwrap();
    let plan = two.plan(&target).unwrap();
    let ChatAction::AddCopy { new_id } = &plan.chats[0].action else {
        panic!("{:?}", plan.chats[0]);
    };
    unpack(&two, &target).unwrap();
    assert_eq!(fs::read_to_string(&mine).unwrap(), kept);
    let copy = fs::read_to_string(mine.with_file_name(format!("{new_id}.jsonl"))).unwrap();
    assert!(copy.contains("also from one") && !copy.contains("from two"));
    assert!(copy.contains(new_id.as_str()) && !copy.contains(A));
    let plan = two.plan(&target).unwrap();
    assert!(matches!(&plan.chats[0].action, ChatAction::HasCopy { new_id: n } if n == new_id));
    assert!(plan.is_empty());
}

#[test]
fn a_compressed_codex_chat_gets_its_new_messages() {
    let one = Lab::with_repo();
    one.pushed_remote();
    let two = Lab::new();
    let target = two.clone_of(&one);
    let source = one.codex_chat(B, &one.project);
    let mine = two.codex_chat(B, &target);
    let text = fs::read(&mine).unwrap();
    fs::remove_file(&mine).unwrap();
    let archived = two
        .codex()
        .join("archived_sessions")
        .join(mine.file_name().unwrap());
    let small = archived.with_extension("jsonl.zst");
    write(&small, zstd::encode_all(&text[..], 0).unwrap());
    write(
        &source,
        fs::read_to_string(&source).unwrap() + "{\"type\":\"new\"}\n",
    );
    send(&one, &two);
    let before = two.view(&[&target]);
    unpack(&two, &target).unwrap();
    assert!(!small.exists() && !mine.exists());
    assert!(
        fs::read_to_string(&archived)
            .unwrap()
            .ends_with("{\"type\":\"new\"}\n")
    );
    take_back(&two).unwrap();
    assert_eq!(two.view(&[&target]), before);
}

#[test]
fn replaces_env_files_only_when_asked() {
    let one = Lab::with_repo();
    one.pushed_remote();
    one.write(".env", "KEY=FAKE1");
    let two = Lab::new();
    let target = two.clone_of(&one);
    write(&target.join(".env"), "KEY=FAKE2");
    send(&one, &two);
    let before = two.view(&[&target]);
    assert!(two.plan(&target).unwrap().is_empty());
    let mut options = two.unpack_options(&target);
    options.replace = true;
    apply(&two, &options).unwrap();
    assert_eq!(
        fs::read_to_string(target.join(".env")).unwrap(),
        "KEY=FAKE1"
    );
    take_back(&two).unwrap();
    assert_eq!(two.view(&[&target]), before);
}

#[test]
fn a_file_that_left_git_is_kept_as_an_env_file() {
    let one = Lab::with_repo();
    one.write("api/.env", "KEY=FAKE1");
    one.git(&["add", "-f", "api/.env"]);
    one.commit("env by mistake");
    one.pushed_remote();
    let two = Lab::new();
    let target = two.clone_of(&one);
    one.git(&["rm", "-q", "--cached", "api/.env"]);
    one.commit("env removed");
    for contents in ["KEY=FAKE1", "KEY=FAKE3"] {
        one.write("api/.env", contents);
        send(&one, &two);
        let before = two.view(&[&target]);
        unpack(&two, &target).unwrap();
        assert_eq!(
            fs::read_to_string(target.join("api/.env")).unwrap(),
            contents
        );
        assert_eq!(two.git_in(&target, &["status", "--porcelain"]), "");
        take_back(&two).unwrap();
        assert_eq!(two.view(&[&target]), before);
    }
}

/// Runs `check` for a new and for an existing target at the same time, with a
/// function that makes a new second computer.
fn for_both_targets(check: impl Fn(&dyn Fn() -> (Lab, PathBuf)) + Sync) {
    let one = busy_lab(true);
    let mut options = one.full_options();
    let full = Forge::from(&one.pack_with(&options));
    options.scan.full_history = false;
    let forge = Forge::from(&one.pack_with(&options));
    let existing = || {
        let two = Lab::new();
        let target = two.clone_of(&one);
        two.git_in(&target, &["reset", "-q", "--hard", "HEAD~1"]);
        // An older version of the chat, and other env values.
        let chat = one.claude_folder(&one.project).join(format!("{A}.jsonl"));
        let mine = two.claude_folder(&target).join(format!("{A}.jsonl"));
        let first = fs::read_to_string(chat).unwrap();
        write(&mine, first.lines().next().unwrap().to_owned() + "\n");
        write(&target.join(".env"), "KEY=FAKE9");
        write(&target.join("node_modules/vite/index.js"), "old");
        write(&target.join("node_modules/old/index.js"), "old");
        forge.save(&two.bundle());
        (two, target)
    };
    let new = || {
        let two = Lab::new();
        let target = two.base.join("some/new");
        // The history comes from the bundle, because tests have no network.
        full.save(&two.bundle());
        (two, target)
    };
    std::thread::scope(|scope| {
        scope.spawn(|| check(&existing));
        scope.spawn(|| check(&new));
    });
}

/// Runs an unpack, and calls `at` before step `n`.
fn interrupt(lab: &Lab, target: &Path, n: usize, at: &dyn Fn() -> bool) -> Result<String> {
    let mut options = lab.unpack_options(target);
    options.replace = true;
    let bundle = lab.open().unwrap();
    let plan = carryon_core::unpack::plan(&bundle, &options).unwrap();
    let mut step = 0;
    plan.apply(&bundle, &mut |_: Stage| {
        step += 1;
        step != n || at()
    })
}

fn repos(target: &Path) -> Vec<&Path> {
    if target.join(".git").exists() {
        vec![target]
    } else {
        Vec::new()
    }
}

#[test]
fn a_failure_at_any_step_changes_nothing() {
    for_both_targets(|make| {
        let (two, target) = make();
        let before = two.view(&repos(&target));
        let mut steps = 0;
        for n in 1.. {
            let result = interrupt(&two, &target, n, &|| false);
            if result.is_ok() {
                break;
            }
            assert!(
                matches!(result, Err(Error::Cancelled)),
                "step {n}: {result:?}"
            );
            assert_eq!(two.view(&repos(&target)), before, "step {n}");
            steps = n;
        }
        assert!(steps > 5, "{steps}");
        take_back(&two).unwrap();
        assert_eq!(two.view(&repos(&target)), before);
    });
}

#[test]
fn a_crash_at_any_step_can_be_taken_back() {
    for_both_targets(|make| {
        let (two, target) = make();
        let before = two.view(&repos(&target));
        for n in 1.. {
            // A panic skips the cleanup, like a crash does.
            let crash = || {
                interrupt(&two, &target, n, &|| {
                    std::panic::resume_unwind(Box::new("crash"))
                })
            };
            if catch_unwind(AssertUnwindSafe(crash)).is_ok() {
                break;
            }
            match undo::find(&two.unpack_options(&target).state, None) {
                Ok(undo) => {
                    assert!(undo.interrupted);
                    drop(undo);
                    let again = two.plan(&target);
                    assert!(matches!(again, Err(Error::Interrupted)), "{again:?}");
                    take_back(&two).unwrap();
                }
                // It had not changed anything yet.
                Err(Error::NothingToUndo) => {}
                Err(e) => panic!("step {n}: {e}"),
            }
            assert_eq!(two.view(&repos(&target)), before, "step {n}");
        }
    });
}

#[test]
fn a_crash_while_git_updates_files_can_be_taken_back() {
    let one = busy_lab(true);
    let two = Lab::new();
    let target = two.clone_of(&one);
    two.git_in(&target, &["reset", "-q", "--hard", "HEAD~1"]);
    send(&one, &two);
    let before = two.view(&[&target]);
    // Preparing twice, and then the first change, which is the code.
    let crash = || {
        interrupt(&two, &target, 3, &|| {
            std::panic::resume_unwind(Box::new("crash"))
        })
    };
    assert!(catch_unwind(AssertUnwindSafe(crash)).is_err());
    assert_eq!(two.view(&[&target]), before);
    // Some files are changed, new, or deleted already, and others are not.
    for name in ["both.txt", "src/later.txt", "new name.txt"] {
        write(&target.join(name), fs::read(one.path(name)).unwrap());
    }
    fs::remove_file(target.join("gone.txt")).unwrap();
    fs::remove_file(target.join("data.bin")).unwrap();
    // A file that is neither old nor new could be the work of a person.
    write(&target.join("staged only.txt"), "half");
    let refused = take_back(&two).unwrap_err();
    assert!(
        refused.to_string().ends_with(": staged only.txt"),
        "{refused}"
    );
    fs::remove_file(target.join("staged only.txt")).unwrap();
    take_back(&two).unwrap();
    assert_eq!(two.view(&[&target]), before);
}

#[test]
fn undo_refuses_to_lose_later_work() {
    for_both_targets(|make| {
        let (two, target) = make();
        interrupt(&two, &target, 0, &|| true).unwrap();
        let git = |args: &[&str]| two.git_in(&target, args);
        let refused = |what: &str| {
            let before = two.view(&[&target]);
            let error = take_back(&two).unwrap_err();
            let Error::EditedSince(list) = &error else {
                panic!("{what}: {error:?}");
            };
            assert!(list.contains(what), "{what} missing in {list}");
            assert_eq!(two.view(&[&target]), before);
        };
        let chat = two.claude_folder(&target).join(format!("{A}.jsonl"));
        for (path, name) in [
            (target.join("README.md"), "README.md"),
            (target.join("both.txt"), "both.txt"),
            (target.join("notes/run.sh"), "run.sh"),
            (target.join(".env"), ".env"),
            (chat, A),
        ] {
            let old = fs::read(&path).unwrap();
            write(&path, "edited");
            refused(name);
            write(&path, old);
        }
        write(&target.join("README.md"), "edited");
        git(&["add", "README.md"]);
        refused("staged");
        git(&["reset", "-q", "README.md"]);
        git(&["checkout", "-q", "README.md"]);
        git(&["commit", "-q", "-m", "more"]);
        refused("commits");
        git(&["reset", "-q", "--soft", "HEAD~1"]);
        take_back(&two).unwrap();
    });
}

#[test]
fn undo_keeps_a_new_project_that_has_new_files() {
    let one = Lab::with_repo();
    let two = Lab::new();
    let target = two.base.join("new");
    send(&one, &two);
    unpack(&two, &target).unwrap();
    let git = |args: &[&str]| two.git_in(&target, args);
    let refused = || {
        let result = take_back(&two);
        assert!(matches!(result, Err(Error::EditedSince(_))), "{result:?}");
    };
    for name in ["work.txt", "ignored/work.txt", ".git/hooks/pre-commit"] {
        write(&target.join(name), "x");
        refused();
        fs::remove_file(target.join(name)).unwrap();
    }
    git(&["branch", "mine"]);
    refused();
    git(&["branch", "-q", "-D", "mine"]);
    write(&target.join("README.md"), "x");
    git(&["stash", "-q"]);
    refused();
    git(&["stash", "drop", "-q"]);
    git(&["config", "user.name", "x"]);
    refused();
    git(&["config", "--unset", "user.name"]);
    let config = fs::read_to_string(target.join(".git/config")).unwrap();
    write(&target.join(".git/config"), config.replace("[user]\n", ""));
    // Installed packages can be installed again.
    write(&target.join("node_modules/a/index.js"), "x");
    take_back(&two).unwrap();
    assert!(!target.exists());
}

#[test]
fn stops_when_the_target_changes_after_the_plan() {
    for_both_targets(|make| {
        let (two, target) = make();
        let bundle = two.open().unwrap();
        let mut options = two.unpack_options(&target);
        options.replace = true;
        let plan = carryon_core::unpack::plan(&bundle, &options).unwrap();
        write(&target.join(".env"), "KEY=FAKE8");
        let before = two.view(&repos(&target));
        let result = plan.apply(&bundle, &mut |_| true);
        assert!(result.is_err());
        assert_eq!(two.view(&repos(&target)), before);
    });
}

#[test]
fn refuses_code_that_does_not_fit() {
    let one = Lab::with_repo();
    one.pushed_remote();
    let two = Lab::new();
    let target = two.clone_of(&one);
    one.commit("not pushed");
    one.write("folder/new.txt", "in git\n");
    one.commit("not pushed either");
    let forge = Forge::from(&one.pack());
    let before = two.view(&[&target]);
    let refused = |change: &dyn Fn(&mut Forge)| {
        let mut forge = Forge {
            manifest: forge.manifest.clone(),
            files: forge.files.clone(),
        };
        change(&mut forge);
        forge.save(&two.bundle());
        let result = unpack(&two, &target);
        let expected = matches!(
            result,
            Err(Error::UnsafeBundle(_) | Error::GitFailed { .. } | Error::TargetNotClean(_))
        );
        assert!(expected, "{result:?}");
        assert_eq!(two.view(&[&target]), before);
    };
    let base = one.git(&["rev-parse", "HEAD~1"]);
    refused(&|f| {
        f.manifest["git"]["head"] = json!(base);
        f.manifest["git"]["newest"] = json!([base]);
    });
    refused(&|f| {
        f.files[0].1 = b"not a bundle".into();
        f.update_hashes();
    });
    // The same name in Git and outside of it, or a file where a folder is.
    for name in [
        "folder/new.txt",
        "FOLDER/New.txt",
        "folder/new.txt/x",
        "folder",
    ] {
        refused(&|f| f.add(&format!("files/{name}"), "untracked", b"x"));
    }
    for name in [
        "../x",
        ".git/hooks/pre-commit",
        "a/../../x",
        "/tmp/x",
        ".GIT/config",
    ] {
        let patch = format!(
            "diff --git a/{name} b/{name}\nnew file mode 100755\n--- /dev/null\n+++ b/{name}\n\
             @@ -0,0 +1 @@\n+x\n"
        );
        refused(&|f| f.add("git/staged.patch", "staged-patch", patch.as_bytes()));
    }
    // A link in Git, and a file that would be written through it.
    let link = "diff --git a/link b/link\nnew file mode 120000\n--- /dev/null\n+++ b/link\n\
                @@ -0,0 +1 @@\n+..\n\\ No newline at end of file\n";
    refused(&|f| {
        f.add("git/staged.patch", "staged-patch", link.as_bytes());
        f.add("files/link/x", "untracked", b"x");
    });
    assert!(!two.base.join("x").exists());

    // New tracked files never replace files that are only here.
    write(&target.join("folder/new.txt"), "mine");
    let mine = two.view(&[&target]);
    forge.save(&two.bundle());
    for ignored in [false, true] {
        if ignored {
            write(&target.join(".git/info/exclude"), "folder\n");
        }
        assert!(matches!(
            unpack(&two, &target),
            Err(Error::TargetNotClean(_))
        ));
        assert_eq!(
            fs::read_to_string(target.join("folder/new.txt")).unwrap(),
            "mine"
        );
    }
    assert_eq!(mine.keys().count(), two.view(&[&target]).keys().count());
}

/// Replaces the last commit of a project by one with these contents.
fn commit_tree(lab: &Lab, tree: &str) {
    let commit = lab.git(&["commit-tree", tree, "-p", "HEAD", "-m", "x"]);
    lab.git(&["update-ref", "HEAD", &commit]);
    lab.git(&["read-tree", "HEAD~1"]);
}

#[test]
fn refuses_small_bundles_that_become_huge() {
    // 10 folders in 10 folders, and so on: ten billion files.
    let one = Lab::with_repo();
    one.pushed_remote();
    let two = Lab::new();
    let target = two.clone_of(&one);
    let mut tree = one.git(&["rev-parse", "HEAD^{tree}"]);
    let list = one.base.join("list");
    for _ in 0..10 {
        let lines: String = (0..10)
            .map(|n| format!("040000 tree {tree}\td{n}\n"))
            .collect();
        write(&list, lines);
        let input = fs::File::open(&list).unwrap();
        let made = std::process::Command::new("git")
            .args(["mktree"])
            .current_dir(&one.project)
            .stdin(input)
            .output()
            .unwrap();
        tree = String::from_utf8(made.stdout).unwrap().trim().to_owned();
    }
    // The packing side would never finish listing this, so it is put together
    // by hand.
    one.commit("small");
    let mut forge = Forge::from(&one.pack());
    commit_tree(&one, &tree);
    let head = one.git(&["rev-parse", "HEAD"]);
    let file = one.base.join("x.bundle");
    let base = "refs/remotes/origin/main";
    let args = [
        "bundle",
        "create",
        "-q",
        file.to_str().unwrap(),
        "HEAD",
        "main",
        "--not",
        base,
    ];
    one.git(&args);
    let newest = one.git(&["rev-list", "HEAD", "--not", base]);
    forge.manifest["git"]["head"] = json!(head);
    forge.manifest["git"]["newest"] = json!(newest.lines().collect::<Vec<_>>());
    forge.files[0].1 = fs::read(file).unwrap();
    assert!(forge.files[0].1.len() < 10_000);
    forge.update_hashes();
    forge.save(&two.bundle());
    let before = two.view(&[&target]);
    let result = unpack(&two, &target);
    assert!(
        matches!(result, Err(Error::TooManyEntries { .. })),
        "{result:?}"
    );
    assert_eq!(two.view(&[&target]), before);

    // One large file that compresses well, as a commit and as a change.
    for committed in [true, false] {
        let one = Lab::with_repo();
        one.write("large", vec![0; 3_000_000]);
        one.git(&["add", "large"]);
        if committed {
            one.commit("large");
        }
        send(&one, &two);
        let limits = carryon_core::pack::Limits {
            entries: 100,
            size: 1_000_000,
        };
        let passphrase = common::PASSPHRASE.to_owned();
        let passphrase = carryon_core::passphrase::Passphrase::from_user(passphrase).unwrap();
        let bundle = carryon_core::bundle::Bundle::open(&two.bundle(), passphrase, limits).unwrap();
        let options = two.unpack_options(&two.base.join("new"));
        let plan = carryon_core::unpack::plan(&bundle, &options).unwrap();
        let result = plan.apply(&bundle, &mut |_| true);
        assert!(matches!(result, Err(Error::TooLarge { .. })), "{result:?}");
        assert_eq!(two.view(&[&target]), before);
    }
}

/// The same numbers every time for the same start.
struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % limit
    }

    fn pick<T: Clone>(&mut self, from: &[T]) -> T {
        from[self.below(from.len())].clone()
    }
}

const BAD_NAMES: &[&str] = &[
    "../outside",
    "/outside",
    "a/../../outside",
    ".git/config",
    ".git/hooks/post-checkout",
    ".GIT/config",
    "C:/outside",
    "",
    "README.md",
    "src/main.txt/x",
    ".claude/settings.local.json",
];

/// The places of all values in some JSON.
fn places(value: &Value, at: &str, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => map
            .iter()
            .for_each(|(key, v)| places(v, &format!("{at}/{key}"), out)),
        Value::Array(list) => list
            .iter()
            .enumerate()
            .for_each(|(n, v)| places(v, &format!("{at}/{n}"), out)),
        _ => {}
    }
    out.push(at.to_owned());
}

/// Damages the contents or the description of a bundle.
fn damage(forge: &mut Forge, random: &mut Random) {
    let index = random.below(forge.files.len());
    let other = random.pick(&forge.files);
    let (name, data) = &mut forge.files[index];
    match random.below(10) {
        0 => *name = random.pick(BAD_NAMES).to_owned(),
        1 => {
            let folder = name.split('/').next().unwrap().to_owned();
            *name = format!("{folder}/{}", random.pick(BAD_NAMES));
        }
        2 => *data = other.1,
        3 => data.truncate(random.below(data.len() + 1)),
        4 | 5 if !data.is_empty() => {
            let at = random.below(data.len());
            data[at] = random.pick(b"\0\n/ \"{}-+@09\xff");
        }
        6 | 7 => {
            // Names in patches and paths in chats.
            let text = String::from_utf8_lossy(data).into_owned();
            let old = ["both.txt", "new name.txt", "data.bin", "100644", "cwd", A];
            let new = random.pick(&[BAD_NAMES, &["120000", "160000", "040000"]].concat());
            let old = random.pick(&old);
            if text.contains(old) {
                *data = text.replace(old, new).into_bytes();
            }
        }
        _ => {}
    }
    forge.update_hashes();
    if random.below(2) == 0 {
        let mut all = Vec::new();
        places(&forge.manifest, "", &mut all);
        let from = forge.manifest.pointer(&random.pick(&all)).unwrap().clone();
        let numbers = [
            json!(null),
            json!(0),
            json!(-1),
            json!(u64::MAX),
            json!([]),
            from,
        ];
        let value = match random.below(2) {
            0 => json!(random.pick(BAD_NAMES)),
            _ => random.pick(&numbers),
        };
        *forge.manifest.pointer_mut(&random.pick(&all)).unwrap() = value;
    }
}

/// Set `CARRYON_ROUNDS` to try more.
#[test]
fn survives_random_damage() {
    let rounds = std::env::var("CARRYON_ROUNDS").map_or(60, |n| n.parse().unwrap());
    let one = busy_lab(false);
    let good = Forge::from(&one.pack_with(&one.full_options()));
    std::thread::scope(|scope| {
        for thread in 0..4 {
            let good = &good;
            scope.spawn(move || {
                let mut results = [0; 3];
                let mut two = Lab::new();
                let before = two.view(&[]);
                for round in (thread..rounds).step_by(4) {
                    let mut random = Random(0x9e37_79b9_7f4a_7c15 ^ (round as u64 + 1));
                    let mut forge = Forge {
                        manifest: good.manifest.clone(),
                        files: good.files.clone(),
                    };
                    damage(&mut forge, &mut random);
                    forge.save(&two.bundle());
                    let target = two.base.join("new");
                    let Ok(bundle) = two.open() else {
                        results[0] += 1;
                        assert_eq!(two.view(&[]), before, "round {round}");
                        continue;
                    };
                    let mut options = two.unpack_options(&target);
                    options.replace = true;
                    let done = carryon_core::unpack::plan(&bundle, &options)
                        .and_then(|plan| plan.apply(&bundle, &mut |_| true));
                    if done.is_err() {
                        results[1] += 1;
                        assert_eq!(two.view(&[]), before, "round {round}");
                        continue;
                    }
                    results[2] += 1;
                    for name in two.view(&[]).keys().filter(|n| !before.contains_key(*n)) {
                        let inside = ["new", "claude", "codex"].iter().any(|f| {
                            name.strip_prefix(f)
                                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
                        });
                        assert!(inside, "round {round}: {name}");
                    }
                    assert!(!target.join(".git/hooks/post-checkout").exists());
                    take_back(&two).unwrap_or_else(|e| panic!("round {round}: {e}"));
                    assert_eq!(two.view(&[]), before, "round {round}");
                    two = Lab::new();
                }
                println!(
                    "refused {}, failed {}, done {}",
                    results[0], results[1], results[2]
                );
            });
        }
    });
}

#[test]
fn keeps_three_private_backups() {
    let one = Lab::with_repo();
    one.pushed_remote();
    let two = Lab::new();
    let target = two.clone_of(&one);
    let mut options = two.unpack_options(&target);
    options.replace = true;
    for n in 0..5 {
        one.write(".env", format!("KEY=FAKE{n}"));
        send(&one, &two);
        apply(&two, &options).unwrap();
    }
    let unpacks: Vec<_> = fs::read_dir(two.state().join("unpacks")).unwrap().collect();
    assert_eq!(unpacks.len(), 3);
    #[cfg(unix)]
    {
        let mut pending = vec![two.state()];
        while let Some(dir) = pending.pop() {
            assert_eq!(common::mode(&dir.metadata().unwrap()), 0o700, "{dir:?}");
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                let metadata = path.metadata().unwrap();
                if metadata.is_dir() {
                    pending.push(path);
                } else if !path.ends_with("lock") {
                    assert_eq!(common::mode(&metadata), 0o600, "{path:?}");
                }
            }
        }
    }
    // Back to the values from before the first of the three.
    for _ in 0..3 {
        take_back(&two).unwrap();
    }
    assert_eq!(
        fs::read_to_string(target.join(".env")).unwrap(),
        "KEY=FAKE1"
    );
    assert!(matches!(take_back(&two), Err(Error::NothingToUndo)));
}

#[test]
fn a_second_move_replaces_old_libraries() {
    let one = Lab::with_repo();
    // The same bytes on every system, whatever its Git settings are.
    one.write(".gitattributes", "* -text\n");
    one.commit("attributes");
    one.libraries("1");
    let two = Lab::new();
    let target = two.base.join("app");
    send(&one, &two);
    unpack(&two, &target).unwrap();
    let modules = |lab: &Lab, project: &Path| -> BTreeMap<String, String> {
        let files = files(lab, project).into_iter();
        files.filter(|(n, _)| n.contains("node_modules")).collect()
    };
    assert_eq!(modules(&one, &one.project), modules(&two, &target));
    let first = two.view(&[&target]);

    // Another version, and a cache that was made here.
    fs::remove_dir_all(one.path("node_modules")).unwrap();
    one.libraries("2");
    write(&target.join("node_modules/.cache/x"), "cache");
    let cached = two.view(&[&target]);
    send(&one, &two);
    let plan = two.plan(&target).unwrap();
    let actions: Vec<_> = plan
        .libraries
        .iter()
        .map(|l| (&*l.path, l.action))
        .collect();
    let expected = [
        ("node_modules", LibraryAction::Replace),
        ("web/node_modules", LibraryAction::AlreadyThere),
    ];
    assert_eq!(actions, expected);
    unpack(&two, &target).unwrap();
    assert_eq!(modules(&one, &one.project), modules(&two, &target));
    assert!(two.plan(&target).unwrap().is_empty());

    take_back(&two).unwrap();
    assert_eq!(two.view(&[&target]), cached);
    assert!(!target.join(".git/carryon").exists());
    fs::remove_dir_all(target.join("node_modules/.cache")).unwrap();
    assert_eq!(two.view(&[&target]), first);

    // Old packages do not pile up.
    for n in 3..9 {
        one.write("node_modules/vite/index.js", format!("{n}"));
        send(&one, &two);
        unpack(&two, &target).unwrap();
    }
    let kept = fs::read_dir(target.join(".git/carryon")).unwrap().count();
    assert_eq!(kept, 3);
    assert_eq!(
        two.git_in(&target, &["status", "--porcelain"]),
        "?? packages/"
    );
}

#[test]
fn libraries_for_another_system_are_left_out() {
    let one = Lab::with_repo();
    one.libraries("1");
    one.write("package-lock.json", "{}");
    let mut forge = Forge::from(&one.pack_with(&one.full_options()));
    let two = Lab::new();
    let target = two.base.join("app");
    forge.save(&two.bundle());
    let plan = two.plan(&target).unwrap();
    // Nothing to install, because the packages come along.
    assert!(plan.installs.is_empty());

    for (field, value) in [("os", "plan9"), ("arch", "z80")] {
        let old = forge.manifest["source"][field].take();
        forge.manifest["source"][field] = json!(value);
        forge.save(&two.bundle());
        let plan = two.plan(&target).unwrap();
        let wrong = |l: &LibraryPlan| l.action == LibraryAction::WrongSystem;
        assert!(plan.libraries.iter().all(wrong));
        assert_eq!(plan.installs[0].command, ["npm", "ci"]);
        let warnings = common::codes(&plan.warnings);
        assert!(warnings.contains(&WarningCode::LibrarySkipped));
        unpack(&two, &target).unwrap();
        assert!(!target.join("node_modules").exists());
        take_back(&two).unwrap();
        forge.manifest["source"][field] = old;
    }
}

#[test]
fn only_one_command_runs_at_a_time() {
    let one = Lab::with_repo();
    let two = Lab::new();
    send(&one, &two);
    let target = two.base.join("new");
    unpack(&two, &target).unwrap();
    let state = two.unpack_options(&target).state;
    let held = undo::find(&state, None).unwrap();
    assert!(matches!(undo::find(&state, None), Err(Error::Busy)));
    assert!(matches!(
        unpack(&two, &two.base.join("other")),
        Err(Error::Busy)
    ));
    drop(held);
    assert!(matches!(
        undo::find(&state, Some("x")),
        Err(Error::UnknownUnpack(_))
    ));
    take_back(&two).unwrap();
}

#[test]
fn brings_only_chats_and_env_files_without_code() {
    let one = busy_lab(true);
    let two = Lab::new();
    let target = two.clone_of(&one);
    write(&target.join("README.md"), "mine\n");
    send(&one, &two);
    let status = |two: &Lab| two.git_in(&target, &["status", "--porcelain=v2", "--branch"]);
    let before = status(&two);
    let mut options = two.unpack_options(&target);
    options.code = false;
    apply(&two, &options).unwrap();
    assert_eq!(status(&two), before);
    assert!(target.join(".env").exists() && !target.join("notes").exists());
    assert!(
        two.claude_folder(&target)
            .join(format!("{A}.jsonl"))
            .exists()
    );
}
