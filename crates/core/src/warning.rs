use serde::Serialize;

/// A stable identifier for each kind of warning, for scripts and other front ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum WarningCode {
    NotARepository,
    GitUnavailable,
    GitOperationInProgress,
    UnmergedFiles,
    Submodules,
    LfsChanges,
    Stashes,
    HiddenChanges,
    RemoteNotTransferable,
    OtherBranchesUnpushed,
    TrackedEnvChanged,
    FileSkipped,
    LibrarySkipped,
    SessionMayBeRunning,
    SessionMalformedLines,
    SessionUnreadable,
    SessionNotConfirmed,
    SessionOtherWorktree,
    SessionFilesSkipped,
    MemorySkipped,
    ChatsMayHoldSecrets,
    LoginSkipped,
    LocalSettingsSkipped,
    PatternMatchedNothing,
    EnvNotIgnored,
    CanRunCommands,
    KeptYours,
    BranchKept,
    OtherVersion,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Warning {
    pub code: WarningCode,
    pub message: String,
}

impl Warning {
    pub(crate) fn new(code: WarningCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// `1 file`, `2 files`.
pub(crate) fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// A short, readable list that never grows without bound.
pub(crate) fn list(items: &[String]) -> String {
    const SHOWN: usize = 5;
    let mut out = items
        .iter()
        .take(SHOWN)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if items.len() > SHOWN {
        out.push_str(&format!(" and {} more", items.len() - SHOWN));
    }
    out
}
