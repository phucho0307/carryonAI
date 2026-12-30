#[path = "../../core/tests/common/mod.rs"]
mod common;

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use common::{Bundle, CHAT_SECRET, ENV_SECRET, Lab, PASSPHRASE};

const A: &str = "aaaaaaaa-0000-4000-8000-000000000001";
const B: &str = "bbbbbbbb-0000-4000-8000-000000000002";

fn carryon(lab: &Lab, args: &[&str]) -> Output {
    carryon_with_input(lab, args, "")
}

fn carryon_with_input(lab: &Lab, args: &[&str], input: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_carryon"))
        .args(args)
        .current_dir(&lab.project)
        .env("HOME", &lab.base)
        .env("USERPROFILE", &lab.base)
        .env("CLAUDE_CONFIG_DIR", lab.claude())
        .env("CODEX_HOME", lab.codex())
        .env("CARRYON_STATE_DIR", lab.state())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", lab.base.join("gitconfig"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The program may have ended without reading its input.
    let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
    child.wait_with_output().unwrap()
}

fn text(out: &Output) -> String {
    let (stdout, stderr) = (&out.stdout, &out.stderr);
    String::from_utf8([stdout.as_slice(), stderr].concat()).unwrap()
}

/// A project with a chat of each kind, an env file, and planted secrets.
fn full_lab() -> Lab {
    let lab = Lab::with_repo();
    lab.pushed_remote();
    lab.write(".env", format!("KEY={ENV_SECRET}"));
    lab.claude_chat(A, &lab.project);
    lab.codex_chat(B, &lab.project);
    lab
}

fn assert_no_secrets(text: &str) {
    for secret in [CHAT_SECRET, ENV_SECRET, "FAKE-token"] {
        assert!(!text.contains(secret), "{secret} in:\n{text}");
    }
}

#[test]
fn scan_prints_a_summary_without_secrets() {
    let lab = full_lab();
    let out = carryon(&lab, &["scan"]);
    let text = text(&out);
    assert!(out.status.success(), "{text}");
    for expected in [A, B, ".env", "https://github.com/a/b.git", "main"] {
        assert!(text.contains(expected), "{expected} missing in:\n{text}");
    }
    assert_no_secrets(&text);
}

#[test]
fn scan_prints_json() {
    let lab = full_lab();
    let out = carryon(&lab, &["scan", ".", "--json"]);
    assert!(out.status.success());
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["agents"][0]["sessions"][0]["id"], A);
    assert_eq!(json["env_files"][0]["path"], ".env");
    assert_no_secrets(&text(&out));
}

#[test]
fn scan_reports_a_missing_folder() {
    let lab = Lab::new();
    let out = carryon(&lab, &["scan", "missing"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out).starts_with("error: could not open missing"));
}

#[test]
fn pack_generates_a_passphrase_that_opens_the_file() {
    let lab = full_lab();
    let out = carryon(&lab, &["pack", "--yes", "-o", ".."]);
    let text = text(&out);
    assert!(out.status.success(), "{text}");
    assert_no_secrets(&text);
    assert_eq!(text.matches("Passphrase:").count(), 1);
    let passphrase = text.split("Passphrase:").nth(1).unwrap();
    let passphrase = passphrase.lines().next().unwrap().trim();
    let bundle = Bundle::open(&lab.base.join("My app é.carryon"), passphrase);
    assert_eq!(bundle.below("env/"), [".env"]);
    assert_eq!(bundle.below("agents/").len(), 2);
}

#[test]
fn pack_reads_a_passphrase_without_showing_it() {
    let lab = full_lab();
    let args = ["pack", "--yes", "--passphrase-stdin", "--no-sessions"];
    let input = format!("{PASSPHRASE}\r\nignored");
    let out = carryon_with_input(&lab, &args, &input);
    let shown = text(&out);
    assert!(out.status.success(), "{shown}");
    assert_no_secrets(&shown);
    assert!(!shown.contains(PASSPHRASE));
    let path = lab.path("My app é.carryon");
    assert_eq!(Bundle::open(&path, PASSPHRASE).below("agents/").len(), 0);

    // A second run does not replace the file by accident.
    let out = carryon_with_input(&lab, &args, &input);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out).contains("--force"));
}

