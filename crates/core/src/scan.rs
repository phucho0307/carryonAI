//! Looks at a project and reports what could be moved. Changes nothing.

use std::collections::BTreeSet;
use std::path::PathBuf;

use serde::Serialize;

use crate::agent::{AgentRoots, Discovery};
use crate::envfiles::{ProjectFile, is_env_name};
use crate::git::{Git, GitState};
use crate::library::LibraryFolder;
use crate::project::Project;
use crate::python::Environment;
use crate::runtime::{self, Runtimes};
use crate::select::{Request, select};
use crate::warning::{Warning, WarningCode, list};
use crate::{Error, Result};

#[derive(Debug, Clone)]
pub struct ScanOptions {
    pub path: PathBuf,
    pub agents: AgentRoots,
    /// Include env files.
    pub env: bool,
    /// Include chats.
    pub sessions: bool,
    /// Include installed packages, such as `node_modules`.
    pub libraries: bool,
    /// Include every other file that Git ignores, and empty folders.
    pub ignored: bool,
    /// Include every branch and tag, not only unpushed commits.
    pub full_history: bool,
    /// Patterns for ignored files to include as well.
    pub include: Vec<String>,
}

impl ScanOptions {
    /// Everything that makes the project the same on the other computer.
    pub fn new(path: impl Into<PathBuf>, agents: AgentRoots) -> Self {
        Self {
            path: path.into(),
            agents,
            env: true,
            sessions: true,
            libraries: true,
            ignored: true,
            full_history: true,
            include: Vec::new(),
        }
    }

    /// Only what cannot be downloaded or built again.
    pub fn light(path: impl Into<PathBuf>, agents: AgentRoots) -> Self {
        Self {
            libraries: false,
            ignored: false,
            full_history: false,
            ..Self::new(path, agents)
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ScanReport {
    pub project: Project,
    /// `None` when the folder is not in a Git repository.
    pub git: Option<GitState>,
    pub agents: Vec<Discovery>,
    /// New files that Git neither tracks nor ignores.
    pub untracked_files: Vec<ProjectFile>,
    /// Names and sizes only.
    pub env_files: Vec<ProjectFile>,
    /// Files that Git ignores.
    pub included_files: Vec<ProjectFile>,
    pub libraries: Vec<LibraryFolder>,
    pub empty_folders: Vec<String>,
    /// Python environments, which are made again on the other computer.
    pub environments: Vec<Environment>,
    /// Every branch and tag is included.
    pub full_history: bool,
    pub runtimes: Runtimes,
    /// Total before compression.
    pub estimated_size: u64,
    pub warnings: Vec<Warning>,
}

pub fn scan(options: &ScanOptions) -> Result<ScanReport> {
    let (project, git) = Project::open(&options.path)?;
    let git = match git {
        Ok(git) => Ok(git),
        Err(e @ (Error::NotARepository(_) | Error::BareRepository(_))) => Err(Warning::new(
            WarningCode::NotARepository,
            format!("{e}, so it cannot be packed."),
        )),
        Err(e) => Err(Warning::new(
            WarningCode::GitUnavailable,
            format!("{e}. The project cannot be packed until this is fixed."),
        )),
    };
    match git {
        Ok(git) => scan_project(project, Some(&git), options),
        Err(warning) => {
            let mut report = scan_project(project, None, options)?;
            report.warnings.insert(0, warning);
            Ok(report)
        }
    }
}

pub(crate) fn scan_project(
    project: Project,
    git: Option<&Git>,
    options: &ScanOptions,
) -> Result<ScanReport> {
    let mut warnings = Vec::new();
    let (state, tracked, worktrees) = match git {
        Some(git) => (Some(git.state()?), git.tracked()?, git.inner_worktrees()?),
        None => (None, BTreeSet::new(), Vec::new()),
    };

    let mut agents = Vec::new();
    if options.sessions {
        for adapter in options.agents.adapters() {
            let found = adapter.discover(&project, &worktrees)?;
            warnings.extend(found.warnings.iter().cloned());
            agents.push(found);
        }
    }

    let untracked = state.as_ref().map_or(&[][..], |s| &s.untracked);
    let selected = select(
        &project,
        &options.agents,
        &Request {
            tracked: &tracked,
            untracked,
            nested: state.as_ref().map_or(&[][..], |s| &s.nested),
            env: options.env,
            ignored: options.ignored,
            libraries: options.libraries,
            include: &options.include,
        },
    )?;
    warnings.extend(selected.warnings);

    let files = [&selected.untracked, &selected.env, &selected.included];
    let mut estimated_size = agents.iter().map(Discovery::size).sum::<u64>()
        + files.into_iter().flatten().map(|f| f.size).sum::<u64>()
        + selected.libraries.iter().map(|l| l.size).sum::<u64>();
    let full_history = options.full_history || state.as_ref().is_some_and(|s| s.remote.is_none());
    let mut known = tracked;
    if let Some(state) = &state {
        let covered = |w: &&Warning| full_history && w.code == WarningCode::OtherBranchesUnpushed;
        let open = state.warnings.iter().filter(|w| !covered(w));
        warnings.extend(open.cloned());
        let changed: BTreeSet<&String> = state.staged.iter().chain(&state.unstaged).collect();
        let env_changes: Vec<String> = changed
            .into_iter()
            .filter(|p| is_env_name(p))
            .cloned()
            .collect();
        if !env_changes.is_empty() {
            warnings.push(Warning::new(
                WarningCode::TrackedEnvChanged,
                format!(
                    "Git tracks these env files, so your changes to them are packed as code \
                     changes, even without env files: {}.",
                    list(&env_changes)
                ),
            ));
        }
        let exposed: Vec<String> = state
            .untracked
            .iter()
            .filter(|p| is_env_name(p))
            .cloned()
            .collect();
        if !exposed.is_empty() {
            warnings.push(Warning::new(
                WarningCode::EnvNotIgnored,
                format!(
                    "Git does not ignore these env files, so they could be committed by mistake: \
                     {}. Add them to .gitignore.",
                    list(&exposed)
                ),
            ));
        }
        estimated_size += match git {
            Some(git) if full_history => git.history_size()?,
            _ => state.commits_size,
        };
        known.extend(state.untracked.iter().cloned());
    } else {
        known = selected.seen;
    }
    let runtimes = runtime::detect(&project, &known);

    Ok(ScanReport {
        project,
        git: state,
        agents,
        untracked_files: selected.untracked,
        env_files: selected.env,
        included_files: selected.included,
        libraries: selected.libraries,
        empty_folders: selected.folders,
        environments: selected.environments,
        full_history,
        runtimes,
        estimated_size,
        warnings,
    })
}
