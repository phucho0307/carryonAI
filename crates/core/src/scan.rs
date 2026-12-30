//! Looks at a project and reports what could be moved. Changes nothing.

use std::collections::BTreeSet;
use std::path::PathBuf;

use serde::Serialize;

use crate::agent::{AgentRoots, Discovery};
use crate::envfiles::{self, EnvFile, is_env_name};
use crate::git::{Git, GitState};
use crate::project::Project;
use crate::runtime::{self, Runtimes};
use crate::warning::{Warning, WarningCode, list};
use crate::{Error, Result};

#[derive(Debug, Clone)]
pub struct ScanOptions {
    pub path: PathBuf,
    pub agents: AgentRoots,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScanReport {
    pub project: Project,
    /// `None` when the folder is not in a Git repository.
    pub git: Option<GitState>,
    pub agents: Vec<Discovery>,
    /// Names and sizes only.
    pub env_files: Vec<EnvFile>,
    pub runtimes: Runtimes,
    /// Total before compression.
    pub estimated_size: u64,
    pub warnings: Vec<Warning>,
}

pub fn scan(options: &ScanOptions) -> Result<ScanReport> {
    let (project, git) = Project::open(&options.path)?;
    scan_project(project, git, options)
}

fn scan_project(project: Project, git: Result<Git>, options: &ScanOptions) -> Result<ScanReport> {
    let mut warnings = Vec::new();
    let git = match git {
        Ok(git) => Some(git),
        Err(e @ (Error::NotARepository(_) | Error::BareRepository(_))) => {
            warnings.push(Warning::new(
                WarningCode::NotARepository,
                format!("{e}, so it cannot be packed."),
            ));
            None
        }
        Err(e) => {
            warnings.push(Warning::new(
                WarningCode::GitUnavailable,
                format!("{e}. The project cannot be packed until this is fixed."),
            ));
            None
        }
    };

    let (state, tracked, worktrees) = match &git {
        Some(git) => (Some(git.state()?), git.tracked()?, git.inner_worktrees()?),
        None => (None, BTreeSet::new(), Vec::new()),
    };

    let mut agents = Vec::new();
    for adapter in options.agents.adapters() {
        let found = adapter.discover(&project, &worktrees)?;
        warnings.extend(found.warnings.iter().cloned());
        agents.push(found);
    }

    let env = envfiles::find(&project, &tracked)?;
    if !env.links.is_empty() {
        warnings.push(Warning::new(
            WarningCode::FileSkipped,
            format!(
                "These env files are links, so they are not included: {}.",
                list(&env.links)
            ),
        ));
    }

    let mut known = tracked;
    let mut estimated_size = agents.iter().map(Discovery::size).sum::<u64>()
        + env.files.iter().map(|f| f.size).sum::<u64>();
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
        estimated_size += state.commits_size;
        for path in state.untracked.iter().filter(|p| !is_env_name(p)) {
            let size = project.root.join(path).symlink_metadata();
            estimated_size += size.map_or(0, |m| m.len());
        }
        known.extend(state.untracked.iter().cloned());
    } else {
        known = env.seen;
    }
    let runtimes = runtime::detect(&project, &known);

    Ok(ScanReport {
        project,
        git: state,
        agents,
        env_files: env.files,
        runtimes,
        estimated_size,
        warnings,
    })
}
