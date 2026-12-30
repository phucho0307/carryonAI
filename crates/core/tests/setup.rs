//! Gets projects ready on a computer that lacks everything. Nothing is really
//! downloaded: the tools are small scripts, served from memory.
#![cfg(unix)]

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use carryon_core::setup::{self, Action, Failure, Host, SetupPlan, Work};
use carryon_core::tools::Tool;
use carryon_core::{Error, Result, undo};
use common::{Forge, Lab, write};
use serde_json::json;

/// No real computer has this version, so it is always downloaded.
const NODE: &str = "999.1.2";

/// Makes the folders that the real one would make.
const NPM: &str = r#"#!/bin/sh
echo "npm $* in $(basename "$PWD") with $(node --version)" >> "$LOG"
case "$*" in
install*) # npm install --prefix FOLDER ... NAME@VERSION
    mkdir -p "$3/node_modules/.bin"
    printf '#!/bin/sh\necho 9.9.9\n' > "$3/node_modules/.bin/pnpm"
    chmod +x "$3/node_modules/.bin/pnpm"
    exit 0;;
esac
[ -e fail ] && { mkdir -p node_modules/half; exit 1; }
[ -e node_modules ] && { echo "old packages are in the way" >> "$LOG"; exit 1; }
mkdir -p node_modules/fresh packages/a/node_modules/b generated
cat package-lock.json > node_modules/fresh/lock
echo x > packages/a/node_modules/b/x
echo made > generated/x.js
git config core.hooksPath .husky
"#;

const UV: &str = r#"#!/bin/sh
echo "uv $* in $(basename "$PWD")" >> "$LOG"
case "$1" in
venv) for last; do :; done
    mkdir -p "$last/bin"
    echo "version = 3.12.9" > "$last/pyvenv.cfg"
    printf '#!/bin/sh\necho "python of $VIRTUAL_ENV"\n' > "$last/bin/python"
    chmod +x "$last/bin/python";;
pip) for last; do
        case "$last" in *.txt) [ -e "$last" ] && cat "$last" >> "$LOG";; esac
     done
     [ -e fail-same ] && case "$*" in *--no-deps*) exit 1;; esac;;
esac
exit 0
"#;

#[derive(Default)]
struct Fake {
    log: PathBuf,
    files: BTreeMap<String, Vec<u8>>,
    started: Vec<String>,
    downloads: Vec<String>,
}

fn node_file() -> String {
    let os = if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    };
    let arch = if cfg!(target_arch = "x86_64") {
        "x64"
    } else {
        "arm64"
    };
    format!("node-v{NODE}-{os}-{arch}")
}

impl Fake {
    fn new(lab: &Lab) -> Self {
        let name = node_file();
        let mut tar = tar::Builder::new(Vec::new());
        for (program, text) in [
            ("node", format!("#!/bin/sh\necho v{NODE}\n")),
            ("npm", NPM.to_owned()),
        ] {
            let mut header = tar::Header::new_gnu();
            header.set_mode(0o755);
            header.set_size(text.len() as u64);
            let path = format!("{name}/bin/{program}");
            tar.append_data(&mut header, path, text.as_bytes()).unwrap();
        }
        let mut data = Vec::new();
        let mut gz = flate2::GzBuilder::new().write(&mut data, flate2::Compression::fast());
        io::copy(&mut &tar.into_inner().unwrap()[..], &mut gz).unwrap();
        gz.finish().unwrap();
        let base = format!("https://nodejs.org/dist/v{NODE}");
        let sums = format!(
            "0000  other.txt\n{}  {name}.tar.gz\n",
            common::sha2_hex(&data)
        );
        let files = [
            (format!("{base}/SHASUMS256.txt"), sums.into_bytes()),
            (format!("{base}/{name}.tar.gz"), data),
        ];
        Self {
            log: lab.base.join("log"),
            files: files.into(),
            ..Self::default()
        }
    }

    fn log(&self) -> String {
        fs::read_to_string(&self.log).unwrap_or_default()
    }
}

