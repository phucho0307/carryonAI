#[path = "../../core/tests/common/mod.rs"]
mod common;

use std::io::Write;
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