#[test]
fn pack_refuses_unsafe_use() {
    let lab = full_lab();
    for (args, input, expected) in [
        (&["pack"][..], "y\n", "--yes"),
        (&["pack", "--passphrase-stdin"], PASSPHRASE, "--yes"),
        (&["pack", "--yes", "--passphrase-stdin"], "short\n", "12"),
        (&["pack", "--yes", "--passphrase-stdin"], "", "12"),
        (&["pack", "--yes", "--passphrase", "x"], "", "unexpected"),
    ] {
        let out = carryon_with_input(&lab, args, input);
        assert!(!out.status.success());
        assert!(text(&out).contains(expected), "{args:?}: {}", text(&out));
    }
    assert!(!lab.path("My app é.carryon").exists());
}

#[test]
fn unpack_dry_run_shows_the_plan_without_secrets() {
    let one = full_lab();
    one.write("new.txt", "new");
    one.pack();
    let two = Lab::new();
    two.receive(&one);
    let args = [
        "unpack",
        "../out.carryon",
        "--to",
        "../new",
        "--dry-run",
        "--passphrase-stdin",
    ];
    let out = carryon_with_input(&two, &args, PASSPHRASE);
    let shown = text(&out);
    assert!(out.status.success(), "{shown}");
    assert_no_secrets(&shown);
    assert!(!shown.contains(PASSPHRASE));
    for expected in [
        A,
        B,
        ".env",
        "new.txt",
        "clone https://github.com/a/b.git",
        "Nothing was",
    ] {
        assert!(shown.contains(expected), "{expected} missing in:\n{shown}");
    }
    assert!(!two.base.join("new").exists());

    let out = carryon_with_input(&two, &args, "a wrong passphrase");
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out).contains("passphrase is wrong"));
}

#[test]
fn unpacks_with_a_clone_and_takes_it_back() {
    let one = full_lab();
    let server = one.base.join("server.git");
    let paths = [one.project.to_str().unwrap(), server.to_str().unwrap()];
    one.git_in(
        &one.base,
        &[&["clone", "-q", "--bare"][..], &paths].concat(),
    );
    one.git(&[
        "remote",
        "set-url",
        "origin",
        "ssh://git@example.invalid/a/b.git",
    ]);
    one.commit("not pushed");
    one.write("README.md", "changed\n");
    one.write("new.txt", "new");
    one.write("package-lock.json", "{}");
    one.pack();

    // Instead of a network connection, this serves the folder from above.
    let two = Lab::new();
    two.receive(&one);
    let ssh = two.base.join("fake-ssh");
    let served = server.to_str().unwrap().replace('\\', "/");
    fs::write(&ssh, format!("exec git upload-pack '{served}'\n")).unwrap();
    let ssh = ssh.to_str().unwrap().replace('\\', "/");
    let config = format!(
        "[core]\n\tsshCommand = \"sh '{ssh}'\"\n\tautocrlf = false\n[ssh]\n\tvariant = ssh\n\
         [safe]\n\tdirectory = *\n"
    );
    fs::write(two.base.join("gitconfig"), config).unwrap();

    let before = two.view(&[]);
    let args = [
        "unpack",
        "../out.carryon",
        "--to",
        "../new",
        "--yes",
        "--passphrase-stdin",
    ];
    let out = carryon_with_input(&two, &args, PASSPHRASE);
    let shown = text(&out);
    assert!(out.status.success(), "{shown}");
    assert_no_secrets(&shown);
    let claude = format!("claude --resume {A}");
    let codex = format!("codex resume {B}");
    for expected in ["Cloning", "npm ci", &claude, &codex, "carryon undo "] {
        assert!(shown.contains(expected), "{expected} missing in:\n{shown}");
    }
    let target = two.base.join("new");
    let code = |lab: &Lab, dir: &Path| {
        let git = |args: &[&str]| lab.git_in(dir, args);
        [
            git(&["status", "--porcelain=v2"]),
            git(&["diff"]),
            git(&["log", "--oneline"]),
        ]
    };
    assert_eq!(code(&one, &one.project), code(&two, &target));
    assert_eq!(
        fs::read(one.path(".env")).unwrap(),
        fs::read(target.join(".env")).unwrap()
    );

    let again = text(&carryon_with_input(&two, &args, PASSPHRASE));
    assert!(again.contains("nothing to change"), "{again}");

    // Without a terminal there is nobody to ask.
    assert_eq!(carryon(&two, &["undo"]).status.code(), Some(1));
    assert!(target.exists());
    let out = carryon(&two, &["undo", "--yes"]);
    let shown = text(&out);
    assert!(out.status.success(), "{shown}");
    assert_no_secrets(&shown);
    assert_eq!(two.view(&[]), before);
    let shown = text(&carryon(&two, &["undo", "--yes"]));
    assert!(shown.contains("nothing to undo"), "{shown}");
}

