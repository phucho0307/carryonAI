use std::collections::BTreeMap;
use std::io::{self, Write};

use carryon_core::agent::{AgentKind, Discovery, Session};
use carryon_core::apply::Stage;
use carryon_core::envfiles::ProjectFile;
use carryon_core::git::GitState;
use carryon_core::manifest::{EntryKind, Manifest};
use carryon_core::pack::{PackPlan, PackReport};
use carryon_core::runtime::{Runtime, Runtimes};
use carryon_core::scan::ScanReport;
use carryon_core::undo::Undo;
use carryon_core::unpack::{ChatAction, CodePlan, FileAction, LibraryAction, UnpackPlan};
use carryon_core::warning::Warning;
use carryon_core::{APP_NAME, BUNDLE_EXTENSION};

const SHOWN: usize = 10;

/// File and branch names can hold terminal control codes. Show them escaped.
pub fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        // Also the characters that are invisible or reorder text on screen.
        let hidden = matches!(c, '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}');
        if (c.is_control() && c != '\n') || hidden {
            out.extend(c.escape_unicode());
        } else {
            out.push(c);
        }
    }
    out
}

/// For names inside a line, where a line break would fake more output.
fn name(text: &str) -> String {
    clean(text).replace('\n', "\\n")
}

pub fn size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1000 {
        return format!("{bytes} B");
    }
    #[allow(clippy::cast_precision_loss)]
    let mut value = bytes as f64 / 1000.0;
    let mut unit = 0;
    while value >= 999.95 && unit + 1 < UNITS.len() {
        value /= 1000.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

fn plural(n: u64, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// What a pack will hold.
pub fn plan(out: &mut impl Write, plan: &PackPlan) -> io::Result<()> {
    scan(out, &plan.report)
}

pub fn packed(out: &mut impl Write, report: &PackReport) -> io::Result<()> {
    let path = name(&report.path.to_string_lossy());
    writeln!(out, "\nCreated {path} ({})", size(report.size))?;
    if report.inside_project {
        writeln!(
            out,
            "It is inside the project, so take care not to commit it."
        )?;
    }
    Ok(())
}

/// What an unpack will change.
pub fn unpack_plan(out: &mut impl Write, manifest: &Manifest, plan: &UnpackPlan) -> io::Result<()> {
    let source = &manifest.source;
    let made = manifest.created_at.strftime("%Y-%m-%d %H:%M UTC");
    writeln!(
        out,
        "From     {} ({}), packed {made}",
        name(&source.project_path),
        name(&source.os)
    )?;
    let new = if plan.creates_target { " (new)" } else { "" };
    writeln!(
        out,
        "To       {}{new}",
        name(&plan.target.to_string_lossy())
    )?;

    writeln!(out, "\nCode")?;
    let branch = match &plan.branch {
        Some(branch) => format!("branch {}", name(branch)),
        None => "a commit without a branch".into(),
    };
    match &plan.code {
        CodePlan::LeftOut => writeln!(out, "  left alone")?,
        CodePlan::Clone { remote } => {
            writeln!(out, "  clone {}", name(&remote.url))?;
            writeln!(out, "  This is the only step that uses the network.")?;
        }
        CodePlan::Restore => writeln!(out, "  restore the history from the file")?,
        CodePlan::NewRepository => writeln!(out, "  start a repository without commits")?,
        CodePlan::AlreadyThere => writeln!(out, "  already the same")?,
        CodePlan::KeepNewer => writeln!(out, "  left alone, because it is newer here")?,
        CodePlan::Update {
            commits,
            changes,
            leaves,
        } => {
            match commits {
                Some(n) => writeln!(out, "  add {}", plural(*n, "new commit", "new commits"))?,
                None => writeln!(out, "  add many new commits")?,
            }
            if *changes {
                writeln!(out, "  bring over changes that are not committed")?;
            }
            if let Some(leaves) = leaves {
                writeln!(out, "  leave {} and switch to {branch}", name(leaves))?;
            }
        }
    }
    if !matches!(
        plan.code,
        CodePlan::LeftOut | CodePlan::AlreadyThere | CodePlan::KeepNewer
    ) {
        writeln!(out, "  put {branch} in place")?;
    }

    for (title, kind) in [
        ("New files", EntryKind::Untracked),
        ("Env files (values are never shown)", EntryKind::Env),
        ("Files that Git ignores", EntryKind::Included),
        (
            "Claude Code memory, which guides new chats",
            EntryKind::Memory,
        ),
    ] {
        let files: Vec<_> = plan.files.iter().filter(|f| f.kind == kind).collect();
        if files.is_empty() {
            continue;
        }
        writeln!(out, "\n{title}")?;
        for file in files.iter().take(SHOWN) {
            let action = match file.action {
                FileAction::Add => "add",
                FileAction::AlreadyThere => "same",
                FileAction::KeepYours => "keep yours",
                FileAction::Replace => "replace",
            };
            writeln!(out, "  {action:<10}  {}", name(&file.path))?;
        }
        if files.len() > SHOWN {
            writeln!(out, "  and {} more", files.len() - SHOWN)?;
        }
    }

    if !plan.libraries.is_empty() {
        writeln!(out, "\nLibraries")?;
    }
    for library in plan.libraries.iter().take(SHOWN) {
        let action = match library.action {
            LibraryAction::Add => "add",
            LibraryAction::AlreadyThere => "same",
            LibraryAction::KeepYours => "keep yours",
            LibraryAction::Replace => "replace",
            LibraryAction::WrongSystem => "leave out",
        };
        let files = plural(library.files as u64, "file", "files");
        let size = size(library.size);
        writeln!(
            out,
            "  {action:<10}  {}  {files}  {size}",
            name(&library.path)
        )?;
    }
    if plan.libraries.len() > SHOWN {
        writeln!(out, "  and {} more", plan.libraries.len() - SHOWN)?;
    }
    if !plan.folders.is_empty() {
        let folders = plural(plan.folders.len() as u64, "empty folder", "empty folders");
        writeln!(out, "\nAlso {folders}")?;
    }

    if !plan.chats.is_empty() {
        writeln!(out, "\nChats")?;
    }
    for chat in plan.chats.iter().take(SHOWN) {
        let action = match &chat.action {
            ChatAction::Add => "add".into(),
            ChatAction::AlreadyThere => "same".into(),
            ChatAction::Update => "add its newer messages".into(),
            ChatAction::KeepNewer => "keep yours, it is newer".into(),
            ChatAction::AddCopy { new_id } => {
                format!("changed on both computers, add as {new_id}")
            }
            ChatAction::HasCopy { new_id } => {
                format!("changed on both computers, already here as {new_id}")
            }
        };
        writeln!(out, "  {}  {}  {action}", chat.agent, chat.id)?;
    }
    if plan.chats.len() > SHOWN {
        writeln!(out, "  and {} more", plan.chats.len() - SHOWN)?;
    }

    let tools = Runtimes {
        required: plan.required.clone(),
        installs: plan.installs.clone(),
        installed: Vec::new(),
    };
    if tools.required.is_empty() && tools.installs.is_empty() && !plan.other_computer.is_empty() {
        writeln!(out, "\nTools")?;
    }
    runtimes(out, &tools)?;
    for i in &plan.other_computer {
        let version = name(&i.version);
        writeln!(
            out,
            "  {}  {version} on the other computer",
            label(i.runtime)
        )?;
    }
    if !plan.missing_programs.is_empty() {
        let missing = plan.missing_programs.join(", ");
        writeln!(out, "  Not found on this computer: {}", name(&missing))?;
    }
    warnings(out, &plan.warnings)
}

pub fn stage(stage: Stage) -> &'static str {
    match stage {
        Stage::Preparing => "Checking the changes...",
        Stage::Cloning => "Cloning the repository...",
        Stage::Writing => "Putting everything in place...",
        Stage::Finishing => "Finishing...",
    }
}

/// What to do after an unpack.
pub fn unpacked(out: &mut impl Write, plan: &UnpackPlan, id: &str) -> io::Result<()> {
    writeln!(out, "\nDone. Everything is in:")?;
    writeln!(out, "  {}", name(&plan.target.to_string_lossy()))?;
    if !plan.installs.is_empty() {
        writeln!(out, "\nInstall what the project needs. Run in that folder:")?;
        for install in &plan.installs {
            let folder = match install.folder.as_str() {
                "" => String::new(),
                folder => format!("   (in {})", name(folder)),
            };
            writeln!(out, "  {}{folder}", name(&install.command.join(" ")))?;
        }
    }
    if !plan.chats.is_empty() {
        writeln!(out, "\nContinue a chat. Run in that folder:")?;
        for chat in plan.chats.iter().take(SHOWN) {
            let command = match chat.agent {
                AgentKind::ClaudeCode => "claude --resume",
                AgentKind::Codex => "codex resume",
            };
            let folder = match chat.folder.as_str() {
                "" => String::new(),
                folder => format!("   (in {})", name(folder)),
            };
            writeln!(out, "  {command} {}{folder}", chat.resume_id())?;
        }
        if plan.chats.len() > SHOWN {
            writeln!(out, "  and {} more", plan.chats.len() - SHOWN)?;
        }
    }
    writeln!(out, "\nTo take everything back:\n  {APP_NAME} undo {id}")?;
    writeln!(
        out,
        "\nThe .{BUNDLE_EXTENSION} file still holds your chats and env values. Delete it when you \
         no longer need it."
    )
}

/// What an undo will change.
pub fn undo_plan(out: &mut impl Write, undo: &Undo) -> io::Result<()> {
    let made = undo.created_at.strftime("%Y-%m-%d %H:%M UTC");
    let target = name(&undo.target.to_string_lossy());
    writeln!(out, "Unpacked {made} into {target}")?;
    if undo.interrupted {
        writeln!(out, "It was interrupted, so it may be only partly there.")?;
    }
    writeln!(out)?;
    if undo.deletes_project {
        writeln!(out, "  delete the folder {target}, which the unpack made")?;
    }
    if undo.reverts_code {
        writeln!(out, "  put the code and its branches back")?;
    }
    for (action, paths) in [("delete", &undo.deletes), ("restore", &undo.restores)] {
        for path in paths.iter().take(SHOWN) {
            writeln!(out, "  {action:<7}  {}", name(&path.to_string_lossy()))?;
        }
        if paths.len() > SHOWN {
            writeln!(out, "  {action:<7}  {} more", paths.len() - SHOWN)?;
        }
    }
    Ok(())
}

pub fn scan(out: &mut impl Write, report: &ScanReport) -> io::Result<()> {
    writeln!(out, "Project  {}", name(&report.project.name))?;
    let root = report.project.root.to_string_lossy();
    writeln!(out, "         {}", name(&root))?;
    if let Some(state) = &report.git {
        git(out, state, report.full_history)?;
    }
    files(out, "New files", &report.untracked_files)?;
    for found in &report.agents {
        agent(out, found)?;
    }
    files(out, "Env files (values are never shown)", &report.env_files)?;
    ignored(out, &report.included_files)?;
    if !report.libraries.is_empty() {
        writeln!(out, "\nLibraries")?;
        for library in report.libraries.iter().take(SHOWN) {
            let files = plural(library.files as u64, "file", "files");
            let size = size(library.size);
            writeln!(out, "  {}  {files}  {size}", name(&library.path))?;
        }
        if report.libraries.len() > SHOWN {
            writeln!(out, "  and {} more", report.libraries.len() - SHOWN)?;
        }
    }
    if !report.empty_folders.is_empty() {
        let folders = report.empty_folders.len() as u64;
        let folders = plural(folders, "empty folder", "empty folders");
        writeln!(out, "\nAlso {folders}")?;
    }
    runtimes(out, &report.runtimes)?;
    let total = size(report.estimated_size);
    writeln!(out, "\nEstimated size  {total} before compression")?;
    warnings(out, &report.warnings)
}

fn files(out: &mut impl Write, title: &str, files: &[ProjectFile]) -> io::Result<()> {
    if files.is_empty() {
        return Ok(());
    }
    writeln!(out, "\n{title}")?;
    for file in files.iter().take(SHOWN) {
        writeln!(out, "  {}  {}", name(&file.path), size(file.size))?;
    }
    if files.len() > SHOWN {
        writeln!(out, "  and {} more", files.len() - SHOWN)?;
    }
    Ok(())
}

/// Files that Git ignores can be many, so they are added up by folder.
fn ignored(out: &mut impl Write, all: &[ProjectFile]) -> io::Result<()> {
    let title = "Files that Git ignores";
    if all.len() <= SHOWN {
        return files(out, title, all);
    }
    let mut folders: BTreeMap<&str, (u64, u64)> = BTreeMap::new();
    for file in all {
        let top = file.path.split_inclusive('/').next().unwrap_or_default();
        let sum = folders.entry(top).or_default();
        sum.0 += 1;
        sum.1 += file.size;
    }
    writeln!(out, "\n{title}")?;
    // All of them, because this is where forgotten secrets are.
    for (folder, (count, bytes)) in folders {
        let files = match folder.ends_with('/') {
            true => format!("{}  ", plural(count, "file", "files")),
            false => String::new(),
        };
        writeln!(out, "  {}  {files}{}", name(folder), size(bytes))?;
    }
    Ok(())
}

fn git(out: &mut impl Write, state: &GitState, full_history: bool) -> io::Result<()> {
    writeln!(out, "\nCode")?;
    match (&state.branch, &state.head) {
        (Some(branch), Some(head)) => {
            writeln!(out, "  Branch     {} at {:.10}", name(branch), head)?;
        }
        (Some(branch), None) => writeln!(out, "  Branch     {} (no commits)", name(branch))?,
        (None, Some(head)) => writeln!(out, "  Commit     {head:.10} (no branch)")?,
        (None, None) => {}
    }
    match &state.remote {
        Some(remote) => {
            writeln!(out, "  Remote     {}", name(&remote.url))?;
            let commits = plural(state.unpushed_commits, "commit", "commits");
            let since = format!("since the last fetch of {}", name(&remote.name));
            writeln!(out, "  Unpushed   {commits} ({since})")?;
            if full_history {
                writeln!(out, "  History    every branch and tag")?;
            }
        }
        None => {
            let commits = plural(state.unpushed_commits, "commit", "commits");
            writeln!(out, "  Remote     none, so all history is included")?;
            writeln!(out, "  History    {commits}")?;
        }
    }
    for (label, files) in [("Staged   ", &state.staged), ("Unstaged ", &state.unstaged)] {
        let files = plural(files.len() as u64, "file", "files");
        writeln!(out, "  {label}  {files}")?;
    }
    Ok(())
}

fn agent(out: &mut impl Write, found: &Discovery) -> io::Result<()> {
    let total = plural(found.sessions.len() as u64, "chat", "chats");
    writeln!(out, "\n{}  {total}", found.agent)?;
    for session in found.sessions.iter().take(SHOWN) {
        writeln!(out, "  {}", describe(session))?;
    }
    if found.sessions.len() > SHOWN {
        writeln!(out, "  and {} more", found.sessions.len() - SHOWN)?;
    }
    if !found.memory.is_empty() {
        let files = plural(found.memory.len() as u64, "memory file", "memory files");
        writeln!(out, "  {files}, which guide new chats:")?;
        for file in &found.memory {
            let short = file.path.rsplit("/memory/").next().unwrap_or(&file.path);
            writeln!(out, "    {}", name(short))?;
        }
    }
    Ok(())
}

fn describe(session: &Session) -> String {
    let date = session.last_activity.map_or_else(
        || "unknown date    ".into(),
        |t| t.strftime("%Y-%m-%d %H:%M").to_string(),
    );
    let messages = plural(session.messages, "message", "messages");
    let mut line = format!("{}  {date}  {messages}  {}", session.id, size(session.size));
    if !session.folder.is_empty() {
        line.push_str(&format!("  in {}", name(&session.folder)));
    }
    line
}

fn label(runtime: Runtime) -> &'static str {
    match runtime {
        Runtime::Node => "Node  ",
        Runtime::Python => "Python",
    }
}

