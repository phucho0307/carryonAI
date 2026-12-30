use std::fs::{self, Metadata};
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
}

/// Lists regular files below `dir`, never following links. `enter` decides
/// whether to go into a folder, given its path and relative name.
pub(crate) fn walk(dir: &Path, mut enter: impl FnMut(&Path, &str) -> bool) -> Result<Walk> {
    let mut out = Walk::default();
    let mut pending = vec![(dir.to_path_buf(), String::new())];
    while let Some((dir, prefix)) = pending.pop() {
        for entry in fs::read_dir(&dir).map_err(Error::io("read the folder", &dir))? {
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
    }
    out.files.sort_by(|a, b| a.relative.cmp(&b.relative));
    out.skipped.sort();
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
