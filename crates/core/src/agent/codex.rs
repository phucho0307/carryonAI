//! Codex keeps all chats together, by date, in `sessions/YYYY/MM/DD` and
//! `archived_sessions`. The first line of each file says which folder it
//! belongs to. Older files can be compressed with zstd.
//!
//! Codex also has SQLite databases, but it rebuilds what it needs from these
//! files, so they are never read or written. Checked with Codex 0.180.0.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

use serde::Deserialize;
use uuid::Uuid;

use super::{
    Activity, AgentAdapter, AgentFile, AgentKind, Discovery, Session, is_excluded, modified,
};
use crate::Result;
use crate::fsutil::{changed_recently, walk};
use crate::jsonl::{for_each_line, is_json};
use crate::manifest::SessionInfo;
use crate::project::Project;
use crate::rewrite::Fields;
use crate::rewrite::Step::{Each, Key};
use crate::warning::{WarningCode, count};

const FOLDERS: &[&str] = &["sessions", "archived_sessions"];
const PLACE: &str = "agents/codex/";

/// Checked with Codex 0.180.0.
const FIELDS: Fields = Fields {
    paths: &[
        &[Key("payload"), Key("cwd")],
        &[Key("payload"), Key("runtime_workspace_roots"), Each],
        &[Key("payload"), Key("thread_settings"), Key("cwd")],
        &[
            Key("payload"),
            Key("thread_settings"),
            Key("runtime_workspace_roots"),
            Each,
        ],
        &[
            Key("payload"),
            Key("state"),
            Key("environments"),
            Key("environments"),
            Each,
            Key("cwd"),
        ],
    ],
    ids: &[
        &[Key("payload"), Key("id")],
        &[Key("payload"), Key("session_id")],
        &[Key("payload"), Key("thread_id")],
    ],
};

/// `sessions/YYYY/MM/DD/rollout-<time>-<id>.jsonl`, or the same name directly
/// in `archived_sessions`.
fn valid_place(relative: &str, id: &str) -> bool {
    let parts: Vec<&str> = relative.split('/').collect();
    let (folder_ok, name) = match parts[..] {
        ["archived_sessions", name] => (true, name),
        ["sessions", year, month, day, name] => {
            let number = |t: &str, n| t.len() == n && t.bytes().all(|b| b.is_ascii_digit());
            (number(year, 4) && number(month, 2) && number(day, 2), name)
        }
        _ => return false,
    };
    folder_ok && name.starts_with("rollout-") && name.ends_with(&format!("-{id}.jsonl"))
}

pub(super) fn valid_entries(session: &SessionInfo) -> bool {
    let [path] = &session.entries[..] else {
        return false;
    };
    path.strip_prefix(PLACE)
        .is_some_and(|p| valid_place(p, &session.id))
}

/// The first line holds the full instructions, so it can be large.
const MAX_FIRST_LINE: u64 = 64 * 1024 * 1024;

pub struct CodexAdapter {
    root: PathBuf,
}

impl CodexAdapter {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }
}

#[derive(Deserialize)]
struct Line<'a> {
    #[serde(borrow, rename = "type")]
    kind: Option<Cow<'a, str>>,
    #[serde(borrow)]
    timestamp: Option<Cow<'a, str>>,
    #[serde(borrow)]
    payload: Option<Payload<'a>>,
}

#[derive(Deserialize)]
struct Payload<'a> {
    #[serde(borrow, rename = "type")]
    kind: Option<Cow<'a, str>>,
    #[serde(borrow)]
    role: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
struct FirstLine {
    payload: Meta,
}

#[derive(Deserialize)]
struct Meta {
    id: Uuid,
    cwd: String,
}

fn open(path: &Path, compressed: bool) -> io::Result<Box<dyn BufRead>> {
    let file = File::open(path)?;
    Ok(if compressed {
        Box::new(BufReader::new(zstd::Decoder::new(file)?))
    } else {
        Box::new(BufReader::with_capacity(1 << 16, file))
    })
}

fn read_meta(path: &Path, compressed: bool) -> Option<Meta> {
    let mut line = Vec::new();
    open(path, compressed)
        .ok()?
        .take(MAX_FIRST_LINE)
        .read_until(b'\n', &mut line)
        .ok()?;
    let first: FirstLine = serde_json::from_slice(&line).ok()?;
    Some(first.payload)
}

/// Counts the bytes that pass through, for the size of compressed files.
struct Counted<R> {
    inner: R,
    bytes: u64,
}

impl<R: Read> Read for Counted<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.bytes += n as u64;
        Ok(n)
    }
}

