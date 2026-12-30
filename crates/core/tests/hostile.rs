//! Bundles that a careful program must refuse. All of them decrypt correctly.

mod common;

use std::fs;

use carryon_core::Error;
use carryon_core::bundle::Bundle;
use carryon_core::pack::Limits;
use carryon_core::passphrase::Passphrase;
use common::{Forge, Lab, PASSPHRASE, append, encrypt};
use serde_json::{Value, json};
use tar::EntryType;

const A: &str = "aaaaaaaa-0000-4000-8000-000000000001";
const B: &str = "bbbbbbbb-0000-4000-8000-000000000002";

/// A real bundle with one of everything.
fn lab() -> (Lab, Forge) {
    let lab = Lab::with_repo();
    lab.pushed_remote();
    lab.write("README.md", "changed\n");
    lab.write("new.txt", "new");
    lab.write(".env", "A=1");
    lab.write("package-lock.json", "{}");
    lab.claude_chat(A, &lab.project);
    lab.codex_chat(B, &lab.project);
    let forge = Forge::from(&lab.pack());
    (lab, forge)
}

fn copy(forge: &Forge) -> Forge {
    Forge {
        manifest: forge.manifest.clone(),
        files: forge.files.clone(),
    }
}

/// The reason why the bundle is refused.
fn refusal(lab: &Lab) -> String {
    match lab.open() {
        Err(Error::UnsafeBundle(reason)) => reason,
        other => panic!("not refused: {other:?}"),
    }
}

fn assert_refused(lab: &Lab, forge: &Forge, expected: &str) {
    forge.save(&lab.bundle());
    let reason = refusal(lab);
    assert!(reason.contains(expected), "{reason:?} for {expected:?}");
}

#[test]
fn accepts_a_forged_but_harmless_bundle() {
    let (lab, forge) = lab();
    forge.save(&lab.bundle());
    lab.open().unwrap();
}

#[test]
fn refuses_dangerous_names() {
    let (lab, forge) = lab();
    for name in [
        "files//etc/passwd",
        "files/../../x",
        "files/a/./b",
        r"files/..\..\x",
        "files/C:/x",
        "files/x:stream",
        "files/con",
        "files/a/NUL.txt",
        "files/com1.log",
        "files/x.",
        "files/x ",
        "files/a\u{1b}[2J",
        "files/.git/hooks/post-checkout",
        "files/sub/.GIT/config",
        "files/git~1/config",
    ] {
        let mut forge = copy(&forge);
        forge.add(name, "untracked", b"x");
        assert_refused(&lab, &forge, "the file name");
    }
    for name in ["/etc/passwd", "../x", "x", "agents/x", "git/config"] {
        let mut forge = copy(&forge);
        forge.add(name, "untracked", b"x");
        forge.save(&lab.bundle());
        refusal(&lab);
    }
}

#[test]
fn refuses_repeated_and_overlapping_names() {
    let (lab, forge) = lab();
    for (name, kind, expected) in [
        ("files/new.txt", "untracked", "twice"),
        ("files/NEW.txt", "untracked", "twice"),
        ("include/new.txt", "included", "two files"),
        ("include/New.TXT", "included", "two files"),
        ("include/new.txt/x", "included", "both a file and a folder"),
    ] {
        let mut forge = copy(&forge);
        forge.add(name, kind, b"x");
        assert_refused(&lab, &forge, expected);
    }
    let mut forge = copy(&forge);
    forge.add("files/caf\u{e9}", "untracked", b"x");
    forge.add("files/cafe\u{301}", "untracked", b"x");
    assert_refused(&lab, &forge, "twice");
}

#[test]
fn refuses_links_and_devices() {
    let (lab, forge) = lab();
    for kind in [
        EntryType::Symlink,
        EntryType::Link,
        EntryType::Char,
        EntryType::Block,
        EntryType::Fifo,
        EntryType::Directory,
        EntryType::GNUSparse,
        EntryType::GNULongLink,
        EntryType::XHeader,
        EntryType::XGlobalHeader,
        EntryType::Continuous,
    ] {
        let mut manifest = copy(&forge);
        manifest.add("files/zz", "untracked", b"");
        let mut tar = tar::Builder::new(Vec::new());
        let json = serde_json::to_vec(&manifest.manifest).unwrap();
        append(&mut tar, "manifest.json", &json, EntryType::Regular);
        for (name, data) in &forge.files {
            append(&mut tar, name, data, EntryType::Regular);
        }
        append(&mut tar, "files/zz", b"", kind);
        let tar = tar.into_inner().unwrap();
        encrypt(&lab.bundle(), &zstd::encode_all(&tar[..], 0).unwrap());
        assert!(refusal(&lab).contains("not a plain file"), "{kind:?}");
    }
}

