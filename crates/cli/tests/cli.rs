#[path = "../../core/tests/common/mod.rs"]
mod common;

use std::process::{Command, Output};

use common::{CHAT_SECRET, ENV_SECRET, Lab};

const A: &str = "aaaaaaaa-0000-4000-8000-000000000001";
const B: &str = "bbbbbbbb-0000-4000-8000-000000000002";

fn carryon(lab: &Lab, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_carryon"))
        .args(args)
        .current_dir(&lab.project)
        .env("HOME", &lab.base)
        .env("USERPROFILE", &lab.base)
        .env("CLAUDE_CONFIG_DIR", lab.claude())
        .env("CODEX_HOME", lab.codex())
        .output()
        .unwrap()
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