fn runtimes(out: &mut impl Write, found: &Runtimes) -> io::Result<()> {
    if found.required.is_empty() && found.installs.is_empty() {
        return Ok(());
    }
    writeln!(out, "\nTools")?;
    for r in &found.installed {
        writeln!(
            out,
            "  {}  {} on this computer",
            label(r.runtime),
            r.version
        )?;
    }
    for r in &found.required {
        let (version, source) = (name(&r.version), name(&r.source));
        writeln!(out, "  {}  {version} wanted by {source}", label(r.runtime))?;
    }
    for i in &found.installs {
        let command = i.command.join(" ");
        let folder = match i.folder.as_str() {
            "" => String::new(),
            folder => format!(" in {}", name(folder)),
        };
        writeln!(
            out,
            "  {}  install with: {command}{folder}",
            label(i.runtime)
        )?;
    }
    Ok(())
}

pub fn warnings(out: &mut impl Write, warnings: &[Warning]) -> io::Result<()> {
    if warnings.is_empty() {
        return Ok(());
    }
    writeln!(out, "\nWarnings")?;
    for warning in warnings {
        writeln!(out, "  ! {}", name(&warning.message))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_terminal_codes() {
        assert_eq!(clean("a\u{1b}[2Jb"), "a\\u{1b}[2Jb");
        assert_eq!(clean("a\u{202e}b"), "a\\u{202e}b");
        assert_eq!(name("a\nb é"), "a\\nb é");
    }

    #[test]
    fn formats_sizes() {
        assert_eq!(size(999), "999 B");
        assert_eq!(size(1500), "1.5 KB");
        assert_eq!(size(999_990), "1.0 MB");
        assert_eq!(size(2_000_000_000), "2.0 GB");
    }
}