#[test]
fn refuses_contents_that_do_not_match_the_list() {
    let (lab, forge) = lab();
    let mut names = forge.files.iter();
    let new = names.position(|f| f.0 == "files/new.txt").unwrap();
    let change = |f: &dyn Fn(&mut Forge)| {
        let mut forge = copy(&forge);
        f(&mut forge);
        forge
    };
    let cases = [
        (change(&|f| f.files[new].1 = b"NEW".into()), "checksum"),
        (change(&|f| f.files[new].1.push(b'x')), "do not match"),
        (change(&|f| drop(f.files.remove(new))), "do not match"),
        (change(&|f| f.files.swap(0, 1)), "do not match"),
        (
            change(&|f| f.files.push(("x".into(), vec![]))),
            "not in its list",
        ),
    ];
    for (forge, expected) in cases {
        assert_refused(&lab, &forge, expected);
    }

    // Something in front of the manifest.
    let mut tar = tar::Builder::new(Vec::new());
    append(&mut tar, "x", b"x", EntryType::Regular);
    let tar = tar.into_inner().unwrap();
    encrypt(&lab.bundle(), &zstd::encode_all(&tar[..], 0).unwrap());
    assert!(refusal(&lab).contains("does not start"));

    // Data after the archive, inside and outside of the compressed part.
    let mut tar = forge.tar();
    tar.extend(b"hidden");
    encrypt(&lab.bundle(), &zstd::encode_all(&tar[..], 0).unwrap());
    assert!(refusal(&lab).contains("hidden"));
    let mut data = zstd::encode_all(&forge.tar()[..], 0).unwrap();
    data.extend(zstd::encode_all(&b"hidden"[..], 0).unwrap());
    encrypt(&lab.bundle(), &data);
    assert!(refusal(&lab).contains("hidden"));
}

#[test]
fn refuses_a_misleading_manifest() {
    let (lab, forge) = lab();
    let set = |pointer: &str, value: Value| {
        let mut forge = copy(&forge);
        *forge.manifest.pointer_mut(pointer).expect(pointer) = value;
        forge
    };
    let zero = "0".repeat(40);
    for (pointer, value, expected) in [
        ("/source/project_path", json!("relative"), "full path"),
        ("/git/head", json!("--help"), "commit id"),
        ("/git/head", json!("HEAD"), "commit id"),
        ("/git/head", json!(zero.to_uppercase() + "00"), "commit id"),
        ("/git/requires", json!(["-x"]), "commit id"),
        ("/git/requires", json!(["0".repeat(64)]), "mixed"),
        ("/git/branch", json!("--upload-pack=x"), "branch name"),
        ("/git/branch", json!("a/../b"), "branch name"),
        ("/git/branch", json!("HEAD"), "branch name"),
        ("/git/remote/url", json!("ext::sh -c id"), "address"),
        ("/git/remote/url", json!("file:///etc"), "address"),
        ("/git/remote/url", json!("-uhttps://x/y"), "address"),
        ("/git/remote/url", json!("http://x/y"), "address"),
        ("/git/remote/url", json!("https://me:pw@x/y"), "address"),
        (
            "/git/remote/url",
            json!("ssh://-oProxyCommand=id/x"),
            "address",
        ),
        ("/git/remote/name", json!("--config=x"), "remote"),
        ("/git/remote", json!(null), "fit together"),
        ("/git/newest", json!(["0".repeat(40)]), "fit together"),
        ("/git/newest", json!(["-x"]), "commit id"),
        (
            "/git/refs",
            json!([{"name": "refs/heads/x", "id": "0".repeat(40)}]),
            "fit together",
        ),
        (
            "/git/refs",
            json!([{"name": "refs/heads/../x", "id": "0".repeat(40)}]),
            "branch or tag",
        ),
        (
            "/git/refs",
            json!([{"name": "refs/remotes/x", "id": "0".repeat(40)}]),
            "branch or tag",
        ),
        (
            "/git/refs",
            json!([{"name": "HEAD", "id": "0".repeat(40)}]),
            "branch or tag",
        ),
        (
            "/git/refs",
            json!([{"name": "refs/heads/x", "id": "--x"}]),
            "commit id",
        ),
        ("/git/commits", json!("full"), "fit together"),
        ("/agents/0/sessions/0/id", json!("../../x"), "chat id"),
        (
            "/agents/0/sessions/0/id",
            json!(A.to_uppercase()),
            "chat id",
        ),
        ("/agents/0/sessions/0/id", json!(B), "wrong place"),
        ("/agents/0/sessions/0/folder", json!("../x"), "folder"),
        ("/agents/0/sessions/0/folder", json!("/x"), "folder"),
        ("/agents/0/sessions", json!([]), "no chat"),
        ("/agents/0/sessions/0/entries", json!([]), "wrong place"),
        (
            "/agents/0/sessions/0/entries/0",
            json!("env/.env"),
            "wrong place",
        ),
        ("/agents/1/agent", json!("claude-code"), "twice"),
        (
            "/runtimes/installs/0/command",
            json!(["sh", "-c", "id"]),
            "install",
        ),
        (
            "/runtimes/installs/0/command",
            json!(["npm", "ci", "x"]),
            "install",
        ),
        ("/runtimes/installs/0/folder", json!("../x"), "install"),
        ("/entries/0/sha256", json!("x"), "checksum"),
        ("/entries/0/kind", json!("untracked"), "wrong place"),
        ("/entries/0/kind", json!("script"), "cannot be read"),
        ("/agents/0/agent", json!("other"), "cannot be read"),
    ] {
        let forge = set(pointer, value);
        assert_refused(&lab, &forge, expected);
    }
}