impl Host for Fake {
    fn starts(&mut self, action: &Action<'_>) {
        self.started.push(match action {
            Action::Get(tool) => tool.name().to_owned(),
            Action::Install(step) => step.creates.clone(),
        });
    }

    fn run(&mut self, command: &mut Command) -> io::Result<bool> {
        Ok(command.env("LOG", &self.log).status()?.success())
    }

    fn download(&mut self, url: &str) -> Result<Box<dyn Read>> {
        self.downloads.push(url.to_owned());
        let file = self.files.get(url).cloned().ok_or(Error::Download {
            url: url.to_owned(),
            reason: "it is not in this test",
        })?;
        Ok(Box::new(io::Cursor::new(file)))
    }
}

/// `uv` has a fixed checksum, so this puts it in place as if it was downloaded.
fn give_uv(lab: &Lab) {
    let folder = lab.state().join("tools/uv-0.14.0");
    write(&folder.join("uv"), UV);
    write(&folder.join(".complete"), "");
    fs::set_permissions(folder.join("uv"), fs::Permissions::from_mode(0o755)).unwrap();
}

/// A project that was installed with a version of Node.js that is not here.
fn node_project() -> (Lab, Forge) {
    let one = Lab::with_repo();
    one.write(".gitignore", "node_modules/\ngenerated/\n");
    one.write("package.json", "{}");
    one.write("package-lock.json", "lock 1");
    one.commit("node");
    let mut forge = Forge::from(&one.pack_with(&one.full_options()));
    forge.manifest["runtimes"]["installed"] = json!([{"runtime": "node", "version": NODE}]);
    (one, forge)
}

fn plan(lab: &Lab, target: &Path) -> SetupPlan {
    lab.plan(target).unwrap().setup.unwrap()
}

/// Unpacks, and does everything that is needed after it.
fn move_in(lab: &Lab, target: &Path, host: &mut Fake) -> Vec<Failure> {
    let options = lab.unpack_options(target);
    let bundle = lab.open().unwrap();
    let plan = carryon_core::unpack::plan(&bundle, &options).unwrap();
    if !plan.is_empty() {
        plan.apply(&bundle, &mut |_| true).unwrap();
    }
    plan.setup.unwrap().run(&options.state, host).unwrap()
}

fn take_back(lab: &Lab) -> Result<()> {
    undo::find(&lab.unpack_options(Path::new("x")).state, None)?.run()
}

fn output(lab: &Lab, folder: &Path, program: &str) -> String {
    let state = lab.unpack_options(folder).state;
    let mut command = setup::command(&state, folder, program).unwrap();
    let out = command.current_dir(folder).arg("--version").output();
    String::from_utf8(out.unwrap().stdout)
        .unwrap()
        .trim()
        .to_owned()
}

#[test]
fn gets_the_same_node_and_installs_with_it() {
    let (_one, forge) = node_project();
    let two = Lab::new();
    forge.save(&two.bundle());
    let target = two.base.join("app");
    let found = plan(&two, &target);
    let version = NODE.to_owned();
    assert_eq!(found.tools, [Tool::Node { version }]);
    assert_eq!(found.steps.len(), 1);
    assert!(found.needs_run());

    let mut host = Fake::new(&two);
    let failures = move_in(&two, &target, &mut host);
    assert!(failures.is_empty(), "{failures:?}");
    assert_eq!(host.started, ["Node.js", "node_modules"]);
    assert_eq!(host.log(), format!("npm ci in app with v{NODE}\n"));
    let installed = target.join("node_modules/fresh/lock");
    assert_eq!(fs::read_to_string(installed).unwrap(), "lock 1");
    // From every folder of the project, but not elsewhere.
    assert_eq!(
        output(&two, &target.join("packages/a"), "node"),
        format!("v{NODE}")
    );
    assert_ne!(output(&two, &two.base, "git"), "");

    // Nothing is left to do.
    assert!(plan(&two, &target).is_empty());
    let state = two.unpack_options(&target).state;
    assert!(setup::unfinished(&state, &target).unwrap().is_empty());
    assert!(matches!(
        setup::unfinished(&state, &two.base),
        Err(Error::NoSetup)
    ));

    // What the packages changed is no work of the user.
    take_back(&two).unwrap();
    assert!(!target.exists());
    assert!(matches!(
        setup::unfinished(&state, &two.base),
        Err(Error::NoSetup)
    ));
}