/// Reads a chat once. Also returns its uncompressed size.
fn read_activity(path: &Path, compressed: bool) -> io::Result<(Activity, u64)> {
    let mut activity = Activity::default();
    let mut input = Counted {
        inner: open(path, compressed)?,
        bytes: 0,
    };
    for_each_line(BufReader::new(&mut input), |line| {
        let Ok(line) = serde_json::from_slice::<Line>(line) else {
            if !is_json(line) {
                activity.malformed += 1;
            }
            return;
        };
        activity.saw(line.timestamp.as_deref());
        if let Some(payload) = line.payload
            && line.kind.as_deref() == Some("response_item")
            && payload.kind.as_deref() == Some("message")
            && matches!(payload.role.as_deref(), Some("user" | "assistant"))
        {
            activity.messages += 1;
        }
    })?;
    Ok((activity, input.bytes))
}

impl AgentAdapter for CodexAdapter {
    fn root(&self) -> &Path {
        &self.root
    }

    fn fields(&self) -> Fields {
        FIELDS
    }

    fn destination(
        &self,
        _project: &str,
        session: &SessionInfo,
        entry: &str,
        id: &str,
    ) -> Option<String> {
        let place = entry.strip_prefix(PLACE)?;
        let start = place.strip_suffix(&format!("{}.jsonl", session.id))?;
        Some(format!("{start}{id}.jsonl"))
    }

    fn stored(&self) -> Result<BTreeMap<String, String>> {
        let mut out = BTreeMap::new();
        for top in FOLDERS {
            let dir = self.root.join(top);
            if !dir.is_dir() {
                continue;
            }
            for file in walk(&dir, |_, _| true)?.files {
                let stem = file.relative.trim_end_matches(".zst");
                let id = stem.strip_suffix(".jsonl").and_then(|s| {
                    let start = s.len().checked_sub(36)?;
                    s.get(start..)?.parse::<Uuid>().ok()
                });
                if let Some(id) = id {
                    let place = format!("{top}/{}", file.relative);
                    out.entry(id.to_string()).or_insert(place);
                }
            }
        }
        Ok(out)
    }

    fn kind(&self) -> AgentKind {
        AgentKind::Codex
    }

    fn discover(&self, project: &Project, excluded: &[PathBuf]) -> Result<Discovery> {
        let mut out = Discovery::new(self.kind());
        let (mut unreadable, mut other_worktree) = (0, 0);
        for top in FOLDERS {
            let dir = self.root.join(top);
            if !dir.is_dir() {
                continue;
            }
            // Sorted, so a plain file comes before its compressed copy.
            for file in walk(&dir, |_, _| true)?.files {
                let name = file.relative.rsplit('/').next().unwrap_or_default();
                let compressed = name.ends_with(".jsonl.zst");
                if !name.starts_with("rollout-") || !(compressed || name.ends_with(".jsonl")) {
                    continue;
                }
                let Some(meta) = read_meta(&file.path, compressed) else {
                    unreadable += 1;
                    continue;
                };
                let Some(folder) = project.locate(&meta.cwd) else {
                    continue;
                };
                if is_excluded(project, &folder, excluded) {
                    other_worktree += 1;
                    continue;
                }
                let id = meta.id.to_string();
                let relative = format!("{top}/{}", file.relative.trim_end_matches(".zst"));
                if !valid_place(&relative, &id) {
                    unreadable += 1;
                    continue;
                }
                if out.sessions.iter().any(|s| s.id == id) {
                    continue;
                }
                let Ok((activity, size)) = read_activity(&file.path, compressed) else {
                    unreadable += 1;
                    continue;
                };
                out.sessions.push(Session {
                    id,
                    folder,
                    first_activity: activity.first,
                    last_activity: activity.last,
                    messages: activity.messages,
                    malformed_lines: activity.malformed,
                    size,
                    extra_files: 0,
                    may_be_running: changed_recently(modified(&file.metadata)),
                    files: vec![AgentFile {
                        path: format!("{PLACE}{relative}"),
                        size,
                        source: file.path,
                        compressed,
                    }],
                });
            }
        }
        let chats = |n| count(n, "Codex chat", "Codex chats");
        if unreadable > 0 {
            out.warn(
                WarningCode::SessionUnreadable,
                format!(
                    "{} could not be read, so it is unknown which project they belong to.",
                    chats(unreadable)
                ),
            );
        }
        if other_worktree > 0 {
            out.warn(
                WarningCode::SessionOtherWorktree,
                format!(
                    "{} from other Git worktrees not included.",
                    chats(other_worktree)
                ),
            );
        }
        Ok(out.finish())
    }
}
