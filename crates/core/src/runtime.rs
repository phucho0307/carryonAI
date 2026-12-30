//! Detects which runtimes and package managers a project needs. Nothing from
//! the project is ever run.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use crate::entry_path;
use crate::project::Project;
use crate::python::is_version;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Runtime {
    Node,
    Python,
}

/// A version that a project file asks for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Requirement {
    pub runtime: Runtime,
    pub version: String,
    /// The file that says so.
    pub source: String,
}

/// A folder whose dependencies can be installed again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Install {
    pub runtime: Runtime,
    pub manager: String,
    /// The lockfile or requirements file.
    pub source: String,
    /// Folder to run the command in. Empty for the project root.
    pub folder: String,
    pub command: Vec<String>,
}

/// A version found on this computer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Installed {
    pub runtime: Runtime,
    pub version: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Runtimes {
    pub required: Vec<Requirement>,
    pub installs: Vec<Install>,
    pub installed: Vec<Installed>,
    /// Package managers that the project uses.
    #[serde(default)]
    pub managers: Vec<Manager>,
    /// Other programs that the project seems to need, such as `docker`.
    #[serde(default)]
    pub programs: Vec<String>,
}

/// A package manager with the version that the project names, or else the one
/// that is installed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manager {
    pub name: String,
    pub version: Option<String>,
}

/// A file that shows that a program is needed.
const PROGRAMS: &[(&str, &str)] = &[
    ("Cargo.toml", "cargo"),
    ("go.mod", "go"),
    ("Gemfile", "ruby"),
    ("composer.json", "php"),
    ("pom.xml", "java"),
    ("build.gradle", "java"),
    ("build.gradle.kts", "java"),
    ("pubspec.yaml", "dart"),
    ("mix.exs", "elixir"),
    ("global.json", "dotnet"),
    ("deno.json", "deno"),
    ("compose.yaml", "docker"),
    ("compose.yml", "docker"),
    ("docker-compose.yaml", "docker"),
    ("docker-compose.yml", "docker"),
];

pub(crate) fn is_known_program(name: &str) -> bool {
    PROGRAMS.iter().any(|p| p.1 == name)
}

pub(crate) fn is_known_manager(manager: &Manager) -> bool {
    LOCKFILES.iter().any(|l| l.1 == manager.name)
        && manager.version.as_deref().is_none_or(is_version)
}

/// Lockfile, manager, runtime, and the command that installs from it.
const LOCKFILES: &[(&str, &str, Runtime, &str)] = &[
    ("package-lock.json", "npm", Runtime::Node, "npm ci"),
    ("npm-shrinkwrap.json", "npm", Runtime::Node, "npm ci"),
    (
        "pnpm-lock.yaml",
        "pnpm",
        Runtime::Node,
        "pnpm install --frozen-lockfile",
    ),
    (
        "yarn.lock",
        "yarn",
        Runtime::Node,
        "yarn install --frozen-lockfile",
    ),
    (
        "bun.lock",
        "bun",
        Runtime::Node,
        "bun install --frozen-lockfile",
    ),
    (
        "bun.lockb",
        "bun",
        Runtime::Node,
        "bun install --frozen-lockfile",
    ),
    ("uv.lock", "uv", Runtime::Python, "uv sync --frozen"),
    ("poetry.lock", "poetry", Runtime::Python, "poetry install"),
    ("pdm.lock", "pdm", Runtime::Python, "pdm sync"),
    ("Pipfile.lock", "pipenv", Runtime::Python, "pipenv sync"),
];

const PIP_FILE: &str = "requirements.txt";
const PIP_COMMAND: &str = "python -m pip install -r requirements.txt";
const YARN_COMMAND: &str = "yarn install --immutable";
/// For projects without a lockfile. Does not add one.
const PACKAGE_FILE: &str = "package.json";
const PACKAGE_COMMAND: &str = "npm install --no-package-lock";

/// Whether this is a suggestion that `detect` could make. A bundle could
/// otherwise show any command as the one to run.
pub(crate) fn is_known_install(install: &Install) -> bool {
    let (folder, name) = install
        .source
        .rsplit_once('/')
        .unwrap_or(("", &install.source));
    let command = install.command.join(" ");
    let known = |manager: &str, runtime, expected: &str| {
        install.manager == manager && install.runtime == runtime && command == expected
    };
    let matches = if name == PIP_FILE {
        known("pip", Runtime::Python, PIP_COMMAND)
    } else if name == PACKAGE_FILE {
        known("npm", Runtime::Node, PACKAGE_COMMAND)
    } else {
        LOCKFILES.iter().any(|(file, manager, runtime, expected)| {
            *file == name
                && (known(manager, *runtime, expected)
                    || (*manager == "yarn" && known(manager, *runtime, YARN_COMMAND)))
        })
    };
    matches && install.folder == folder && entry_path::check(&install.source).is_ok()
}

