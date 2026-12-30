//! Claude Code keeps one folder per project path below `projects`:
//!
//! - `<session>.jsonl`: the transcript
//! - `<session>/subagents`, `<session>/tool-results`: more files of that chat
//! - `agent-*.jsonl`: subagent transcripts of older versions
//! - `memory/`: notes about the project

use std::borrow::Cow;
use std::fs::{self, File};
use std::io::BufReader;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use uuid::Uuid;

use super::{
    Activity, AgentAdapter, AgentFile, AgentKind, Discovery, Session, is_excluded, modified,
};
use crate::fsutil::{changed_recently, walk};
use crate::jsonl::{for_each_line, is_json};
use crate::manifest::SessionInfo;
use crate::paths::{PathStyle, encode_project_path, may_be_inside};
use crate::project::Project;
use crate::rewrite::Fields;
use crate::rewrite::Step::{self, Key};
use crate::warning::{WarningCode, count, list};
use crate::{Error, Result};

const SESSION_FOLDERS: &[&str] = &["subagents", "tool-results"];

/// Places in a bundle.
const SESSIONS: &str = "agents/claude-code/sessions/";
const SIDECHAINS: &str = "agents/claude-code/sidechains/";
pub(super) const MEMORY: &str = "agents/claude-code/memory/";

/// Checked with Claude Code 2.1.358.
const FIELDS: Fields = Fields {
    paths: &[
        &[Key("cwd")],
        &[Key("attachment"), Key("snapshot"), Key("workingDirectory")],
        &[CONTEXT[0], CONTEXT[1], Key("live_cwd")],
        &[CONTEXT[0], CONTEXT[1], Key("git_state"), Key("cwd")],
        &[CONTEXT[0], CONTEXT[1], Key("git_state"), Key("root")],
    ],
    ids: &[&[Key("sessionId")]],
};
const CONTEXT: [Step; 2] = [Key("serverClassifierContext"), Key("context")];

pub(super) fn valid_entries(session: &SessionInfo) -> bool {
    let id = &session.id;
    let Some((main, others)) = session.entries.split_first() else {
        return false;
    };
    let valid = |path: &String| {
        if let Some(path) = path.strip_prefix(&format!("{SESSIONS}{id}/")) {
            let folder = path.split_once('/').map(|(folder, _)| folder);
            return folder.is_some_and(|f| SESSION_FOLDERS.contains(&f));
        }
        path.strip_prefix(&format!("{SIDECHAINS}{id}/"))
            .is_some_and(|p| !p.contains('/') && p.starts_with("agent-") && p.ends_with(".jsonl"))
    };
    *main == format!("{SESSIONS}{id}.jsonl") && others.iter().all(valid)
}

pub struct ClaudeCodeAdapter {
    root: PathBuf,
}

impl ClaudeCodeAdapter {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }
}

/// The few fields needed here. Everything else on the line is skipped.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Line<'a> {
    #[serde(borrow, rename = "type")]
    kind: Option<Cow<'a, str>>,
    #[serde(borrow)]
    cwd: Option<Cow<'a, str>>,
    #[serde(borrow)]
    timestamp: Option<Cow<'a, str>>,
    #[serde(borrow)]
    session_id: Option<Cow<'a, str>>,
}

#[derive(Default)]
struct Transcript {
    activity: Activity,
    cwd: Option<String>,
    session_id: Option<String>,
}

/// Reads a transcript once. The start folder is the `cwd` that gives the name
/// of the folder it is stored in, because a chat can move around later.
fn read(path: &Path, folder: &str) -> Result<Transcript> {
    let file = File::open(path).map_err(Error::io("open", path))?;
    let mut out = Transcript::default();
    let mut cwd_matches = false;
    for_each_line(BufReader::with_capacity(1 << 16, file), |line| {
        let Ok(line) = serde_json::from_slice::<Line>(line) else {
            if !is_json(line) {
                out.activity.malformed += 1;
            }
            return;
        };
        out.activity.saw(line.timestamp.as_deref());
        if matches!(line.kind.as_deref(), Some("user" | "assistant")) {
            out.activity.messages += 1;
        }
        if out.session_id.is_none() {
            out.session_id = line.session_id.map(Cow::into_owned);
        }
        if let Some(cwd) = line.cwd
            && !cwd_matches
        {
            cwd_matches = encode_project_path(&cwd).eq_ignore_ascii_case(folder);
            if cwd_matches || out.cwd.is_none() {
                out.cwd = Some(cwd.into_owned());
            }
        }
    })
    .map_err(Error::io("read", path))?;
    Ok(out)
}

