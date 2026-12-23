//! Directory listing helpers. `entries` and `subdirs` treat an unreadable directory as empty;
//! `try_subdirs` and `newest_mtime` report it, for checks that decide whether a folder may go.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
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

/// Like `subdirs`, but fails when `dir` cannot be read. A directory that is gone has none.
pub fn try_subdirs(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let listed = match fs::read_dir(dir) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        listed => listed?,
    };
    listed
        .map(|entry| {
            let entry = entry?;
            Ok(entry.file_type()?.is_dir().then(|| entry.path()))
        })
        .filter_map(Result::transpose)
        .collect()
}

/// The newest mtime of `dir` and its subdirectories down to `depth`. A directory's mtime changes
/// when entries are added or removed, so shallow levels date the last build or install without
/// walking the whole tree.
pub fn newest_mtime(dir: &Path, depth: usize) -> io::Result<SystemTime> {
    let own = fs::metadata(dir)?.modified()?;
    Ok(match depth {
        0 => own,
        _ => try_subdirs(dir)?
            .iter()
            .map(|child| newest_mtime(child, depth - 1))
            // A build may delete a directory between the listing and this look at it.
            .filter(|modified| {
                !matches!(modified, Err(error) if error.kind() == io::ErrorKind::NotFound)
            })
            .try_fold(own, |newest, modified| Ok::<_, io::Error>(newest.max(modified?)))?,
    })
}

/// Disk space a tree takes, from allocated blocks rather than file lengths, so sparse files count
/// what they use. Symlinks count as themselves, and a hard-linked file once, the way `du` counts.
/// APFS clones share blocks without sharing an inode, so a cloned tree still counts in full.
pub fn disk_usage(path: &Path) -> u64 {
    let (total, _) =
        tree_metadata(path)
            .into_iter()
            .fold((0u64, HashSet::new()), |(total, mut seen), meta| {
                match meta.nlink() <= 1 || seen.insert((meta.dev(), meta.ino())) {
                    true => (total.saturating_add(meta.blocks() * 512), seen),
                    false => (total, seen),
                }
            });
    total
}

/// Metadata of `path` and everything under it, without following symlinks.
fn tree_metadata(path: &Path) -> Vec<fs::Metadata> {
    let below = entries(path)
        .into_iter()
        .flat_map(|entry| match entry.kind {
            EntryKind::Dir => tree_metadata(&entry.path),
            EntryKind::File | EntryKind::Other => {
                fs::symlink_metadata(&entry.path).ok().into_iter().collect()
            }
        });
    fs::symlink_metadata(path)
        .ok()
        .into_iter()
        .chain(below)
        .collect()
}

/// Decimal units, as Finder and `df -H` show them.
pub fn human(bytes: u64) -> String {
    const UNITS: [(u64, &str); 4] = [
        (1_000_000_000_000, "TB"),
        (1_000_000_000, "GB"),
        (1_000_000, "MB"),
        (1_000, "kB"),
    ];
    UNITS
        .iter()
        .find(|(size, _)| bytes >= *size)
        .map_or(format!("{bytes} B"), |(size, unit)| {
            format!("{:.1} {unit}", bytes as f64 / *size as f64)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn human_picks_the_largest_unit() {
        assert_eq!(human(999), "999 B");
        assert_eq!(human(1_500), "1.5 kB");
        assert_eq!(human(1_500_000_000), "1.5 GB");
        assert_eq!(human(2_000_000_000_000), "2.0 TB");
    }

    #[test]
    fn disk_usage_counts_nested_files_once() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("a/b")).unwrap();
        fs::write(root.path().join("a/b/file"), vec![1u8; 100_000]).unwrap();
        fs::hard_link(root.path().join("a/b/file"), root.path().join("a/hard")).unwrap();
        std::os::unix::fs::symlink(root.path().join("a"), root.path().join("link")).unwrap();
        let usage = disk_usage(root.path());
        assert!((100_000..200_000).contains(&usage), "{usage}");
    }
}
