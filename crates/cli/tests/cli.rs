#[path = "../../core/tests/common/mod.rs"]
mod common;

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};

use common::{Bundle, CHAT_SECRET, ENV_SECRET, Forge, Lab, PASSPHRASE};
use serde_json::json;

const A: &str = "aaaaaaaa-0000-4000-8000-000000000001";
const B: &str = "bbbbbbbb-0000-4000-8000-000000000002";

fn carryon(lab: &Lab, args: &[&str]) -> Output {
    carryon_with_input(lab, args, "")
}

fn carryon_with_input(lab: &Lab, args: &[&str], input: &str) -> Output {
    let mut child = start(lab, args);
    // The program may have ended without reading its input.
    let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
    child.wait_with_output().unwrap()
}

fn start(lab: &Lab, args: &[&str]) -> Child {
    Command::new(env!("CARGO_BIN_EXE_carryon"))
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
        .unwrap()
}

/// Starts to send, and returns the number and the address that it shows.
fn start_to_send(lab: &Lab, args: &[&str]) -> (Child, String, String) {
    let mut child = start(lab, &[&["send", "--no-browser"], args].concat());
    let mut lines = BufReader::new(child.stdout.as_mut().unwrap()).lines();
    let mut after = |text: &str| {
        lines
            .find(|l| l.as_ref().unwrap().contains(text))
            .expect("it shows a number")
            .unwrap()
    };
    after("type this number there");
    let number = after(" ").trim().to_owned();
    let address = after("receive --from");
    let address = address.rsplit(' ').next().unwrap().to_owned();
    (child, number, address)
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
        "--no-setup",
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

/// A computer with Git and nothing else for programming.
fn bare_computer(lab: &Lab, args: &[&str], folder: &Path, input: &str) -> Output {
    let path = std::env::var_os("PATH").unwrap();
    let programs = ["node", "npm", "python", "python3", "uv", "pnpm"];
    let is_bare = |dir: &PathBuf| {
        let mut files = programs
            .iter()
            .flat_map(|p| ["", ".exe", ".cmd"].map(|end| dir.join(format!("{p}{end}"))));
        !files.any(|f| f.exists())
    };
    let mut dirs: Vec<PathBuf> = std::env::split_paths(&path).filter(is_bare).collect();
    if cfg!(unix) {
        // They can be in the same folder as Git and the shell.
        let own = lab.base.join("programs");
        fs::create_dir_all(&own).unwrap();
        #[cfg(unix)]
        for name in [
            "git", "sh", "env", "uname", "dirname", "basename", "sed", "readlink", "cat",
        ] {
            let found = std::env::split_paths(&path).map(|d| d.join(name));
            if let Some(file) = found.into_iter().find(|f| f.exists()) {
                let _ = std::os::unix::fs::symlink(file, own.join(name));
            }
        }
        dirs = vec![own];
    }
    let mut child = Command::new(env!("CARGO_BIN_EXE_carryon"))
        .args(args)
        .current_dir(folder)
        .env("PATH", std::env::join_paths(dirs).unwrap())
        .env("HOME", &lab.base)
        .env("USERPROFILE", &lab.base)
        .env("APPDATA", lab.base.join("roaming"))
        .env("LOCALAPPDATA", lab.base.join("local"))
        .env("CLAUDE_CONFIG_DIR", lab.claude())
        .env("CODEX_HOME", lab.codex())
        .env("CARRYON_STATE_DIR", lab.state())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
    child.wait_with_output().unwrap()
}

/// The only test that uses the network. Run it with `cargo test -- --ignored`.
#[test]
#[ignore = "downloads real tools"]
fn really_gets_a_project_ready() {
    const PNPM_LOCK: &str = "lockfileVersion: '9.0'\n\nimporters:\n\n  .:\n    dependencies:\n      \
        is-number:\n        specifier: 7.0.0\n        version: 7.0.0\n\npackages:\n\n  \
        is-number@7.0.0:\n    resolution: {integrity: INTEGRITY}\n\nsnapshots:\n\n  \
        is-number@7.0.0: {}\n";
    const INTEGRITY: &str = "sha512-41Cifkg6e8TylSpdtTpeLVMqvSBEVzTttHvERD741+pnZ8ANv0004MRL43QKPDlK9cGvNp6NZWZUBlbGXYxxng==";
    let one = Lab::with_repo();
    let package = |manager: &str| {
        let json = json!({
            "name": "app", "version": "1.0.0", "private": true, "packageManager": manager,
            "dependencies": {"is-number": "7.0.0"},
        });
        json.to_string()
    };
    let lock = json!({
        "name": "app", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
        "packages": {
            "": {"name": "app", "version": "1.0.0", "dependencies": {"is-number": "7.0.0"}},
            "node_modules/is-number": {
                "version": "7.0.0",
                "resolved": "https://registry.npmjs.org/is-number/-/is-number-7.0.0.tgz",
                "integrity": INTEGRITY,
            },
        },
    });
    one.write("package.json", package("npm@10.9.0"));
    one.write("package-lock.json", lock.to_string());
    one.write("web/package.json", package("pnpm@10.28.0"));
    one.write(
        "web/pnpm-lock.yaml",
        PNPM_LOCK.replace("INTEGRITY", INTEGRITY),
    );
    let script = "console.log('node', process.version, require('is-number')(1))";
    one.write("index.js", script);
    one.write("web/index.js", script);
    one.write(
        "app.py",
        "import idna, sys\nprint('python', sys.version_info[:2], idna.__version__)\n",
    );
    one.write(".gitignore", "node_modules/\n.venv/\n");
    one.commit("app");
    let mut forge = Forge::from(&one.pack_with(&one.full_options()));
    forge.manifest["runtimes"]["installed"] = json!([{"runtime": "node", "version": "22.12.0"}]);
    forge.manifest["environments"] = json!([{
        "path": ".venv",
        "python": "3.12.4",
        "packages": [{"name": "idna", "version": "3.7"}, {"name": "pip", "version": "24.2"}],
    }]);

    let two = Lab::new();
    forge.save(&two.bundle());
    let args = [
        "unpack",
        "../out.carryon",
        "--to",
        "../new app",
        "--yes",
        "--passphrase-stdin",
    ];
    let out = bare_computer(&two, &args, &two.project, PASSPHRASE);
    let shown = text(&out);
    assert!(out.status.success(), "{shown}");
    assert!(shown.contains("Everything is ready"), "{shown}");

    let target = two.base.join("new app");
    for (folder, command, expected) in [
        ("", &["run", "node", "index.js"][..], "node v22.12.0 true"),
        ("web", &["run", "node", "index.js"], "node v22.12.0 true"),
        ("web", &["run", "pnpm", "--version"], "10.28.0"),
        ("", &["run", "npm", "--version"], "10."),
        ("", &["run", "python", "app.py"], "python (3, 12) 3.7"),
        ("", &["run", "pip", "--version"], "pip 24.2"),
    ] {
        let out = bare_computer(&two, command, &target.join(folder), "");
        let shown = text(&out);
        assert!(
            shown.starts_with(expected),
            "{command:?} in {folder:?}: {shown}"
        );
    }
    let out = bare_computer(&two, &["run", "node", "-e", "process.exit(7)"], &target, "");
    assert_eq!(out.status.code(), Some(7));

    let out = bare_computer(&two, &["undo", "--yes"], &two.project, "");
    assert!(out.status.success(), "{}", text(&out));
    assert!(!target.exists());
}

#[test]
fn sends_a_project_to_another_computer() {
    let (one, two) = (full_lab(), Lab::new());
    let (sender, number, address) = start_to_send(&one, &["--yes"]);
    let receive = |args: &[&str], number: &str, address: &str| {
        let usual = ["receive", "--no-browser", "--no-setup", "--from", address];
        let args = [&usual, args].concat();
        carryon_with_input(&two, &args, &format!("{number}\n"))
    };
    let wrong = receive(&["--yes"], "1234-5678", &address);
    assert_eq!(wrong.status.code(), Some(1));
    assert!(text(&wrong).contains("has 6 digits"));
    let other = if number == "111 111" {
        "222222"
    } else {
        "111111"
    };
    let wrong = receive(&["--yes"], other, &address);
    assert_eq!(wrong.status.code(), Some(1));
    assert!(text(&wrong).contains("not the number"), "{}", text(&wrong));

    // Nothing happens without an answer, and the number still works after that.
    let unsure = receive(&[], &number, &address);
    assert_eq!(unsure.status.code(), Some(1));
    assert!(text(&unsure).contains("Add --yes"), "{}", text(&unsure));
    let target = two.project.join("My app é");
    assert!(!target.exists());

    let out = receive(&["--yes"], &number.replace(' ', ""), &address);
    let shown = text(&out);
    assert!(out.status.success(), "{shown}");
    assert_no_secrets(&shown);
    for expected in [A, B, ".env", "claude --resume", "carryon undo"] {
        assert!(shown.contains(expected), "{expected} missing in:\n{shown}");
    }
    // The number is a secret, and there is no file to delete.
    let digits = number.replace(' ', "");
    assert!(!shown.contains(&number) && !shown.contains(&digits));
    assert!(!shown.contains(".carryon file"));
    let env = fs::read_to_string(target.join(".env")).unwrap();
    assert!(env.contains(ENV_SECRET));
    let sent = sender.wait_with_output().unwrap();
    assert!(sent.status.success(), "{}", text(&sent));
    assert!(text(&sent).contains("The other laptop has everything now"));

    // Again, now that everything is there.
    let (sender, number, address) = start_to_send(&one, &["--yes"]);
    let args = ["--yes", "--to", target.to_str().unwrap()];
    let again = text(&receive(&args, &number, &address));
    assert!(again.contains("nothing to change"), "{again}");
    assert!(sender.wait_with_output().unwrap().status.success());
    assert!(carryon(&two, &["undo", "--yes"]).status.success());
    assert!(!target.exists());
}

#[test]
fn does_not_send_without_an_answer() {
    let (one, two) = (full_lab(), Lab::new());
    let (sender, number, address) = start_to_send(&one, &[]);
    let args = ["receive", "--no-browser", "--yes", "--from", &address];
    let out = carryon_with_input(&two, &args, &number);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out).contains("the other computer said no"));
    let sent = sender.wait_with_output().unwrap();
    assert_eq!(sent.status.code(), Some(1));
    assert!(text(&sent).contains("Add --yes"), "{}", text(&sent));
}