#[test]
fn refuses_logins_and_misplaced_files() {
    let (lab, forge) = lab();
    let codex = format!("rollout-2026-01-02T03-04-05-{A}.jsonl");
    for (name, kind) in [
        ("files/.claude/.credentials.json", "untracked"),
        ("include/.codex/AUTH.json", "included"),
        // Env files must be called that, so the list can be trusted.
        ("env/run.sh", "env"),
        ("files/api/.env", "untracked"),
        ("include/.env.local", "included"),
        ("agents/claude-code/memory", "memory"),
        ("agents/claude-code/settings.json", "memory"),
        ("agents/claude-code/sessions/settings.json", "session"),
        (&format!("agents/codex/sessions/{codex}"), "session"),
        ("agents/codex/config.toml", "session"),
    ] {
        let mut forge = copy(&forge);
        forge.add(name, kind, b"x");
        forge.save(&lab.bundle());
        refusal(&lab);
    }
    // Chat files next to where they belong.
    for path in [
        format!("agents/claude-code/sessions/{A}/hooks/x.sh"),
        format!("agents/claude-code/sessions/{A}/x.jsonl"),
        format!("agents/claude-code/sidechains/{A}/x.jsonl"),
        format!("agents/claude-code/sidechains/{A}/a/agent-1.jsonl"),
        format!("agents/claude-code/sessions/{B}.jsonl"),
    ] {
        let mut forge = copy(&forge);
        forge.add(&path, "session", b"{}\n");
        let entries = &mut forge.manifest["agents"][0]["sessions"][0]["entries"];
        entries.as_array_mut().unwrap().push(json!(path));
        assert_refused(&lab, &forge, "wrong place");
    }
    for path in [
        format!("agents/codex/{codex}"),
        format!("agents/codex/sessions/2026/01/x/{codex}"),
        format!("agents/codex/skills/{codex}"),
        "agents/codex/sessions/2026/01/02/x.jsonl".to_owned(),
    ] {
        let mut forge = copy(&forge);
        let index = forge.files.iter().position(|f| f.0.contains("codex"));
        forge.files[index.unwrap()].0.clone_from(&path);
        forge.update_hashes();
        forge.manifest["agents"][1]["sessions"][0]["entries"] = json!([path]);
        assert_refused(&lab, &forge, "wrong place");
    }
}

