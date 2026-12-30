//! Python environments. They cannot be moved, because they hold the full path
//! of the place where they were made. Instead, their exact list of packages is
//! packed, and the same ones are installed on the other computer.

use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::entry_path;
use crate::paths::percent_decode;

/// More than any real environment has.
const MAX_PACKAGES: usize = 5000;

/// An environment, such as `api/.venv`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Environment {
    pub path: String,
    /// The version of Python, such as `3.12.4`.
    pub python: String,
    pub packages: Vec<Package>,
    /// Folders in the project that are installed in place. Empty for the root.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub own: Vec<String>,
    /// Packages from another source than the usual one. Only their names are
    /// packed, because an address can hold a password.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub others: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Package {
    pub name: String,
    pub version: String,
}

impl Environment {
    /// The folder that it is in. Empty for the project root.
    pub(crate) fn folder(&self) -> &str {
        self.path.rsplit_once('/').map_or("", |(folder, _)| folder)
    }

    /// The same packages, for the same version of Python.
    pub(crate) fn is_like(&self, other: &Self) -> bool {
        // `Foo_Bar` and `foo-bar` are the same package.
        let names = |e: &Self| -> std::collections::BTreeSet<(String, String)> {
            let packages = e.packages.iter();
            packages
                .map(|p| {
                    let name = p.name.to_lowercase().replace(['_', '.'], "-");
                    (name, p.version.clone())
                })
                .collect()
        };
        self.main_version() == other.main_version()
            && self.own == other.own
            && names(self) == names(other)
    }

    /// Everything that is used in commands or paths later.
    pub(crate) fn is_valid(&self) -> bool {
        is_version(&self.python)
            && self.packages.len() <= MAX_PACKAGES
            && self
                .packages
                .iter()
                .all(|p| is_package_name(&p.name) && is_package_version(&p.version))
            && self.others.iter().all(|n| is_package_name(n))
            && self
                .own
                .iter()
                .all(|f| f.is_empty() || entry_path::check(f).is_ok())
    }

    /// The version without its last part. Packages work with all of these.
    pub(crate) fn main_version(&self) -> &str {
        main_version(&self.python)
    }
}

pub(crate) fn main_version(version: &str) -> &str {
    match version.match_indices('.').nth(1) {
        Some((end, _)) => &version[..end],
        None => version,
    }
}

/// Three numbers, such as `3.12.4`. This is used in web addresses.
pub(crate) fn is_version(text: &str) -> bool {
    let is_number =
        |p: &str| !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit());
    text.split('.').count() == 3 && text.split('.').all(is_number)
}

fn is_package_name(name: &str) -> bool {
    let is_end = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric());
    name.len() <= 200
        && is_end(name.chars().next())
        && is_end(name.chars().next_back())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

/// Without `+`, which marks versions that are not on the usual server.
fn is_package_version(version: &str) -> bool {
    version.len() <= 100
        && version.starts_with(|c: char| c.is_ascii_digit())
        && version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ".!-_".contains(c))
}

/// Reads an environment without running anything in it. `None` when it is of
/// a kind that is not known, such as Conda.
pub(crate) fn read(root: &Path, path: &str) -> Option<Environment> {
    let folder = root.join(path);
    if entry_path::check(path).is_err() || folder.join("conda-meta").exists() {
        return None;
    }
    let settings = read_start(&folder.join("pyvenv.cfg"))?;
    let python = settings.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        matches!(key.trim(), "version" | "version_info").then_some(())?;
        // Such as `3.12.4.final.0`.
        let numbers: Vec<&str> = value.trim().splitn(4, '.').take(3).collect();
        let last = numbers.get(2)?;
        let end = last.find(|c: char| !c.is_ascii_digit());
        let version = format!(
            "{}.{}.{}",
            numbers[0],
            numbers[1],
            &last[..end.unwrap_or(last.len())]
        );
        is_version(&version).then_some(version)
    })?;
    let mut out = Environment {
        path: path.to_owned(),
        packages: Vec::new(),
        own: Vec::new(),
        others: Vec::new(),
        python,
    };
    let main = out.main_version();
    let places = [
        folder.join(format!("lib/python{main}/site-packages")),
        folder.join("Lib/site-packages"),
    ];
    let packages = places.into_iter().find(|p| p.is_dir())?;
    for entry in fs::read_dir(packages).ok()?.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if let Some(own) = name
            .strip_suffix(".egg-link")
            .or_else(|| name.strip_suffix(".egg-info"))
        {
            let own = own.split('-').next().unwrap_or(own);
            if is_package_name(own) {
                out.others.push(own.to_owned());
            }
        } else if name.ends_with(".dist-info") {
            out.add(root, &entry.path());
        }
    }
    out.packages.sort();
    out.packages.dedup_by(|a, b| a.name == b.name);
    for list in [&mut out.own, &mut out.others] {
        list.sort();
        list.dedup();
    }
    out.is_valid().then_some(out)
}