#[derive(Default)]
struct Skipped {
    unreadable: usize,
    unconfirmed: usize,
    other_worktree: usize,
    files: Vec<String>,
}

impl AgentAdapter for ClaudeCodeAdapter {
    fn root(&self) -> &Path {
        &self.root
    }

    fn fields(&self) -> Fields {
        FIELDS
    }

    fn destination(
        &self,
        project: &str,
        session: &SessionInfo,
        entry: &str,
        id: &str,
    ) -> Option<String> {
        let folder = PathStyle::host().join(project, &session.folder);
        let folder = format!("projects/{}", encode_project_path(&folder));
        if let Some(rest) = entry.strip_prefix(SESSIONS) {
            let rest = rest.strip_prefix(session.id.as_str())?;
            return Some(format!("{folder}/{id}{rest}"));
        }
        // These are not in a folder of their chat, so a copy of the chat cannot
        // have its own.
        let name = entry.strip_prefix(SIDECHAINS)?.rsplit('/').next()?;
        (id == session.id).then(|| format!("{folder}/{name}"))
    }

    fn memory_destination(&self, project: &str, entry: &str) -> Option<String> {
        let name = entry.strip_prefix(MEMORY)?;
        let folder = encode_project_path(project);
        Some(format!("projects/{folder}/memory/{name}"))
    }

    fn kind(&self) -> AgentKind {
        AgentKind::ClaudeCode
    }

    fn discover(&self, project: &Project, excluded: &[PathBuf]) -> Result<Discovery> {
        let mut out = Discovery::new(self.kind());
        let projects = self.root.join("projects");
        if !projects.is_dir() {
            return Ok(out);
        }
        let mut skipped = Skipped::default();
        for entry in fs::read_dir(&projects).map_err(Error::io("read the folder", &projects))? {
            let entry = entry.map_err(Error::io("read the folder", &projects))?;
            let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if is_dir && may_be_inside(&name, project.root_text()) {
                read_folder(
                    &entry.path(),
                    &name,
                    project,
                    excluded,
                    &mut out,
                    &mut skipped,
                )?;
            }
        }
        let chats = |n| count(n, "Claude Code chat", "Claude Code chats");
        if skipped.unreadable > 0 {
            out.warn(
                WarningCode::SessionUnreadable,
                format!("{} could not be read.", chats(skipped.unreadable)),
            );
        }
        if skipped.unconfirmed > 0 {
            out.warn(
                WarningCode::SessionNotConfirmed,
                format!(
                    "{} may belong to this project but recorded no folder, so not included.",
                    chats(skipped.unconfirmed)
                ),
            );
        }
        if skipped.other_worktree > 0 {
            out.warn(
                WarningCode::SessionOtherWorktree,
                format!(
                    "{} from other Git worktrees not included.",
                    chats(skipped.other_worktree)
                ),
            );
        }
        if !skipped.files.is_empty() {
            skipped.files.sort();
            out.warn(
                WarningCode::SessionFilesSkipped,
                format!(
                    "Files of an unknown kind next to Claude Code chats are not included: {}.",
                    list(&skipped.files)
                ),
            );
        }
        Ok(out.finish())
    }
}