#[test]
fn undo_still_protects_work_after_installing() {
    let (_one, forge) = node_project();
    let two = Lab::new();
    forge.save(&two.bundle());
    let target = two.base.join("app");
    move_in(&two, &target, &mut Fake::new(&two));
    for (name, text) in [("mine.txt", "work"), ("generated/x.js", "changed")] {
        let before = fs::read(target.join(name)).ok();
        write(&target.join(name), text);
        let error = take_back(&two).unwrap_err();
        assert!(
            matches!(&error, Error::EditedSince(l) if l.contains(name)),
            "{error:?}"
        );
        match before {
            Some(before) => write(&target.join(name), before),
            None => fs::remove_file(target.join(name)).unwrap(),
        }
    }
    take_back(&two).unwrap();
}

#[test]
fn replaces_old_packages_and_brings_them_back() {
    let (one, mut forge) = node_project();
    let two = Lab::new();
    let target = two.clone_of(&one);
    write(&target.join("node_modules/old/x"), "old");
    write(&target.join("packages/a/node_modules/old/x"), "old");
    two.git_in(&target, &["config", "core.autocrlf", "false"]);
    let before = two.view(&[&target]);
    one.write("package-lock.json", "lock 2");
    one.commit("update");
    let installed = forge.manifest["runtimes"]["installed"].take();
    forge = Forge::from(&one.pack_with(&one.full_options()));
    forge.manifest["runtimes"]["installed"] = installed;
    forge.save(&two.bundle());

    let mut host = Fake::new(&two);
    let failures = move_in(&two, &target, &mut host);
    assert!(failures.is_empty(), "{failures:?} {}", host.log());
    assert!(target.join("node_modules/fresh").exists());
    assert!(target.join("packages/a/node_modules/b").exists());
    assert!(!target.join("node_modules/old").exists());
    assert!(!target.join("packages/a/node_modules/old").exists());

    take_back(&two).unwrap();
    fs::remove_file(&host.log).unwrap();
    // A generated file that Git ignores may stay.
    fs::remove_dir_all(target.join("generated")).unwrap();
    assert_eq!(two.view(&[&target]), before);
    assert!(!target.join(".git/carryon").exists());
}

#[test]
fn a_failure_keeps_the_project_and_can_be_repeated() {
    let (one, _) = node_project();
    one.write("fail", "");
    one.commit("fail");
    let mut forge = Forge::from(&one.pack_with(&one.full_options()));
    forge.manifest["runtimes"]["installed"] = json!([{"runtime": "node", "version": NODE}]);
    let two = Lab::new();
    forge.save(&two.bundle());
    let target = two.base.join("app");
    let state = two.unpack_options(&target).state;

    // Offline at first.
    let mut host = Fake::new(&two);
    let files = std::mem::take(&mut host.files);
    let failures = move_in(&two, &target, &mut host);
    let failed: Vec<_> = failures.iter().map(|f| f.what.as_str()).collect();
    assert_eq!(failed[0], "Node.js");
    assert!(matches!(failures[0].reason, Error::Download { .. }));
    assert!(target.join("README.md").exists());
    assert!(!two.state().join(format!("tools/node-{NODE}")).exists());

    // Then the packages fail.
    host.files = files;
    let again = setup::unfinished(&state, &target).unwrap();
    assert_eq!(again.tools.len(), 1);
    let failures = again.run(&state, &mut host).unwrap();
    assert!(matches!(failures[0].reason, Error::ProgramFailed(_)));
    assert!(target.join("node_modules/half").exists());

    fs::remove_file(target.join("fail")).unwrap();
    let again = setup::unfinished(&state, &target).unwrap();
    assert!(again.tools.is_empty());
    let failures = again.run(&state, &mut host).unwrap();
    assert!(failures.is_empty(), "{failures:?} {}", host.log());
    assert!(!target.join("node_modules/half").exists());
    write(&target.join("fail"), "");
    take_back(&two).unwrap();
    assert!(!target.exists());
}

