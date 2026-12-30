//! Decides which files of the project are copied. `scan` and `pack` share this,
//! so a scan shows what a pack would do.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use globset::{GlobBuilder, GlobMatcher};

use crate::agent::AgentRoots;
use crate::entry_path::{self, collision_key};
use crate::envfiles::{self, ProjectFile, is_env_name};
use crate::project::{Project, canonical};
use crate::warning::{Warning, WarningCode, list};
use crate::{BUNDLE_EXTENSION, Error, Result};

const LOCAL_SETTINGS: &str = "settings.local.json";

#[derive(Default)]
pub(crate) struct Selected {
    pub untracked: Vec<ProjectFile>,
    pub env: Vec<ProjectFile>,
    pub included: Vec<ProjectFile>,
    /// Names of all files that were seen in the project.
    pub seen: BTreeSet<String>,
    pub warnings: Vec<Warning>,
}

struct Pattern {
    text: String,
    matcher: GlobMatcher,
}

/// Like in a `.gitignore` file, a pattern without `/` matches at any depth.
fn patterns(include: &[String]) -> Result<Vec<Pattern>> {
    let compile = |text: &String| {
        let invalid = || Error::InvalidPattern(text.clone());
        let glob = if cfg!(windows) {
            text.replace('\\', "/")
        } else {
            text.clone()
        };
        let glob = glob.trim_start_matches("./").trim_start_matches('/');
        let glob = match glob {
            "" => return Err(invalid()),
            g if g.contains('/') => g.to_owned(),
            g => format!("**/{g}"),
        };
        let matcher = GlobBuilder::new(&glob)
            .literal_separator(true)
            .build()
            .map_err(|_| invalid())?
            .compile_matcher();
        Ok(Pattern {
            text: text.clone(),
            matcher,
        })
    };
    include.iter().map(compile).collect()
}

enum Refusal {
    Login,
    LocalSettings,
    Bundle,
    Name,
    Collision,
}

struct Filter {
    agent_roots: Vec<PathBuf>,
    settings_wanted: bool,
    used: BTreeSet<String>,
    refused: BTreeMap<&'static str, Vec<String>>,
}

impl Filter {
    fn check(&mut self, file: &ProjectFile) -> Result<(), Refusal> {
        if is_login(file, &self.agent_roots) {
            return Err(Refusal::Login);
        }
        if is_local_settings(&file.path) && !self.settings_wanted {
            return Err(Refusal::LocalSettings);
        }
        let extension = Path::new(&file.path).extension();
        if extension.is_some_and(|e| e.eq_ignore_ascii_case(BUNDLE_EXTENSION)) {
            return Err(Refusal::Bundle);
        }
        entry_path::check(&file.path).map_err(|_| Refusal::Name)?;
        if !self.used.insert(entry_path::collision_key(&file.path)) {
            return Err(Refusal::Collision);
        }
        Ok(())
    }

    fn accept(&mut self, file: &ProjectFile) -> bool {
        let reason = match self.check(file) {
            Ok(()) => return true,
            Err(Refusal::Login) => "login",
            Err(Refusal::LocalSettings) => "settings",
            Err(Refusal::Bundle) => "bundle",
            Err(Refusal::Name) => "name",
            Err(Refusal::Collision) => "collision",
        };
        let refused = self.refused.entry(reason).or_default();
        refused.push(file.path.clone());
        false
    }

    fn warnings(self) -> impl Iterator<Item = Warning> {
        self.refused.into_iter().map(|(reason, files)| {
            let files = list(&files);
            match reason {
                "login" => Warning::new(
                    WarningCode::LoginSkipped,
                    format!(
                        "Claude Code and Codex login or data files are never included: {files}. \
                         Log in again on the other computer."
                    ),
                ),
                "settings" => Warning::new(
                    WarningCode::LocalSettingsSkipped,
                    format!(
                        "Not included, because it can hold hooks that run commands: {files}. \
                         Add --include {LOCAL_SETTINGS} if you trust it."
                    ),
                ),
                "bundle" => Warning::new(
                    WarningCode::FileSkipped,
                    format!("Earlier bundles are not included: {files}."),
                ),
                "name" => Warning::new(
                    WarningCode::FileSkipped,
                    format!(
                        "Not included, because the name does not work on every system: {files}."
                    ),
                ),
                _ => Warning::new(
                    WarningCode::FileSkipped,
                    format!(
                        "Not included, because another file has the same name apart from upper \
                         and lower case: {files}."
                    ),
                ),
            }
        })
    }
}