#[test]
fn a_name_from_elsewhere_does_not_choose_a_hidden_folder() {
    let (one, two) = (full_lab(), Lab::new());
    let hidden = one.base.join(".ssh");
    fs::rename(&one.project, &hidden).unwrap();
    let hidden = Lab {
        project: hidden,
        ..one
    };
    let (mut sender, number, address) = start_to_send(&hidden, &["--yes"]);
    let args = ["receive", "--no-browser", "--yes", "--from", &address];
    let out = carryon_with_input(&two, &args, &number);
    assert!(text(&out).contains("with --to"), "{}", text(&out));
    assert!(!two.project.join(".ssh").exists());
    sender.kill().unwrap();
    sender.wait().unwrap();
}

#[test]
fn new_rules_for_line_endings_count_from_the_start() {
    let one = Lab::with_repo();
    one.write("web/a.txt", "1\n2\n");
    one.commit("a");
    // Not committed yet.
    one.write("web/.gitattributes", "* -text\n");
    one.pack();

    let two = Lab::new();
    two.receive(&one);
    let config = "[core]\n\tautocrlf = true\n";
    fs::write(two.base.join("gitconfig"), config).unwrap();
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
    assert_eq!(read("web/a.txt"), "1\n2\n");
    let status = two.git_in(
        &target,
        &["-c", "core.autocrlf=true", "status", "--porcelain"],
    );
    assert_eq!(status, "?? web/.gitattributes");
    let out = carryon(&two, &["undo", "--yes"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(!target.exists());
}

/// The reason for the exception in `.cargo/audit.toml`.
#[test]
#[cfg(all(target_os = "linux", debug_assertions))]
fn a_weak_library_is_not_in_the_program() {
    let names = Command::new("nm")
        .arg(env!("CARGO_BIN_EXE_carryon"))
        .output()
        .unwrap();
    let names = String::from_utf8(names.stdout).unwrap();
    let has_function_of = |library: &str| {
        names.lines().any(|name| {
            // At the end is only where the compiler keeps it. It can be from
            // another library.
            let name = name.strip_suffix(library).unwrap_or(name);
            name.contains(library)
        })
    };
    assert!(has_function_of("9opaque_ke"), "this test does not work");
    assert!(
        has_function_of("14elliptic_curve"),
        "the exception may not be needed any more"
    );
    assert!(!has_function_of("13crypto_bigint"));
}
