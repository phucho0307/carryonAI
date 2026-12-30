//! Path text from another computer cannot be handled with `std::path`, which
//! only understands the current system. These helpers work on strings instead.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PathStyle {
    Unix,
    Windows,
}

impl PathStyle {
    pub const fn host() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else {
            Self::Unix
        }
    }

    fn split(self, path: &str) -> Vec<&str> {
        let is_separator = |c: char| c == '/' || (self == Self::Windows && c == '\\');
        path.split(is_separator)
            .filter(|c| !c.is_empty() && *c != ".")
            .collect()
    }

    pub(crate) fn is_absolute(self, path: &str) -> bool {
        match self {
            Self::Unix => path.starts_with('/'),
            Self::Windows => {
                let b = path.as_bytes();
                path.starts_with(r"\\")
                    || (b.len() >= 3
                        && b[0].is_ascii_alphabetic()
                        && b[1] == b':'
                        && matches!(b[2], b'\\' | b'/'))
            }
        }
    }

    /// Adds a relative path with `/` separators to a folder.
    pub(crate) fn join(self, root: &str, relative: &str) -> String {
        let separator = match self {
            Self::Unix => '/',
            Self::Windows => '\\',
        };
        let mut out = root.to_owned();
        for part in relative.split('/').filter(|p| !p.is_empty()) {
            if !out.ends_with(separator) {
                out.push(separator);
            }
            out.push_str(part);
        }
        out
    }

    fn same_component(self, a: &str, b: &str) -> bool {
        match self {
            Self::Unix => a == b,
            Self::Windows => a.to_lowercase() == b.to_lowercase(),
        }
    }
}

/// Removes the `\\?\` prefix that Windows adds to canonical drive paths.
pub fn strip_verbatim(path: &str) -> &str {
    match path.strip_prefix(r"\\?\") {
        Some(rest) if PathStyle::Windows.is_absolute(rest) => rest,
        _ => path,
    }
}

/// The location of `path` inside `root`, with `/` separators, or `None` when it
/// is somewhere else. Whole components are compared, so `/work/app2` is not
/// inside `/work/app`. The root itself gives an empty string.
pub fn relative_to(root: &str, path: &str, style: PathStyle) -> Option<String> {
    let (root, path) = (strip_verbatim(root), strip_verbatim(path));
    if !style.is_absolute(root) || !style.is_absolute(path) {
        return None;
    }
    let (root, path) = (style.split(root), style.split(path));
    if path.contains(&"..") || root.contains(&"..") || path.len() < root.len() {
        return None;
    }
    let (head, tail) = path.split_at(root.len());
    head.iter()
        .zip(&root)
        .all(|(a, b)| style.same_component(a, b))
        .then(|| tail.join("/"))
}

const MAX_ENCODED: usize = 200;

/// The folder name Claude Code uses for a project path. Verified against
/// Claude Code 2.1.358: each UTF-16 unit that is not an ASCII letter or digit
/// becomes `-`. Names over 200 characters are cut and get a hash of the path.
///
/// This cannot be reversed, so never try to turn a folder name into a path.
pub fn encode_project_path(path: &str) -> String {
    let mut encoded = String::with_capacity(path.len());
    for c in path.chars() {
        if c.is_ascii_alphanumeric() {
            encoded.push(c);
        } else {
            encoded.extend(std::iter::repeat_n('-', c.len_utf16()));
        }
    }
    if encoded.len() > MAX_ENCODED {
        encoded.truncate(MAX_ENCODED);
        encoded.push('-');
        encoded.push_str(&path_hash(path));
    }
    encoded
}

/// Whether a folder name could belong to `root` or a folder inside it. Only a
/// first filter: the caller must confirm with the path inside the transcript.
pub(crate) fn may_be_inside(folder: &str, root: &str) -> bool {
    let encoded = encode_project_path(root);
    let prefix = &encoded[..encoded.len().min(MAX_ENCODED)];
    // Windows and macOS can report the same path with different letter case.
    folder.len() >= prefix.len()
        && folder.is_char_boundary(prefix.len())
        && folder[..prefix.len()].eq_ignore_ascii_case(prefix)
        && (folder.len() == prefix.len() || folder.as_bytes()[prefix.len()] == b'-')
}

