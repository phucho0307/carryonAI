use std::fs::{self, File, Metadata};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::{Error, Result};

pub(crate) struct Found {
    /// Location below the starting folder, with `/` separators.
    pub relative: String,
    pub path: PathBuf,
    pub metadata: Metadata,
}

#[derive(Default)]
pub(crate) struct Walk {
    pub files: Vec<Found>,
    /// Links, special files, and names that are not valid Unicode.
    pub skipped: Vec<String>,
    /// Folders with nothing at all in them.
    pub empty: Vec<String>,
}

/// Lists regular files below `dir`, never following links. `enter` decides
/// whether to go into a folder, given its path and relative name.
pub(crate) fn walk(dir: &Path, mut enter: impl FnMut(&Path, &str) -> bool) -> Result<Walk> {
    let mut out = Walk::default();
    let mut pending = vec![(dir.to_path_buf(), String::new())];
    while let Some((dir, prefix)) = pending.pop() {
        let mut is_empty = true;
        for entry in fs::read_dir(&dir).map_err(Error::io("read the folder", &dir))? {
            is_empty = false;
            let entry = entry.map_err(Error::io("read the folder", &dir))?;
            let path = entry.path();
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                out.skipped
                    .push(format!("{prefix}{}", name.to_string_lossy()));
                continue;
            };
            let relative = format!("{prefix}{name}");
            // Does not follow links.
            let metadata = entry.metadata().map_err(Error::io("read", &path))?;
            if metadata.is_dir() {
                if enter(&path, &relative) {
                    pending.push((path, format!("{relative}/")));
                }
            } else if metadata.is_file() {
                out.files.push(Found {
                    relative,
                    path,
                    metadata,
                });
            } else {
                out.skipped.push(relative);
            }
        }
        if is_empty && !prefix.is_empty() {
            out.empty.push(prefix.trim_end_matches('/').to_owned());
        }
    }
    out.files.sort_by(|a, b| a.relative.cmp(&b.relative));
    out.skipped.sort();
    out.empty.sort();
    Ok(out)
}

/// Whether the file changed so recently that a program may still be writing it.
pub(crate) fn changed_recently(modified: SystemTime) -> bool {
    match SystemTime::now().duration_since(modified) {
        Ok(age) => age < Duration::from_secs(60),
        // In the future: the clock moved, so be careful.
        Err(_) => true,
    }
}

/// Finds out what is at a place below `base`, which must be a real folder.
/// Fails when a link is in the way, or a file where a folder should be.
fn find(base: &Path, relative: &str) -> Result<Option<Metadata>> {
    let mut path = base.to_path_buf();
    let mut parts = relative.split('/').peekable();
    while let Some(part) = parts.next() {
        path.push(part);
        let metadata = match path.symlink_metadata() {
            Ok(metadata) => metadata,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(Error::io("read", path)(e)),
        };
        if metadata.is_symlink() {
            return Err(Error::LinkInTheWay(path));
        }
        if parts.peek().is_none() {
            return Ok(Some(metadata));
        }
        if !metadata.is_dir() {
            return Err(Error::InTheWay(path));
        }
    }
    Ok(None)
}

/// Looks for a file below `base`. Fails when something else is there.
pub(crate) fn look(base: &Path, relative: &str) -> Result<Option<Metadata>> {
    match find(base, relative)? {
        Some(metadata) if !metadata.is_file() => Err(Error::InTheWay(base.join(relative))),
        found => Ok(found),
    }
}

/// Whether there is a folder below `base`. Fails when something else is there.
pub(crate) fn is_folder(base: &Path, relative: &str) -> Result<bool> {
    match find(base, relative)? {
        Some(metadata) if !metadata.is_dir() => Err(Error::InTheWay(base.join(relative))),
        found => Ok(found.is_some()),
    }
}

/// Creates a folder, and any missing parents, that only the current user can
/// open.
pub(crate) fn create_private_dir(path: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
        .create(path)
        .map_err(Error::io("create the folder", path))
}

/// The same for one new folder. Fails if anything is already there.
pub(crate) fn create_new_private_dir(path: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
        .recursive(false)
        .create(path)
        .map_err(Error::io("create the folder", path))
}

/// Creates a new file that only the current user can read. Fails if anything
/// is already there.
pub(crate) fn create_private_file(path: &Path) -> Result<File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path).map_err(Error::io("create", path))
}

/// Deletes something that this tool made. It is fine if it is not there.
pub(crate) fn remove_all(path: &Path) -> Result<()> {
    let result = match path.symlink_metadata() {
        Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(e) => Err(e),
    };
    match result {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(Error::io("delete", path)(e)),
        _ => Ok(()),
    }
}