/// What is needed but not found on this computer.
pub(crate) fn missing(runtimes: &Runtimes) -> Vec<String> {
    let mut out = Vec::new();
    let used = runtimes.required.iter().map(|r| r.runtime);
    let used: BTreeSet<Runtime> = used
        .chain(runtimes.installs.iter().map(|i| i.runtime))
        .collect();
    for runtime in used {
        if installed(runtime).is_none() {
            out.push(
                match runtime {
                    Runtime::Node => "Node.js",
                    Runtime::Python => "Python",
                }
                .to_owned(),
            );
        }
    }
    let managers: BTreeSet<&str> = runtimes
        .installs
        .iter()
        .map(|i| i.manager.as_str())
        // This one comes with Python and is not run by its own name.
        .filter(|m| *m != "pip")
        .collect();
    let absent = managers.into_iter().filter(|m| !on_path(m));
    out.extend(absent.map(str::to_owned));
    out
}

/// Those of the programs that are not installed here.
pub(crate) fn missing_programs(programs: &[String]) -> Vec<String> {
    let programs = programs.iter();
    programs.filter(|p| !on_path(p)).cloned().collect()
}

/// The version of a package manager on this computer.
pub(crate) fn installed_manager(name: &str) -> Option<String> {
    let path = find_program(name, &std::env::var_os("PATH")?)?;
    version_of(Command::new(path)).filter(|v| is_version(v))
}

/// The main versions of Node.js there and here, if they are different. Some
/// packages only work with the version that they were installed with.
pub(crate) fn other_node(there: &Runtimes) -> Option<(String, String)> {
    let main = |i: &Installed| {
        let version = i.version.split('.').next().unwrap_or_default();
        version
            .chars()
            .filter(char::is_ascii_digit)
            .collect::<String>()
    };
    let there = there
        .installed
        .iter()
        .find(|i| i.runtime == Runtime::Node)?;
    let here = installed(Runtime::Node)?;
    let (there, here) = (main(there), main(&here));
    (there != here).then_some((there, here))
}

/// Looks for a program without running it.
fn on_path(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|path| find_program(program, &path).is_some())
}

/// The file of a program. The current folder is never searched, even on
/// Windows, because it can be a project with a file of that name.
pub(crate) fn find_program(program: &str, path: &OsStr) -> Option<PathBuf> {
    let endings: &[&str] = if cfg!(windows) {
        &[".exe", ".cmd", ".bat"]
    } else {
        &[""]
    };
    std::env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .find_map(|dir| {
            let mut files = endings
                .iter()
                .map(|end| dir.join(format!("{program}{end}")));
            files.find(|file| is_program(file))
        })
}