#[test]
fn a_failed_clone_changes_nothing() {
    let one = full_lab();
    one.git(&[
        "remote",
        "set-url",
        "origin",
        "ssh://git@example.invalid/a/b.git",
    ]);
    one.pack();
    let two = Lab::new();
    two.receive(&one);
    let config = "[core]\n\tsshCommand = false\n[ssh]\n\tvariant = ssh\n";
    fs::write(two.base.join("gitconfig"), config).unwrap();
    let before = two.view(&[]);
    let args = [
        "unpack",
        "../out.carryon",
        "--to",
        "../a/b",
        "--yes",
        "--passphrase-stdin",
    ];
    let out = carryon_with_input(&two, &args, PASSPHRASE);
    let shown = text(&out);
    assert_eq!(out.status.code(), Some(1), "{shown}");
    assert!(shown.contains("everything is as it was before"), "{shown}");
    assert_eq!(two.view(&[]), before);
}

#[test]
fn line_endings_follow_the_settings_of_each_computer() {
    for (first, second) in [("\r\n", "\n"), ("\n", "\r\n")] {
        let setting = |ending| if ending == "\n" { "false" } else { "true" };
        let one = Lab::with_repo();
        one.git(&["config", "core.autocrlf", setting(first)]);
        one.write("a.txt", format!("1{first}"));
        one.commit("a");
        one.write("a.txt", format!("1{first}2{first}"));
        one.git(&["add", "a.txt"]);
        one.write("a.txt", format!("1{first}2{first}3{first}"));
        one.write("new.txt", "x\r\ny\n");
        one.pack();

        let two = Lab::new();
        two.receive(&one);
        let config = format!("[core]\n\tautocrlf = {}\n", setting(second));
        fs::write(two.base.join("gitconfig"), config).unwrap();
        let before = two.view(&[]);
        let args = [
            "unpack",
            "../out.carryon",
            "--to",
            "../new",
            "--yes",
            "--passphrase-stdin",
        ];
        let out = carryon_with_input(&two, &args, PASSPHRASE);
        assert!(out.status.success(), "{}", text(&out));
        let target = two.base.join("new");
        let read = |name| fs::read_to_string(target.join(name)).unwrap();
        assert_eq!(read("a.txt"), format!("1{second}2{second}3{second}"));
        // Git does not know this file, so it is not changed.
        assert_eq!(read("new.txt"), "x\r\ny\n");
        let option = format!("core.autocrlf={}", setting(second));
        let status = two.git_in(&target, &["-c", &option, "status", "--porcelain"]);
        assert_eq!(status, "MM a.txt\n?? new.txt");

        let again = text(&carryon_with_input(&two, &args, PASSPHRASE));
        assert!(again.contains("nothing to change"), "{again}");
        let out = carryon(&two, &["undo", "--yes"]);
        assert!(out.status.success(), "{}", text(&out));
        assert_eq!(two.view(&[]), before);
    }
}

#[test]
fn packs_everything_unless_asked_for_less() {
    let lab = Lab::with_repo();
    lab.libraries("1");
    lab.write("ignored/data.db", "rows");
    let scan = |args: &[&str]| text(&carryon(&lab, &[&["scan"], args].concat()));
    let all = scan(&[]);
    assert!(all.contains("ignored/data.db"), "{all}");
    assert!(all.contains("Libraries\n  node_modules  "), "{all}");
    let light = scan(&["--light"]);
    assert!(!light.contains("data.db") && !light.contains("Libraries"));

    let pack = |args: &[&str]| {
        let usual = ["pack", "-o", "../x.carryon", "--force", "--yes"];
        let args = [&usual[..], &["--passphrase-stdin"], args].concat();
        let out = carryon_with_input(&lab, &args, PASSPHRASE);
        assert!(out.status.success(), "{}", text(&out));
        common::Bundle::open(&lab.base.join("x.carryon"), PASSPHRASE)
    };
    let everything = pack(&[]);
    assert!(!everything.below("libraries/node_modules/").is_empty());
    assert_eq!(everything.below("include/"), ["ignored/data.db"]);
    let some = pack(&["--no-libraries"]);
    assert!(some.below("libraries/").is_empty());
    assert_eq!(some.below("include/"), ["ignored/data.db"]);
    let little = pack(&["--light"]);
    assert!(little.below("libraries/").is_empty() && little.below("include/").is_empty());
}