fn path_hash(path: &str) -> String {
    let hash = path.encode_utf16().fold(0i32, |h, unit| {
        h.wrapping_mul(31).wrapping_add(i32::from(unit))
    });
    let mut n = hash.unsigned_abs();
    let mut digits = Vec::new();
    loop {
        digits.push(char::from_digit(n % 36, 36).unwrap_or('0'));
        n /= 36;
        if n == 0 {
            break;
        }
    }
    digits.iter().rev().collect()
}

/// `%20` becomes a space. `None` when the result is not text.
pub(crate) fn percent_decode(text: &str) -> Option<String> {
    let mut out = Vec::with_capacity(text.len());
    let mut rest = text.bytes();
    while let Some(byte) = rest.next() {
        if byte == b'%' {
            let digit = |b: Option<u8>| char::from(b?).to_digit(16);
            let value = digit(rest.next())? * 16 + digit(rest.next())?;
            out.push(u8::try_from(value).ok()?);
        } else {
            out.push(byte);
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use PathStyle::{Unix, Windows};

    fn rel(root: &str, path: &str, style: PathStyle) -> Option<String> {
        relative_to(root, path, style)
    }

    #[test]
    fn matches_whole_components() {
        assert_eq!(rel("/work/app", "/work/app", Unix).as_deref(), Some(""));
        assert_eq!(
            rel("/work/app/", "/work/app/a/b", Unix).as_deref(),
            Some("a/b")
        );
        assert_eq!(rel("/work/app", "/work/app2", Unix), None);
        assert_eq!(rel("/work/app", "/work", Unix), None);
        assert_eq!(rel("/work/app", "/Work/app", Unix), None);
        assert_eq!(rel("/work/app", "/work/app/../other", Unix), None);
        assert_eq!(rel("/work/app", "work/app", Unix), None);
        assert_eq!(rel("/a b/ü", "/a b/ü/x y", Unix).as_deref(), Some("x y"));
    }

    #[test]
    fn understands_windows_paths_on_every_system() {
        let root = r"C:\Users\Ann\app";
        assert_eq!(
            rel(root, r"c:\users\ann\app\src\ui", Windows).as_deref(),
            Some("src/ui")
        );
        assert_eq!(
            rel(root, "C:/Users/Ann/app/src", Windows).as_deref(),
            Some("src")
        );
        assert_eq!(rel(root, r"C:\Users\Ann\app2", Windows), None);
        assert_eq!(rel(root, r"D:\Users\Ann\app", Windows), None);
        assert_eq!(
            rel(r"\\?\C:\Users\Ann\app", root, Windows).as_deref(),
            Some("")
        );
        // On Unix a backslash is an ordinary character.
        assert_eq!(rel("/a", r"/a\b", Unix), None);
    }

    #[test]
    fn encodes_like_claude_code() {
        assert_eq!(
            encode_project_path("/home/user/carryonAI"),
            "-home-user-carryonAI"
        );
        assert_eq!(
            encode_project_path("/t/tmp.X/My app_é.v2"),
            "-t-tmp-X-My-app---v2"
        );
        assert_eq!(encode_project_path("/x😀y"), "-x--y");
        assert_eq!(encode_project_path(r"C:\work\app"), "C--work-app");
    }

    #[test]
    fn encodes_long_paths_like_claude_code() {
        // Recorded from a real Claude Code 2.1.358 run.
        let path = format!(
            "/tmp/claude-0/s/601714080103/scratchpad/tmp.yCNX68zSMB/long/{}",
            ["abcdefghi"; 22].join("/")
        );
        let encoded = encode_project_path(&path);
        assert_eq!(encoded.len(), 207);
        assert!(encoded.ends_with("-bnkrj9"));
        assert!(may_be_inside(&encoded, &path));
        assert!(may_be_inside(
            &encode_project_path(&format!("{path}/sub")),
            &path
        ));
    }

    #[test]
    fn decodes_addresses() {
        assert_eq!(percent_decode("/a%20b/%C3%BC").as_deref(), Some("/a b/ü"));
        for bad in ["%", "%2", "%zz", "%ff"] {
            assert_eq!(percent_decode(bad), None, "{bad}");
        }
    }

    #[test]
    fn folder_filter_is_only_a_first_pass() {
        assert!(may_be_inside("-work-app", "/work/app"));
        assert!(may_be_inside("-work-app-sub", "/work/app"));
        assert!(may_be_inside("c--Work-app", r"C:\work\app"));
        assert!(!may_be_inside("-work-app2", "/work/app"));
        assert!(!may_be_inside("-work", "/work/app"));
        assert!(!may_be_inside("-work-apé", "/work/app"));
    }
}