#[test]
fn refuses_downloads_with_other_contents() {
    let (_one, forge) = node_project();
    let two = Lab::new();
    forge.save(&two.bundle());
    let target = two.base.join("app");
    let mut host = Fake::new(&two);
    for (name, data) in &mut host.files {
        if name.ends_with(".tar.gz") {
            data.push(0);
        }
    }
    let failures = move_in(&two, &target, &mut host);
    let reason = failures[0].reason.to_string();
    assert!(reason.contains("not the expected ones"), "{reason}");
    // Nothing of it is left, and nothing was run.
    let tools: Vec<_> = fs::read_dir(two.state().join("tools")).unwrap().collect();
    assert!(tools.is_empty(), "{tools:?}");
    assert!(!host.log().contains(NODE));
}

#[test]
fn gets_the_package_manager_that_the_project_names() {
    let (one, _) = node_project();
    fs::remove_file(one.path("package-lock.json")).unwrap();
    one.write("pnpm-lock.yaml", "lock");
    one.write(
        "package.json",
        r#"{"packageManager": "pnpm@999.8.7+sha512.00"}"#,
    );
    one.commit("pnpm");
    let mut forge = Forge::from(&one.pack_with(&one.full_options()));
    let manager = json!([{"name": "pnpm", "version": "999.8.7"}]);
    assert_eq!(forge.manifest["runtimes"]["managers"], manager);
    forge.manifest["runtimes"]["installed"] = json!([{"runtime": "node", "version": NODE}]);
    let two = Lab::new();
    forge.save(&two.bundle());
    let target = two.base.join("app");
    let mut host = Fake::new(&two);
    let failures = move_in(&two, &target, &mut host);
    assert!(failures.is_empty(), "{failures:?} {}", host.log());
    assert_eq!(host.started, ["Node.js", "pnpm", "node_modules"]);
    assert!(host.log().contains("--ignore-scripts pnpm@999.8.7"));
    assert_eq!(output(&two, &target, "pnpm"), "9.9.9");
}

/// An environment as Python makes it.
fn environment(lab: &Lab, path: &str, packages: &[(&str, &str)]) {
    lab.write(
        &format!("{path}/pyvenv.cfg"),
        "home = /usr/bin\nversion = 3.12.4\n",
    );
    let place = format!("{path}/lib/python3.12/site-packages");
    for (name, version) in packages {
        let text = format!("Metadata-Version: 2.1\nName: {name}\nVersion: {version}\n\nName: no\n");
        lab.write(
            &format!("{place}/{name}-{version}.dist-info/METADATA"),
            text,
        );
    }
}

fn python_project() -> (Lab, String) {
    let one = Lab::with_repo();
    one.write(".gitignore", ".venv/\n");
    one.write("api/requirements.txt", "flask\n");
    one.write("api/lib/pyproject.toml", "[project]\nname = 'ours'\n");
    one.commit("python");
    let packages = [
        ("flask", "3.0.3"),
        ("ours", "0.1"),
        ("private", "1"),
        ("torch", "2.5+cu121"),
    ];
    environment(&one, "api/.venv", &packages);
    let place = "api/.venv/lib/python3.12/site-packages".to_owned();
    let own = one.path("api/lib").to_str().unwrap().replace(' ', "%20");
    let own = json!({"url": format!("file://{own}"), "dir_info": {"editable": true}});
    one.write(
        &format!("{place}/ours-0.1.dist-info/direct_url.json"),
        own.to_string(),
    );
    let git = json!({"url": "https://me:FAKE-token@example.com/private", "vcs_info": {}});
    one.write(
        &format!("{place}/private-1.dist-info/direct_url.json"),
        git.to_string(),
    );
    (one, place)
}