fn read_folder(
    dir: &Path,
    name: &str,
    project: &Project,
    excluded: &[PathBuf],
    out: &mut Discovery,
    skipped: &mut Skipped,
) -> Result<()> {
    let first = out.sessions.len();
    let mut foreign = 0;
    let mut old_agents = Vec::new();
    for entry in fs::read_dir(dir).map_err(Error::io("read the folder", dir))? {
        let entry = entry.map_err(Error::io("read the folder", dir))?;
        let path = entry.path();
        let metadata = entry.metadata().map_err(Error::io("read", &path))?;
        let file_name = entry.file_name();
        let stem = file_name.to_str().and_then(|n| n.strip_suffix(".jsonl"));
        let Some(stem) = stem.filter(|_| metadata.is_file()) else {
            continue;
        };
        if stem.starts_with("agent-") {
            old_agents.push((stem.to_owned(), path, metadata.len()));
            continue;
        }
        let Ok(id) = stem.parse::<Uuid>() else {
            continue;
        };
        let Ok(transcript) = read(&path, name) else {
            skipped.unreadable += 1;
            continue;
        };
        let Some(cwd) = &transcript.cwd else {
            skipped.unconfirmed += 1;
            continue;
        };
        let Some(folder) = project.locate(cwd) else {
            // The folder names of different paths can be the same.
            foreign += 1;
            continue;
        };
        if is_excluded(project, &folder, excluded) {
            skipped.other_worktree += 1;
            foreign += 1;
            continue;
        }
        let id = id.to_string();
        let mut files = vec![AgentFile {
            path: format!("{SESSIONS}{id}.jsonl"),
            size: metadata.len(),
            source: path,
            compressed: false,
        }];
        let mut running = changed_recently(modified(&metadata));
        let extra = dir.join(stem);
        if extra.is_dir() && !extra.is_symlink() {
            let found = walk(&extra, |_, _| true)?;
            for file in found.files {
                let top = file.relative.split('/').next().unwrap_or_default();
                if !SESSION_FOLDERS.contains(&top) {
                    skipped.files.push(file.relative);
                    continue;
                }
                running |= changed_recently(modified(&file.metadata));
                files.push(AgentFile {
                    path: format!("{SESSIONS}{id}/{}", file.relative),
                    size: file.metadata.len(),
                    source: file.path,
                    compressed: false,
                });
            }
            skipped.files.extend(found.skipped);
        }
        let activity = transcript.activity;
        out.sessions.push(Session {
            id,
            folder,
            first_activity: activity.first,
            last_activity: activity.last,
            messages: activity.messages,
            malformed_lines: activity.malformed,
            size: files.iter().map(|f| f.size).sum(),
            extra_files: files.len() - 1,
            may_be_running: running,
            files,
        });
    }
    for (stem, path, size) in old_agents {
        let parent = read(&path, name).ok().and_then(|t| t.session_id);
        let session = out.sessions[first..]
            .iter_mut()
            .find(|s| Some(&s.id) == parent.as_ref());
        if let Some(session) = session {
            session.size += size;
            session.extra_files += 1;
            session.files.push(AgentFile {
                path: format!("{SIDECHAINS}{}/{stem}.jsonl", session.id),
                size,
                source: path,
                compressed: false,
            });
        }
    }
    let is_root = name.eq_ignore_ascii_case(&encode_project_path(project.root_text()));
    let memory = dir.join("memory");
    if is_root && memory.is_dir() && !memory.is_symlink() {
        let found = walk(&memory, |_, _| true)?;
        if found.files.is_empty() {
            return Ok(());
        }
        // Memory files do not say which path they belong to. Only trust the
        // folder when every chat in it belongs to this project.
        if foreign > 0 || out.sessions.len() == first {
            out.warn(
                WarningCode::MemorySkipped,
                "Claude Code memory files were found, but it is not certain that they belong to \
                 this project, so they are not included."
                    .into(),
            );
            return Ok(());
        }
        out.memory = found
            .files
            .into_iter()
            .map(|f| AgentFile {
                path: format!("{MEMORY}{}", f.relative),
                size: f.metadata.len(),
                source: f.path,
                compressed: false,
            })
            .collect();
    }
    Ok(())
}
