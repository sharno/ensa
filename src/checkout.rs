//! Git checkouts, main clones and linked worktrees alike, read straight from `.git` so a survey
//! of hundreds of checkouts runs no git commands.

use crate::fsutil::subdirs;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckoutKind {
    Main,
    Linked,
}

/// A working tree and the directory holding its own state (`HEAD`, `index`, reflog).
#[derive(Debug)]
pub struct Checkout {
    pub root: PathBuf,
    pub kind: CheckoutKind,
    git_dir: PathBuf,
}

impl Checkout {
    /// The checkout rooted at `root`: a `.git` dir for a main clone, a `.git` file naming the
    /// state dir for a linked worktree.
    pub fn at(root: &Path) -> Option<Self> {
        let dot_git = root.join(".git");
        let (kind, git_dir) = match fs::symlink_metadata(&dot_git).ok()?.is_dir() {
            true => (CheckoutKind::Main, dot_git),
            false => (
                CheckoutKind::Linked,
                parse_git_file(&fs::read_to_string(&dot_git).ok()?, root)?,
            ),
        };
        Some(Self {
            root: root.to_owned(),
            kind,
            git_dir,
        })
    }

    pub fn containing(path: &Path) -> Option<Self> {
        path.ancestors().find_map(Self::at)
    }

    /// When git last wrote this checkout's HEAD, index, reflog or fetch result. Checkouts,
    /// commits, staging, fetches and `git status` touch at least one, so this dates work in the
    /// checkout without walking its files.
    pub fn last_activity(&self) -> Option<SystemTime> {
        ["HEAD", "index", "logs/HEAD", "FETCH_HEAD"]
            .iter()
            .filter_map(|name| {
                fs::metadata(self.git_dir.join(name))
                    .and_then(|meta| meta.modified())
                    .ok()
            })
            .max()
    }

    pub fn in_use(&self, cwds: &[PathBuf]) -> bool {
        cwds.iter().any(|cwd| cwd.starts_with(&self.root))
    }

    /// `git worktree lock` marks a worktree that its tool still needs.
    pub fn is_locked(&self) -> bool {
        self.git_dir.join("locked").exists()
    }

    /// Git keeps a checked-out submodule's repository in the checkout's `modules` dir;
    /// submodules listed in `.gitmodules` but never initialized have none.
    pub fn has_checked_out_submodules(&self) -> bool {
        self.git_dir.join("modules").is_dir()
    }

    /// Roots of a main clone's linked worktrees, wherever they live. Git keeps each one's state in
    /// `.git/worktrees/<name>`, whose `gitdir` file names the worktree's `.git` file.
    pub fn linked_worktrees(&self) -> Vec<PathBuf> {
        match self.kind {
            CheckoutKind::Linked => Vec::new(),
            CheckoutKind::Main => subdirs(&self.git_dir.join("worktrees"))
                .into_iter()
                .filter_map(|state| {
                    let gitdir = fs::read_to_string(state.join("gitdir")).ok()?;
                    // Relative with `worktree.useRelativePaths`; join keeps absolute paths as is.
                    state.join(gitdir.trim()).parent().map(Path::to_owned)
                })
                .collect(),
        }
    }

    /// The repository's main checkout. A linked worktree's state dir is
    /// `<main>/.git/worktrees/<name>`, whose `commondir` names the shared `.git`.
    pub fn main_root(&self) -> Option<PathBuf> {
        match self.kind {
            CheckoutKind::Main => Some(self.root.clone()),
            CheckoutKind::Linked => {
                let common = fs::read_to_string(self.git_dir.join("commondir")).ok()?;
                fs::canonicalize(self.git_dir.join(common.trim()))
                    .ok()?
                    .parent()
                    .map(Path::to_owned)
            }
        }
    }
}

fn parse_git_file(contents: &str, root: &Path) -> Option<PathBuf> {
    contents
        .lines()
        .find_map(|line| line.strip_prefix("gitdir: "))
        .map(|dir| root.join(dir.trim()))
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A main clone at `<root>/repo` with a linked worktree at `worktree`, laid out the way git
    /// writes them.
    pub fn repo_with_worktree(root: &Path, worktree: &Path) -> PathBuf {
        let main = root.join("repo");
        let state = main.join(".git/worktrees/feature");
        fs::create_dir_all(&state).unwrap();
        fs::write(state.join("commondir"), "../..\n").unwrap();
        fs::write(state.join("HEAD"), "ref: refs/heads/feature\n").unwrap();
        fs::write(
            state.join("gitdir"),
            format!("{}\n", worktree.join(".git").display()),
        )
        .unwrap();
        fs::create_dir_all(worktree.join("src")).unwrap();
        fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", state.display()),
        )
        .unwrap();
        main
    }

    #[test]
    fn links_main_clones_and_worktrees_both_ways() {
        let root = tempfile::tempdir().unwrap();
        let linked = root.path().join("elsewhere/feature");
        let main = repo_with_worktree(root.path(), &linked);

        let worktree = Checkout::containing(&linked.join("src")).unwrap();
        assert_eq!(worktree.kind, CheckoutKind::Linked);
        assert_eq!(worktree.root, linked);
        assert_eq!(worktree.main_root(), Some(fs::canonicalize(&main).unwrap()));
        assert!(worktree.last_activity().is_some());
        assert!(worktree.in_use(&[linked.join("src")]));
        assert!(!worktree.in_use(&[root.path().to_owned()]));
        assert!(!worktree.is_locked());

        let clone = Checkout::at(&main).unwrap();
        assert_eq!(clone.kind, CheckoutKind::Main);
        assert_eq!(clone.linked_worktrees(), [linked]);
        assert!(Checkout::at(root.path()).is_none());
    }
}
