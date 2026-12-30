//! Decides which files of the project are copied. `scan` and `pack` share this,
//! so a scan shows what a pack would do.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use globset::{GlobBuilder, GlobMatcher};

use crate::agent::AgentRoots;
use crate::entry_path::{self, collision_key};
use crate::envfiles::{self, Depth, ProjectFile, is_env_name};
use crate::library::LibraryFolder;
use crate::project::{Project, canonical};
use crate::python::{self, Environment};
use crate::warning::{Warning, WarningCode, list};
use crate::{BUNDLE_EXTENSION, Error, Result};

const LOCAL_SETTINGS: &str = "settings.local.json";

#[derive(Default)]
pub(crate) struct Selected {
    pub untracked: Vec<ProjectFile>,
    pub env: Vec<ProjectFile>,
    pub included: Vec<ProjectFile>,
    pub libraries: Vec<LibraryFolder>,
    pub folders: Vec<String>,
    pub environments: Vec<Environment>,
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

fn add_libraries(out: &mut Selected, filter: &mut Filter, found: &mut envfiles::EnvScan) {
    let mut unusable = Vec::new();
    for mut library in std::mem::take(&mut found.libraries) {
        // Creating links needs special rights on Windows.
        let has_links = !library.links.is_empty() || !found.library_links.is_empty();
        if entry_path::check(&library.path).is_err() || (cfg!(windows) && has_links) {
            unusable.push(library.path);
            continue;
        }
        library.contents.retain(|f| filter.accept(f));
        library.links.retain(|l| {
            let place = format!("{}/{}", library.path, l.path);
            filter.used.insert(collision_key(&place))
        });
        library.files = library.contents.len();
        library.size = library.contents.iter().map(|f| f.size).sum();
        out.libraries.push(library);
    }
    if !unusable.is_empty() {
        out.warnings.push(Warning::new(
            WarningCode::LibrarySkipped,
            format!(
                "These libraries cannot be copied, so install them again on the other computer: \
                 {}.",
                list(&unusable)
            ),
        ));
    }
    if !found.library_links.is_empty() {
        out.warnings.push(Warning::new(
            WarningCode::FileSkipped,
            format!(
                "These links in libraries lead out of the project and are not included: {}.",
                list(&found.library_links)
            ),
        ));
    }
}

/// Reads the packages of Python environments.
fn add_environments(out: &mut Selected, root: &Path, left_out: &envfiles::LeftOut) {
    let mut unknown = Vec::new();
    let mut others = Vec::new();
    for path in &left_out.environments {
        match python::read(root, path) {
            Some(found) => {
                others.extend(found.others.iter().cloned());
                out.environments.push(found);
            }
            None => unknown.push(path.clone()),
        }
    }
    if !unknown.is_empty() {
        out.warnings.push(Warning::new(
            WarningCode::LibrarySkipped,
            format!(
                "Python environments only work on the computer that made them, and these are of a \
                 kind that cannot be made again for you: {}.",
                list(&unknown)
            ),
        ));
    }
    if !others.is_empty() {
        out.warnings.push(Warning::new(
            WarningCode::LibrarySkipped,
            format!(
                "These Python packages are not from the usual server, so you may have to install \
                 them yourself on the other computer: {}.",
                list(&others)
            ),
        ));
    }
}

fn warn_left_out(warnings: &mut Vec<Warning>, left_out: &envfiles::LeftOut, request: &Request<'_>) {
    if !left_out.caches.is_empty() {
        warnings.push(Warning::new(
            WarningCode::FileSkipped,
            format!(
                "Not included, because tools make these caches again: {}.",
                list(&left_out.caches)
            ),
        ));
    }
    let known = |path: &String| {
        let mut nested = request.nested.iter();
        request.tracked.contains(path) || nested.any(|n| n.trim_end_matches('/') == path)
    };
    let repositories: Vec<String> = left_out
        .repositories
        .iter()
        .filter(|p| !known(p))
        .cloned()
        .collect();
    if !repositories.is_empty() {
        warnings.push(Warning::new(
            WarningCode::FileSkipped,
            format!(
                "Other Git repositories in this folder are not included. Move them one by one: {}.",
                list(&repositories)
            ),
        ));
    }
}

pub(crate) struct Request<'a> {
    pub tracked: &'a BTreeSet<String>,
    /// Untracked files that Git does not ignore.
    pub untracked: &'a [String],
    /// Repositories that there is a warning for already.
    pub nested: &'a [String],
    pub env: bool,
    /// Also every file that Git ignores.
    pub ignored: bool,
    /// Also installed packages.
    pub libraries: bool,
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
    let depth = Depth {
        everything: request.ignored || request.libraries,
        libraries: request.libraries,
    };
    let mut found = envfiles::find(project, request.tracked, depth)?;
    let mut links = Vec::new();
    add_libraries(&mut out, &mut filter, &mut found);
    if request.libraries {
        add_environments(&mut out, &project.root, &found.left_out);
    }
    if request.ignored {
        warn_left_out(&mut out.warnings, &found.left_out, request);
        let folders = std::mem::take(&mut found.empty).into_iter();
        out.folders = folders
            .filter(|f| entry_path::check(f).is_ok() && filter.used.insert(collision_key(f)))
            .collect();
    }
    // A project without a .gitignore file lists all packages as new files.
    let environments = &found.left_out.environments;
    let mut skipped = BTreeSet::new();
    let mut in_library = |path: &str| {
        let mut parents = path.match_indices('/').map(|(end, _)| &path[..end]);
        parents.any(|parent| {
            let environment = environments.iter().find(|e| *e == parent);
            skipped.extend(environment.cloned());
            environment.is_some() || out.libraries.iter().any(|l| l.path == parent)
        })
    };

    for path in request.untracked {
        if is_env_name(path) || in_library(path) {
            continue;
        }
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

    if !request.libraries && !skipped.is_empty() {
        let skipped: Vec<String> = skipped.into_iter().collect();
        out.warnings.push(Warning::new(
            WarningCode::LibrarySkipped,
            format!("Python environments are not included: {}.", list(&skipped)),
        ));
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
        // Always asked, to find patterns that match nothing.
        if (wanted(&file.path) || request.ignored)
            && !request.tracked.contains(&file.path)
            && !untracked.contains(&file.path)
            && filter.accept(&file)
        {
            out.included.push(file);
        }
    }
    let wanted_link = |p: &String| wanted(p) || request.ignored;
    links.extend(found.links.into_iter().filter(wanted_link));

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