impl Environment {
    fn add(&mut self, root: &Path, info: &Path) {
        let text = read_start(&info.join("METADATA")).unwrap_or_default();
        let field = |name: &str| {
            let lines = text.lines().take_while(|l| !l.trim().is_empty());
            let mut fields = lines.filter_map(|l| l.split_once(':'));
            let found = fields.find(|(n, _)| n.eq_ignore_ascii_case(name));
            found.map(|(_, value)| value.trim().to_owned())
        };
        let (Some(name), Some(version)) = (field("Name"), field("Version")) else {
            return;
        };
        if !is_package_name(&name) {
            return;
        }
        match fs::symlink_metadata(info.join("direct_url.json")) {
            Err(_) if is_package_version(&version) => self.packages.push(Package { name, version }),
            Ok(_) => match own_folder(root, info) {
                Some(folder) => self.own.push(folder),
                None => self.others.push(name),
            },
            Err(_) => self.others.push(name),
        }
    }
}

/// The folder in the project that a package was installed from in place.
fn own_folder(root: &Path, info: &Path) -> Option<String> {
    let json: serde_json::Value =
        serde_json::from_str(&read_start(&info.join("direct_url.json"))?).ok()?;
    if json["dir_info"]["editable"] != true {
        return None;
    }
    let path = json["url"].as_str()?.strip_prefix("file://")?;
    let path = percent_decode(path)?;
    // On Windows, the address is `/C:/folder`.
    let path = if cfg!(windows) {
        path.trim_start_matches('/').to_owned()
    } else {
        path
    };
    let folder = crate::project::canonical(Path::new(&path)).ok()?;
    let inside = folder.strip_prefix(root).ok()?.to_str()?.replace('\\', "/");
    (inside.is_empty() || entry_path::check(&inside).is_ok()).then_some(inside)
}

fn read_start(path: &Path) -> Option<String> {
    let is_file = fs::symlink_metadata(path).is_ok_and(|m| m.is_file());
    let mut out = Vec::new();
    let file = is_file.then(|| File::open(path).ok())??;
    file.take(64 * 1024).read_to_end(&mut out).ok()?;
    Some(String::from_utf8_lossy(&out).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_plain_names_and_versions() {
        for name in ["requests", "ruamel.yaml", "a", "Flask-SQLAlchemy", "x_1"] {
            assert!(is_package_name(name), "{name}");
        }
        for name in [
            "", "-r", "a b", "a@b", "a;b", "../a", "a/b", "a\nb", "a[b]", "é", "a-",
        ] {
            assert!(!is_package_name(name), "{name}");
        }
        for version in ["1", "1.0.0", "2024.1.post1", "1!2.0rc1"] {
            assert!(is_package_version(version), "{version}");
        }
        for version in ["", "1.0+cu121", "1 --index-url x", "1.0\nx", "@1", ">1"] {
            assert!(!is_package_version(version), "{version}");
        }
        for version in ["3.12.4", "22.24.0"] {
            assert!(is_version(version), "{version}");
        }
        for version in [
            "3.12",
            "3.12.4.5",
            "3..4",
            "3.12.x",
            "3.12.4-rc1",
            "../1.2.3",
            "v1.2.3",
        ] {
            assert!(!is_version(version), "{version}");
        }
        assert_eq!(main_version("3.12.4"), "3.12");
    }
}
