//! Detects which runtimes and package managers a project needs. Nothing from
//! the project is ever run.

use std::collections::BTreeSet;
use std::fs;
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use crate::project::Project;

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
                "yarn" if beside(".yarnrc.yml") => "yarn install --immutable",
                _ => command,
            };
            install(manager, *runtime, command);
        } else if name == "requirements.txt"
            && !LOCKFILES
                .iter()
                .any(|l| l.2 == Runtime::Python && beside(l.0))
        {
            install(
                "pip",
                Runtime::Python,
                "python -m pip install -r requirements.txt",
            );
        }
    }
    let used: BTreeSet<Runtime> = out
        .required
        .iter()
        .map(|r| r.runtime)
        .chain(out.installs.iter().map(|i| i.runtime))
        .collect();
    out.installed = used.into_iter().filter_map(installed).collect();
    out
}

fn read_small(project: &Project, path: &str) -> Option<String> {
    let path = project.root.join(path);
    let metadata = fs::symlink_metadata(&path).ok()?;
    (metadata.is_file() && metadata.len() < 4 * 1024 * 1024)
        .then(|| fs::read_to_string(&path).ok())?
}

fn installed(runtime: Runtime) -> Option<Installed> {
    let programs: &[&str] = match runtime {
        Runtime::Node => &["node"],
        Runtime::Python => &["python3", "python"],
    };
    programs.iter().find_map(|program| {
        let out = Command::new(program)
            .arg("--version")
            // Away from the project, so that version managers do not react to
            // its files by downloading something.
            .current_dir(std::env::temp_dir())
            .stdin(Stdio::null())
            .output()
            .ok()?;
        let text = String::from_utf8(out.stdout).ok()?;
        let version = text.trim().trim_start_matches("Python ");
        let version = version.trim_start_matches('v');
        let valid = out.status.success()
            && version.starts_with(|c: char| c.is_ascii_digit())
            && version.len() < 40
            && !version.contains(char::is_control);
        valid.then(|| Installed {
            runtime,
            version: version.to_owned(),
        })
    })
}