#[test]
fn enforces_limits() {
    let (lab, forge) = lab();
    forge.save(&lab.bundle());
    let open = |entries, size| {
        let passphrase = Passphrase::from_user(PASSPHRASE.into()).unwrap();
        Bundle::open(&lab.bundle(), passphrase, Limits { entries, size })
    };
    assert!(matches!(
        open(2, 1 << 30),
        Err(Error::TooManyEntries { .. })
    ));
    assert!(matches!(open(100, 50), Err(Error::TooLarge { .. })));

    // Sizes that are lies do not help.
    let mut huge = copy(&forge);
    huge.manifest["entries"][0]["size"] = json!(u64::MAX);
    huge.manifest["entries"][1]["size"] = json!(u64::MAX);
    huge.save(&lab.bundle());
    assert!(matches!(lab.open(), Err(Error::TooLarge { .. })));

    // A name of 50 MB, which is tiny when compressed.
    let mut tar = tar::Builder::new(Vec::new());
    let name = "a".repeat(50_000_000);
    append(&mut tar, &name, b"", EntryType::Regular);
    let tar = tar.into_inner().unwrap();
    encrypt(&lab.bundle(), &zstd::encode_all(&tar[..], 0).unwrap());
    assert!(refusal(&lab).contains("too long"));
}

#[test]
fn reports_versions_passphrases_and_damage() {
    let (lab, forge) = lab();
    let mut newer = copy(&forge);
    newer.manifest = json!({"format_version": 3, "anything": "else"});
    newer.save(&lab.bundle());
    let error = lab.open().unwrap_err();
    assert!(matches!(
        error,
        Error::NewerFormat {
            found: 3,
            supported: 2
        }
    ));

    forge.save(&lab.bundle());
    let wrong = lab.open_with("not the passphrase");
    assert!(matches!(wrong, Err(Error::WrongPassphrase)));

    let good = fs::read(lab.bundle()).unwrap();
    for length in [good.len() - 1, good.len() / 2, good.len() - 16] {
        fs::write(lab.bundle(), &good[..length]).unwrap();
        assert!(
            matches!(lab.open(), Err(Error::DamagedBundle(_))),
            "{length}"
        );
    }
    for position in [good.len() - 5, good.len() / 2] {
        let mut bad = good.clone();
        bad[position] ^= 1;
        fs::write(lab.bundle(), bad).unwrap();
        assert!(
            matches!(lab.open(), Err(Error::DamagedBundle(_))),
            "{position}"
        );
    }
    for other in [&b""[..], b"hello", b"age-encryption.org/v1\n", &good[..60]] {
        fs::write(lab.bundle(), other).unwrap();
        assert!(matches!(lab.open(), Err(Error::NotABundle(_))));
    }
    // A key derivation that would need 1 TiB of memory.
    let text = String::from_utf8_lossy(&good[..200]).into_owned();
    let line = text.lines().nth(1).unwrap().to_owned();
    let start = "age-encryption.org/v1\n".len();
    let costly = line.strip_suffix(" 4").unwrap().to_owned() + " 30";
    let bad = [
        &good[..start],
        costly.as_bytes(),
        &good[start + line.len()..],
    ]
    .concat();
    fs::write(lab.bundle(), bad).unwrap();
    assert!(matches!(lab.open(), Err(Error::UnsafeBundle(_))));
}