#[cfg(unix)]
fn is_program(file: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    file.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_program(file: &Path) -> bool {
    file.is_file()
}

pub(crate) fn detect(project: &Project, files: &BTreeSet<String>) -> Runtimes {
    let mut out = Runtimes::default();
    for path in files {
        let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
        if folder.split('/').any(|f| f == "node_modules") {
            continue;
        }
        let mut need = |runtime, version: &str| {
            // This text comes from the project, so keep it short and printable.
            let version: String = version
                .trim()
                .chars()
                .filter(|c| !c.is_control())
                .take(64)
                .collect();
            if !version.is_empty() {
                out.required.push(Requirement {
                    runtime,
                    version,
                    source: path.clone(),
                });
            }
        };
        let read = || read_small(project, path);
        let first_line = || read().and_then(|t| t.lines().next().map(str::to_owned));
        match name {
            ".nvmrc" | ".node-version" => {
                need(Runtime::Node, &first_line().unwrap_or_default());
            }
            ".python-version" => need(Runtime::Python, &first_line().unwrap_or_default()),
            ".tool-versions" => {
                for line in read().unwrap_or_default().lines() {
                    match line.split_once(char::is_whitespace) {
                        Some(("nodejs" | "node", v)) => need(Runtime::Node, v),
                        Some(("python", v)) => need(Runtime::Python, v),
                        _ => {}
                    }
                }
            }
            "package.json" => {
                let json: Option<serde_json::Value> =
                    read().and_then(|t| serde_json::from_str(&t).ok());
                if let Some(v) = json.as_ref().and_then(|j| j["engines"]["node"].as_str()) {
                    need(Runtime::Node, v);
                }
            }
            "pyproject.toml" => {
                let toml: Option<toml::Table> = read().and_then(|t| t.parse().ok());
                let version = toml
                    .as_ref()
                    .and_then(|t| t.get("project")?.get("requires-python")?.as_str());
                if let Some(v) = version {
                    need(Runtime::Python, v);
                }
            }
            _ => {}
        }
        let beside = |other: &str| match folder {
            "" => files.contains(other),
            _ => files.contains(&format!("{folder}/{other}")),
        };
        let mut install = |manager: &str, runtime, command: &str| {
            out.installs.push(Install {
                runtime,
                manager: manager.to_owned(),
                source: path.clone(),
                folder: folder.to_owned(),
                command: command.split(' ').map(str::to_owned).collect(),
            });
        };
        if let Some((_, manager, runtime, command)) = LOCKFILES.iter().find(|l| l.0 == name) {
            // Newer Yarn versions use another flag and always have this file.
            let command = match *manager {
                "yarn" if beside(".yarnrc.yml") => YARN_COMMAND,
                _ => command,
            };
            install(manager, *runtime, command);
        } else if name == PACKAGE_FILE && lacks_lockfile(files, folder) {
            install("npm", Runtime::Node, PACKAGE_COMMAND);
        } else if name == PIP_FILE
            && !LOCKFILES
                .iter()
                .any(|l| l.2 == Runtime::Python && beside(l.0))
        {
            install("pip", Runtime::Python, PIP_COMMAND);
        }
    }
    let used: BTreeSet<Runtime> = out
        .required
        .iter()
        .map(|r| r.runtime)
        .chain(out.installs.iter().map(|i| i.runtime))
        .collect();
    out.installed = used.into_iter().filter_map(installed).collect();
    out.managers = managers(project, &out.installs);
    let names = files.iter().filter_map(|f| f.rsplit('/').next());
    let programs: BTreeSet<&str> = names
        .filter_map(|n| PROGRAMS.iter().find(|p| p.0 == n))
        .map(|p| p.1)
        .collect();
    out.programs = programs.into_iter().map(str::to_owned).collect();
    out
}

/// No lockfile for Node.js in the folder or above it, where workspaces have it.
fn lacks_lockfile(files: &BTreeSet<String>, folder: &str) -> bool {
    let is_node = |l: &&(&str, &str, Runtime, &str)| l.2 == Runtime::Node;
    let mut folder = Some(folder);
    while let Some(place) = folder {
        let prefix = match place {
            "" => String::new(),
            place => format!("{place}/"),
        };
        let mut lockfiles = LOCKFILES.iter().filter(is_node);
        if lockfiles.any(|l| files.contains(&format!("{prefix}{}", l.0))) {
            return false;
        }
        folder = match place.rsplit_once('/') {
            Some((parent, _)) => Some(parent),
            None if place.is_empty() => None,
            None => Some(""),
        };
    }
    true
}

fn managers(project: &Project, installs: &[Install]) -> Vec<Manager> {
    let mut out: Vec<Manager> = Vec::new();
    for install in installs {
        let name = install.manager.as_str();
        // These two come with Node.js and Python.
        if matches!(name, "npm" | "pip") || out.iter().any(|m| m.name == name) {
            continue;
        }
        // Such as `pnpm@10.1.0+sha512.0123`.
        let named = || {
            let folder = match install.folder.as_str() {
                "" => PACKAGE_FILE.to_owned(),
                folder => format!("{folder}/{PACKAGE_FILE}"),
            };
            let json: serde_json::Value =
                serde_json::from_str(&read_small(project, &folder)?).ok()?;
            let (manager, version) = json["packageManager"].as_str()?.split_once('@')?;
            let version = version.split('+').next()?;
            (manager == name && is_version(version)).then(|| version.to_owned())
        };
        out.push(Manager {
            name: name.to_owned(),
            version: named().or_else(|| installed_manager(name)),
        });
    }
    out
}

fn read_small(project: &Project, path: &str) -> Option<String> {
    let path = project.root.join(path);
    let metadata = fs::symlink_metadata(&path).ok()?;
    (metadata.is_file() && metadata.len() < 4 * 1024 * 1024)
        .then(|| fs::read_to_string(&path).ok())?
}

pub(crate) fn installed(runtime: Runtime) -> Option<Installed> {
    let programs: &[&str] = match runtime {
        Runtime::Node => &["node"],
        Runtime::Python => &["python3", "python"],
    };
    programs.iter().find_map(|program| {
        let version = version_of(Command::new(program))?;
        Some(Installed { runtime, version })
    })
}

/// Whether a version can be used in place of another one: the same main
/// version, and not older.
pub(crate) fn can_replace(here: &str, there: &str) -> bool {
    let numbers = |v: &str| -> Vec<u32> {
        let parts = v.split(['.', '-', '+']).take(3);
        parts.map_while(|p| p.parse().ok()).collect()
    };
    let (here, there) = (numbers(here), numbers(there));
    !there.is_empty() && here.first() == there.first() && here >= there
}

/// Asks a program for its version, such as `v22.1.0` or `Python 3.12.4`.
pub(crate) fn version_of(mut program: Command) -> Option<String> {
    let out = program
        .arg("--version")
        // Away from the project, so that version managers do not react to
        // its files by downloading something.
        .current_dir(std::env::temp_dir())
        .env("COREPACK_ENABLE_NETWORK", "0")
        .stdin(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    let words = text.lines().next()?.split([' ', '(', ')']);
    let version = words
        .map(|w| w.trim_start_matches('v'))
        .find(|w| w.starts_with(|c: char| c.is_ascii_digit()))?;
    let valid = out.status.success() && version.len() < 40 && !version.contains(char::is_control);
    valid.then(|| version.to_owned())
}
