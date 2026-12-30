//! Remote URLs come from a repository on one side and from an untrusted bundle
//! on the other, so both sides use this one strict check.

/// Returns the URL without credentials, or `None` when it is not a plain
/// `https`, `ssh`, or `user@host:path` address.
pub fn sanitize(url: &str) -> Option<String> {
    if url.starts_with('-') || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    if let Some(rest) = strip_scheme(url, "https://") {
        let (authority, path) = split_authority(rest)?;
        let host = authority.rsplit('@').next()?;
        valid_host(host).then_some(())?;
        // A query or fragment can carry a token and is never needed to clone.
        let path = path.split(['?', '#']).next()?;
        return (path.len() > 1).then(|| format!("https://{host}{path}"));
    }
    if let Some(rest) = strip_scheme(url, "ssh://") {
        let (authority, path) = split_authority(rest)?;
        let (user, host) = split_user(authority)?;
        valid_host(host).then_some(())?;
        return (path.len() > 1).then(|| format!("ssh://{user}{host}{path}"));
    }
    if url.contains("://") || url.contains("::") {
        return None;
    }
    let (authority, path) = url.split_once(':')?;
    let (user, host) = split_user(authority)?;
    let valid = !user.is_empty()
        && valid_host(host)
        && !host.contains(':')
        && !path.is_empty()
        && !path.starts_with('-');
    valid.then(|| format!("{user}{host}:{path}"))
}

fn strip_scheme<'a>(url: &'a str, scheme: &str) -> Option<&'a str> {
    let head = url.get(..scheme.len())?;
    head.eq_ignore_ascii_case(scheme)
        .then(|| &url[scheme.len()..])
}

fn split_authority(rest: &str) -> Option<(&str, &str)> {
    let slash = rest.find('/')?;
    Some(rest.split_at(slash))
}

/// Splits `user:password@host` into `user@` and `host`, dropping the password.
fn split_user(authority: &str) -> Option<(String, &str)> {
    let Some((user, host)) = authority.rsplit_once('@') else {
        return Some((String::new(), authority));
    };
    let user = user.split(':').next()?;
    let valid = !user.is_empty()
        && !user.starts_with('-')
        && user
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c));
    valid.then(|| (format!("{user}@"), host))
}

/// A host name or address with an optional port.
fn valid_host(host: &str) -> bool {
    let (name, port) = match host.strip_prefix('[') {
        Some(rest) => match rest.split_once(']') {
            Some((address, port)) => {
                let valid = address.chars().all(|c| c.is_ascii_hexdigit() || c == ':');
                if !valid || address.is_empty() {
                    return false;
                }
                (
                    "v6",
                    port.strip_prefix(':').or(port.is_empty().then_some("0")),
                )
            }
            None => return false,
        },
        None => match host.split_once(':') {
            Some((name, port)) => (name, Some(port)),
            None => (host, Some("0")),
        },
    };
    !name.is_empty()
        && !name.starts_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
        && port.is_some_and(|p| p.parse::<u16>().is_ok())
}

#[cfg(test)]
mod tests {
    use super::sanitize;

    #[test]
    fn keeps_safe_urls() {
        for url in [
            "https://github.com/a/b.git",
            "https://git.example.com:8443/a/b",
            "ssh://git@example.com:22/a/b.git",
            "ssh://example.com/a",
            "git@github.com:a/b.git",
            "https://[::1]:8443/a",
        ] {
            assert_eq!(sanitize(url).as_deref(), Some(url));
        }
    }

    #[test]
    fn removes_credentials() {
        for (url, expected) in [
            ("https://me:s3cret@github.com/a/b", "https://github.com/a/b"),
            ("https://s3cret@github.com/a/b", "https://github.com/a/b"),
            ("https://a@b:s3cret@github.com/a", "https://github.com/a"),
            ("HTTPS://s3cret@github.com/a", "https://github.com/a"),
            (
                "https://github.com/a?token=s3cret#x",
                "https://github.com/a",
            ),
            ("ssh://git:s3cret@host/a", "ssh://git@host/a"),
        ] {
            assert_eq!(sanitize(url).as_deref(), Some(expected));
        }
    }

    #[test]
    fn rejects_everything_else() {
        for url in [
            "",
            "-u",
            "--upload-pack=x",
            "ext::sh -c x",
            "ext::sh",
            "file:///etc",
            "http://example.com/a",
            "git://example.com/a",
            "/srv/repo.git",
            "../repo",
            r"C:\repo",
            "C:/repo",
            "host:path",
            "ssh://-oProxyCommand=x/a",
            "ssh://git@-oProxyCommand=x/a",
            "-o@host:path",
            "git@-host:path",
            "git@host:-path",
            "git@host:",
            "https://",
            "https://host",
            "https://host/",
            "https:///path",
            "https://ho st/a",
            "https://host/a\nb",
            "https://host:port/a",
            "https://user@/a",
        ] {
            assert_eq!(sanitize(url), None, "{url}");
        }
    }
}
