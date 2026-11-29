//! Directory listing helpers that treat an unreadable directory as empty.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub enum EntryKind {
    File,
    Dir,
    /// Symlinks and special files. Symlinks are never followed, so a walk cannot loop or leave
    /// the roots.
    Other,
}

pub struct Entry {
    pub path: PathBuf,
    pub name: String,
    pub kind: EntryKind,
}

pub fn entries(dir: &Path) -> Vec<Entry> {
    fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| Entry {
                    name: entry.file_name().to_string_lossy().into_owned(),
                    kind: match entry.file_type() {
                        Ok(kind) if kind.is_dir() => EntryKind::Dir,
                        Ok(kind) if kind.is_file() => EntryKind::File,
                        _ => EntryKind::Other,
                    },
                    path: entry.path(),
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn subdirs(dir: &Path) -> Vec<PathBuf> {
    entries(dir)
        .into_iter()
        .filter(|entry| matches!(entry.kind, EntryKind::Dir))
        .map(|entry| entry.path)
        .collect()
}

/// The newest mtime of `dir` and its subdirectories down to `depth`. A directory's mtime changes
/// when entries are added or removed, so shallow levels date the last build or install without
/// walking the whole tree.
pub fn newest_mtime(dir: &Path, depth: usize) -> io::Result<SystemTime> {
    let own = fs::metadata(dir)?.modified()?;
    Ok(match depth {
        0 => own,
        _ => subdirs(dir)
            .iter()
            .filter_map(|child| newest_mtime(child, depth - 1).ok())
            .fold(own, SystemTime::max),
    })
}