pub(crate) fn is_local_settings(path: &str) -> bool {
    let path = collision_key(path);
    path == format!(".claude/{LOCAL_SETTINGS}")
        || path.ends_with(&format!("/.claude/{LOCAL_SETTINGS}"))
}

pub(crate) fn is_login_name(path: &str) -> bool {
    let path = format!("/{}", collision_key(path));
    path.ends_with("/.credentials.json")
        || path.ends_with("/.codex/auth.json")
        || path.ends_with("/.claude.json")
}

/// Login files by name anywhere, and everything in the real data folders, for
/// the case that the project contains them, such as a home folder in Git.
fn is_login(file: &ProjectFile, agent_roots: &[PathBuf]) -> bool {
    is_login_name(&file.path) || agent_roots.iter().any(|r| file.source.starts_with(r))
}

pub(crate) struct Request<'a> {
    pub tracked: &'a BTreeSet<String>,
    /// Untracked files that Git does not ignore.
    pub untracked: &'a [String],
    pub env: bool,
    pub include: &'a [String],
}

pub(crate) fn select(
    project: &Project,
    agents: &AgentRoots,
    request: &Request<'_>,
) -> Result<Selected> {
    let patterns = patterns(request.include)?;
    let mut out = Selected::default();
    let mut filter = Filter {
        agent_roots: [&agents.claude, &agents.codex]
            .into_iter()
            .filter_map(|r| canonical(r).ok())
            // A root around the project says nothing about the files in it.
            .filter(|r| !project.root.starts_with(r))
            .collect(),
        settings_wanted: request.include.iter().any(|p| p.ends_with(LOCAL_SETTINGS)),
        used: BTreeSet::new(),
        refused: BTreeMap::new(),
    };
    let found = envfiles::find(project, request.tracked)?;
    let mut links = Vec::new();

    for path in request.untracked.iter().filter(|p| !is_env_name(p)) {
        let source = project.root.join(path);
        let metadata = source.symlink_metadata();
        let metadata = metadata.map_err(Error::io("read", &source))?;
        if !metadata.is_file() {
            links.push(path.clone());
            continue;
        }
        let file = ProjectFile {
            path: path.clone(),
            size: metadata.len(),
            source,
        };
        if filter.accept(&file) {
            out.untracked.push(file);
        }
    }

    out.seen = found
        .files
        .iter()
        .chain(&found.others)
        .map(|f| f.path.clone())
        .collect();
    let untracked: BTreeSet<&String> = request.untracked.iter().collect();
    let mut matched = vec![false; patterns.len()];
    let mut wanted = |path: &str| {
        let mut any = false;
        for (pattern, matched) in patterns.iter().zip(&mut matched) {
            if pattern.matcher.is_match(path) {
                *matched = true;
                any = true;
            }
        }
        any
    };
    if request.env {
        links.extend(found.links.iter().filter(|p| is_env_name(p)).cloned());
        out.env = found
            .files
            .into_iter()
            .filter(|f| {
                wanted(&f.path);
                filter.accept(f)
            })
            .collect();
    }
    for file in found.others {
        if wanted(&file.path)
            && !request.tracked.contains(&file.path)
            && !untracked.contains(&file.path)
            && filter.accept(&file)
        {
            out.included.push(file);
        }
    }
    links.extend(found.links.into_iter().filter(|p| wanted(p)));

    links.sort();
    links.dedup();
    if !links.is_empty() {
        out.warnings.push(Warning::new(
            WarningCode::FileSkipped,
            format!("Links are not included: {}.", list(&links)),
        ));
    }
    out.warnings.extend(filter.warnings());
    for (pattern, _) in patterns.iter().zip(matched).filter(|(_, m)| !m) {
        out.warnings.push(Warning::new(
            WarningCode::PatternMatchedNothing,
            format!(
                "--include {} matched no file outside dependency and build folders.",
                pattern.text
            ),
        ));
    }
    Ok(out)
}
