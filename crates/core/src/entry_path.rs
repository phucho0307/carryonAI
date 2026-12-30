//! Rules for file names inside a bundle. The same rules are used when packing
//! and when opening a bundle from someone else, so that every bundle this tool
//! makes can be opened on every system.

use unicode_normalization::UnicodeNormalization;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PathProblem {
    #[error("is empty or too long")]
    Length,
    #[error("is not a simple relative path")]
    NotRelative,
    #[error("has a character that some systems do not allow")]
    Character,
    #[error("ends with a dot or a space")]
    Ending,
    #[error("is a reserved name on Windows")]
    Reserved,
    #[error("looks like a Windows short name, which can stand for another file")]
    ShortName,
    #[error("is inside a .git folder")]
    GitFolder,
}

const MAX_LENGTH: usize = 4096;
const MAX_COMPONENT: usize = 255;

/// Checks a path with `/` separators.
pub fn check(path: &str) -> Result<(), PathProblem> {
    if path.is_empty() || path.len() > MAX_LENGTH {
        return Err(PathProblem::Length);
    }
    for part in path.split('/') {
        if matches!(part, "" | "." | "..") {
            return Err(PathProblem::NotRelative);
        }
        if part.len() > MAX_COMPONENT {
            return Err(PathProblem::Length);
        }
        if part
            .chars()
            .any(|c| c.is_control() || r#"\:*?"<>|"#.contains(c))
        {
            return Err(PathProblem::Character);
        }
        if part.ends_with(['.', ' ']) {
            return Err(PathProblem::Ending);
        }
        if is_reserved(part) {
            return Err(PathProblem::Reserved);
        }
        if is_git_folder(part) {
            return Err(PathProblem::GitFolder);
        }
        if is_short_name(part) {
            return Err(PathProblem::ShortName);
        }
    }
    Ok(())
}

/// Two paths with the same key are the same file on some systems, which ignore
/// letter case, the way accents are stored, or some invisible characters.
pub fn collision_key(path: &str) -> String {
    path.chars()
        .filter(|c| !is_ignored_on_macos(*c))
        .nfc()
        .collect::<String>()
        .to_lowercase()
        .nfc()
        .collect()
}

/// Windows treats these as devices, with any extension.
fn is_reserved(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or(part).trim_end();
    let stem = stem.to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let number = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"));
    number.is_some_and(|n| {
        let mut chars = n.chars();
        let first = chars.next();
        chars.next().is_none()
            && first.is_some_and(|c| c.is_ascii_digit() || matches!(c, '¹' | '²' | '³'))
    })
}

fn is_ignored_on_macos(c: char) -> bool {
    matches!(c, '\u{200c}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{206a}'..='\u{206f}' | '\u{feff}')
}

/// Also catches the names that macOS and Windows treat as `.git`.
fn is_git_folder(part: &str) -> bool {
    matches!(collision_key(part).as_str(), ".git" | "git~1")
}

/// Windows gives files a second name, such as `CLAUDE~1` for `.claude`.
fn is_short_name(part: &str) -> bool {
    let (stem, extension) = part.split_once('.').unwrap_or((part, ""));
    let number = stem.rsplit_once('~').map(|(_, number)| number);
    stem.chars().count() <= 8
        && extension.chars().count() <= 3
        && number.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::{PathProblem as P, check, collision_key};

    #[test]
    fn accepts_ordinary_names() {
        for path in [
            "a",
            "files/src/main.rs",
            "env/.env.local",
            "files/ü ñ/日本 語.txt",
            "files/.gitignore",
            "files/.github/x",
            "files/console.log",
            "files/com10",
            "files/a..b",
            "files/notes~",
            "files/~$letter.docx",
            "files/a long name~1.txt",
        ] {
            assert_eq!(check(path), Ok(()), "{path}");
        }
    }

    #[test]
    fn rejects_dangerous_names() {
        for (path, problem) in [
            ("", P::Length),
            ("/etc/passwd", P::NotRelative),
            ("../a", P::NotRelative),
            ("a/../b", P::NotRelative),
            ("a//b", P::NotRelative),
            ("a/", P::NotRelative),
            ("./a", P::NotRelative),
            (r"a\..\b", P::Character),
            ("C:/a", P::Character),
            ("a:stream", P::Character),
            ("a\0b", P::Character),
            ("a\nb", P::Character),
            ("a?", P::Character),
            ("a./b", P::Ending),
            ("a ", P::Ending),
            ("x/con", P::Reserved),
            ("NUL.txt", P::Reserved),
            ("aux .txt", P::Reserved),
            ("Lpt9.log", P::Reserved),
            ("com¹", P::Reserved),
            ("files/.git/hooks/pre-commit", P::GitFolder),
            ("files/.GIT/config", P::GitFolder),
            ("files/GIT~1/config", P::GitFolder),
            ("files/.g\u{200c}it/config", P::GitFolder),
            ("files/CLAUDE~1/x", P::ShortName),
            ("files/settin~1.jso", P::ShortName),
        ] {
            assert_eq!(check(path), Err(problem), "{path:?}");
        }
        assert_eq!(check(&"a".repeat(256)), Err(P::Length));
        assert_eq!(check(&"a/".repeat(3000)), Err(P::Length));
    }

    #[test]
    fn finds_names_that_are_the_same_file_elsewhere() {
        assert_eq!(collision_key("A/É"), collision_key("a/e\u{301}"));
        assert_eq!(collision_key("a\u{feff}b"), collision_key("AB"));
        assert_ne!(collision_key("a/b"), collision_key("a/c"));
    }
}