#[test]
fn installs_the_very_same_python_packages() {
    let (one, place) = python_project();
    let bundle = one.pack_with(&one.full_options());
    let expected = json!([{
        "path": "api/.venv",
        "python": "3.12.4",
        "packages": [{"name": "flask", "version": "3.0.3"}],
        "own": ["api/lib"],
        "others": ["private", "torch"],
    }]);
    assert_eq!(bundle.manifest["environments"], expected);
    assert!(!bundle.manifest.to_string().contains("FAKE-token"));
    assert!(!bundle.names.iter().any(|n| n.contains(".venv")));

    // Without the two that are from elsewhere.
    for name in ["private-1", "torch-2.5+cu121"] {
        fs::remove_dir_all(one.path(&format!("{place}/{name}.dist-info"))).unwrap();
    }
    let forge = Forge::from(&one.pack_with(&one.full_options()));
    let two = Lab::new();
    give_uv(&two);
    forge.save(&two.bundle());
    let target = two.base.join("app");
    let mut host = Fake::new(&two);
    let failures = move_in(&two, &target, &mut host);
    assert!(failures.is_empty(), "{failures:?} {}", host.log());
    let log = host.log();
    let lines: Vec<_> = log.lines().collect();
    assert!(
        lines[0].starts_with("uv venv --no-project --python 3.12 /"),
        "{log}"
    );
    assert!(lines[1].starts_with("uv pip install --no-deps -r"), "{log}");
    assert_eq!(
        lines[2..],
        ["flask==3.0.3", "uv pip install --no-deps -e . in lib"]
    );
    let environment = target.join("api/.venv");
    let expected = format!("python of {}", environment.display());
    for folder in ["", "api", "api/lib"] {
        assert_eq!(output(&two, &target.join(folder), "python"), expected);
    }
    assert!(plan(&two, &target).is_empty());
    take_back(&two).unwrap();
    assert!(!target.exists());

    // When a package cannot be had, the file of the project decides.
    one.write("api/fail-same", "");
    one.commit("fail");
    Forge::from(&one.pack_with(&one.full_options())).save(&two.bundle());
    fs::remove_file(&host.log).unwrap();
    let failures = move_in(&two, &target, &mut host);
    assert!(failures.is_empty(), "{failures:?} {}", host.log());
    assert!(host.log().contains("--seed"));
    assert!(host.log().contains("uv pip install -r requirements.txt -c"));

    // Something else with that name is never replaced.
    take_back(&two).unwrap();
    let target = two.clone_of(&one);
    write(&target.join("api/.venv/notes.txt"), "mine");
    let failures = move_in(&two, &target, &mut host);
    assert!(matches!(failures[0].reason, Error::NotAnEnvironment(_)));
    assert!(target.join("api/.venv/notes.txt").exists());
}

#[test]
fn other_systems_choose_their_own_python_packages() {
    let (one, _) = python_project();
    let mut forge = Forge::from(&one.pack_with(&one.full_options()));
    forge.manifest["source"]["os"] = json!("plan9");
    let two = Lab::new();
    give_uv(&two);
    forge.save(&two.bundle());
    let target = two.base.join("app");
    let found = plan(&two, &target);
    assert!(matches!(
        found.steps[0].work,
        Work::Python {
            same_system: false,
            ..
        }
    ));
    let mut host = Fake::new(&two);
    let failures = move_in(&two, &target, &mut host);
    assert!(failures.is_empty(), "{failures:?} {}", host.log());
    assert!(!host.log().contains("--no-deps"));
    assert!(host.log().contains("uv pip install -r requirements.txt -c"));
    assert!(host.log().contains("uv pip install -e . in lib"));
}

#[test]
fn names_programs_that_it_cannot_install() {
    let one = Lab::with_repo();
    one.write("mix.exs", "x");
    one.write("compose.yaml", "x");
    one.commit("others");
    let forge = Forge::from(&one.pack_with(&one.full_options()));
    assert_eq!(
        forge.manifest["runtimes"]["programs"],
        json!(["docker", "elixir"])
    );
    let two = Lab::new();
    forge.save(&two.bundle());
    let found = two.plan(&two.base.join("app")).unwrap();
    assert!(found.missing_programs.contains(&"elixir".to_owned()));
    assert!(found.setup.unwrap().is_empty());
}