#[test]
fn refuses_dangerous_libraries() {
    let lab = Lab::with_repo();
    lab.libraries("1");
    let good = Forge::from(&lab.pack_with(&lab.full_options()));
    good.save(&lab.bundle());
    lab.open().unwrap();
    let library = |path: &str, links: Value| json!({"path": path, "links": links});
    let link = |path: &str, target: &str| json!([{"path": path, "target": target}]);

    for (value, expected) in [
        (library(".claude", json!([])), "not a folder for libraries"),
        (library("src", json!([])), "not a folder for libraries"),
        (
            library("NODE_MODULES", json!([])),
            "not a folder for libraries",
        ),
        (library("../node_modules", json!([])), "folder name"),
        (library("node_modules", json!([])), "appears twice"),
        (
            library("node_modules/a/node_modules", json!([])),
            "does not belong",
        ),
        (
            library("x/node_modules", link("a", "/etc")),
            "out of the project",
        ),
        (
            library("x/node_modules", link("a", "../../../a")),
            "out of the project",
        ),
        (
            library("x/node_modules", link("a", "../../.git/hooks")),
            "out of the project",
        ),
        (
            library("x/node_modules", link("a", "b/../../../..")),
            "out of the project",
        ),
        (library("x/node_modules", link("../a", "b")), "link name"),
        (library("x/node_modules", link(".git", "b")), "link name"),
    ] {
        let mut forge = copy(&good);
        let libraries = forge.manifest["libraries"].as_array_mut().unwrap();
        libraries.push(value);
        assert_refused(&lab, &forge, expected);
    }

    // Nothing can be written through a link, or replace one.
    for path in ["vite", "vite/index.js", "VITE"] {
        let mut forge = copy(&good);
        forge.manifest["libraries"][0]["links"] = link(path, "../packages");
        forge.save(&lab.bundle());
        let reason = refusal(&lab);
        let known = ["both a file and a folder", "want to be"];
        assert!(known.iter().any(|k| reason.contains(k)), "{reason}");
    }
    // A library holds nothing that is shown as something else, and the other
    // way round.
    for (name, kind) in [
        ("include/node_modules/evil.js", "included"),
        ("env/node_modules/.env", "env"),
        ("files/node_modules/evil.js", "untracked"),
        ("libraries/evil.js", "library"),
        ("libraries/.vscode/tasks.json", "library"),
    ] {
        let mut forge = copy(&good);
        forge.add(name, kind, b"x");
        assert_refused(&lab, &forge, "does not belong");
    }
    let mut forge = copy(&good);
    let login = "libraries/node_modules/a/.credentials.json";
    forge.add(login, "library", b"x");
    assert_refused(&lab, &forge, "wrong place");
    for folder in [
        "../x",
        "/x",
        ".git/hooks",
        "node_modules",
        "node_modules/new",
        "a//b",
    ] {
        let mut forge = copy(&good);
        forge.manifest["folders"] = json!([folder]);
        forge.save(&lab.bundle());
        refusal(&lab);
    }
    // Environments are made again, so nothing in them can come from the file.
    let environment = |path: &str, python: &str, name: &str, version: &str| json!({"path": path, "python": python, "packages": [{"name": name, "version": version}]});
    let mut forge = copy(&good);
    forge.manifest["environments"] = json!([environment("api/.venv", "3.12.4", "flask", "3.0.3")]);
    forge.save(&lab.bundle());
    lab.open().unwrap();
    for bad in [
        environment("../.venv", "3.12.4", "flask", "1"),
        environment(".git/hooks", "3.12.4", "flask", "1"),
        environment("node_modules", "3.12.4", "flask", "1"),
        environment("node_modules/a", "3.12.4", "flask", "1"),
        environment("packages", "3.12.4", "flask", "1"),
        environment("packages/own/index.js", "3.12.4", "flask", "1"),
        environment("api/.venv", "3.12", "flask", "1"),
        environment("api/.venv", "3.12.4 --x", "flask", "1"),
        environment("api/.venv", "3.12.4", "--index-url", "1"),
        environment("api/.venv", "3.12.4", "a\n-r x", "1"),
        environment("api/.venv", "3.12.4", "a @ https://x", "1"),
        environment("api/.venv", "3.12.4", "a", "1 --index-url https://x"),
        json!({"path": "v", "python": "3.12.4", "packages": [], "own": ["../x"]}),
        json!({"path": "v", "python": "3.12.4", "packages": [], "own": [".git"]}),
    ] {
        let mut forge = copy(&good);
        forge.manifest["environments"] = json!([bad]);
        forge.save(&lab.bundle());
        refusal(&lab);
    }
    let twice = environment("v", "3.12.4", "a", "1");
    let inside = environment("v/w", "3.12.4", "a", "1");
    for second in [&twice, &inside] {
        let mut forge = copy(&good);
        forge.manifest["environments"] = json!([twice, second]);
        forge.save(&lab.bundle());
        refusal(&lab);
    }
    // Links count too.
    let links = (0..200_000).map(|n| json!({"path": format!("l{n}"), "target": "x"}));
    let mut forge = copy(&good);
    forge.manifest["libraries"][0]["links"] = links.collect();
    forge.save(&lab.bundle());
    assert!(matches!(lab.open(), Err(Error::TooManyEntries { .. })));
}
