//! Looks at a project and reports what could be moved. Changes nothing.

use std::collections::BTreeSet;
use std::path::PathBuf;

use serde::Serialize;

use crate::agent::{AgentRoots, Discovery};
use crate::envfiles::{ProjectFile, is_env_name};
use crate::git::{Git, GitState};
use crate::project::Project;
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
    /// Patterns for ignored files to include as well.
    pub include: Vec<String>,
}

impl ScanOptions {
    pub fn new(path: impl Into<PathBuf>, agents: AgentRoots) -> Self {
        Self {
            path: path.into(),
            agents,
            env: true,
            sessions: true,
            include: Vec::new(),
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
    pub included_files: Vec<ProjectFile>,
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
            env: options.env,
            include: &options.include,
        },
    )?;
    warnings.extend(selected.warnings);

    let files = [&selected.untracked, &selected.env, &selected.included];
    let mut estimated_size = agents.iter().map(Discovery::size).sum::<u64>()
        + files.into_iter().flatten().map(|f| f.size).sum::<u64>();
    let mut known = tracked;
    if let Some(state) = &state {
        warnings.extend(state.warnings.iter().cloned());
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
        estimated_size += state.commits_size;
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
        runtimes,
        estimated_size,
        warnings,
    })
}
