use std::io::{self, Write};

use carryon_core::agent::{Discovery, Session};
use carryon_core::git::GitState;
use carryon_core::runtime::{Runtime, Runtimes};
use carryon_core::scan::ScanReport;
use carryon_core::warning::Warning;

const SHOWN: usize = 10;

/// File and branch names can hold terminal control codes. Show them escaped.
pub fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        // Also the characters that reorder text on screen.
        let reorders = matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
        if (c.is_control() && c != '\n') || reorders {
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

pub fn scan(out: &mut impl Write, report: &ScanReport) -> io::Result<()> {
    writeln!(out, "Project  {}", name(&report.project.name))?;
    let root = report.project.root.to_string_lossy();
    writeln!(out, "         {}", name(&root))?;
    if let Some(state) = &report.git {
        git(out, state)?;
    }
    for found in &report.agents {
        agent(out, found)?;
    }
    writeln!(out, "\nEnv files (values are never shown)")?;
    if report.env_files.is_empty() {
        writeln!(out, "  none")?;
    }
    for file in &report.env_files {
        writeln!(out, "  {}  {}", name(&file.path), size(file.size))?;
    }
    runtimes(out, &report.runtimes)?;
    let total = size(report.estimated_size);
    writeln!(out, "\nEstimated size  {total} before compression")?;
    warnings(out, &report.warnings)
}

fn git(out: &mut impl Write, state: &GitState) -> io::Result<()> {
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
        }
        None => {
            let commits = plural(state.unpushed_commits, "commit", "commits");
            writeln!(out, "  Remote     none, so all history is included")?;
            writeln!(out, "  History    {commits}")?;
        }
    }
    for (label, files) in [
        ("Staged   ", &state.staged),
        ("Unstaged ", &state.unstaged),
        ("Untracked", &state.untracked),
    ] {
        writeln!(
            out,
            "  {label}  {}",
            plural(files.len() as u64, "file", "files")
        )?;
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

fn runtimes(out: &mut impl Write, found: &Runtimes) -> io::Result<()> {
    if found.required.is_empty() && found.installs.is_empty() {
        return Ok(());
    }
    let label = |runtime| match runtime {
        Runtime::Node => "Node  ",
        Runtime::Python => "Python",
    };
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
