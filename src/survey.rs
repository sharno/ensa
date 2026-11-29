//! One walk over the roots that finds everything the collectors look at: build dirs, repositories,
//! toolchain pin files and Python virtual environments.

use crate::checkout::{Checkout, CheckoutKind};
use crate::collectors::{BUILD_DIR_KINDS, BuildDir};
use crate::fsutil::{Entry, EntryKind, entries};
use std::path::{Path, PathBuf};

/// Files that pin a toolchain version for the project they sit in.
pub const PIN_FILES: [&str; 3] = ["rust-toolchain", "rust-toolchain.toml", ".python-version"];

/// Folders never worth walking into: dependency trees too big to search and holding no projects.
/// `node_modules` with a lockfile is a build dir; one without is still skipped.
const SKIPPED: [&str; 2] = ["node_modules", "__pycache__"];

#[derive(Default)]
pub struct Survey {
    pub build_dirs: Vec<BuildDir>,
    /// Main clones. Their linked worktrees come from each clone's `.git/worktrees`.
    pub repositories: Vec<Checkout>,
    pub pin_files: Vec<PathBuf>,
    /// Every directory holding `pyvenv.cfg`, whether or not it may be deleted.
    pub venvs: Vec<PathBuf>,
}

enum Found {
    BuildDir(BuildDir),
    Repository(Checkout),
    PinFile(PathBuf),
    Venv(PathBuf),
}

impl Survey {
    pub fn take(roots: &[PathBuf], depth: usize) -> Self {
        let inside: Vec<Found> = roots
            .iter()
            .flat_map(|root| walk_root(root, depth))
            .collect();
        // Tools put linked worktrees anywhere (`~/.codex/worktrees`), so follow each repository
        // to its worktrees outside the roots too.
        let outside: Vec<Found> = inside
            .iter()
            .filter_map(|found| match found {
                Found::Repository(repository) => Some(repository.linked_worktrees()),
                _ => None,
            })
            .flatten()
            .filter(|worktree| !roots.iter().any(|root| worktree.starts_with(root)))
            .flat_map(|worktree| walk_root(&worktree, depth))
            .collect();
        inside
            .into_iter()
            .chain(outside)
            .fold(Self::default(), |mut survey, found| {
                match found {
                    Found::BuildDir(dir) => survey.build_dirs.push(dir),
                    Found::Repository(repository) => survey.repositories.push(repository),
                    Found::PinFile(file) => survey.pin_files.push(file),
                    Found::Venv(venv) => survey.venvs.push(venv),
                }
                survey
            })
    }
}

/// The build dirs under `root`, found the same way a survey finds them.
pub fn build_dirs(root: &Path, depth: usize) -> Vec<BuildDir> {
    walk(root, depth)
        .into_iter()
        .filter_map(|found| match found {
            Found::BuildDir(dir) => Some(dir),
            Found::Repository(_) | Found::PinFile(_) | Found::Venv(_) => None,
        })
        .collect()
}

fn walk_root(root: &Path, depth: usize) -> Vec<Found> {
    repository(root)
        .into_iter()
        .chain(walk(root, depth))
        .collect()
}

fn walk(dir: &Path, depth: usize) -> Vec<Found> {
    entries(dir)
        .into_iter()
        .flat_map(|entry| visit(entry, depth))
        .collect()
}

fn visit(entry: Entry, depth: usize) -> Vec<Found> {
    match entry.kind {
        EntryKind::File if PIN_FILES.contains(&entry.name.as_str()) => {
            vec![Found::PinFile(entry.path)]
        }
        EntryKind::File | EntryKind::Other => Vec::new(),
        EntryKind::Dir => visit_dir(&entry.path, &entry.name, depth),
    }
}

/// Stops at build dirs and venvs: neither holds projects, and both can hold huge trees.
fn visit_dir(path: &Path, name: &str, depth: usize) -> Vec<Found> {
    let venv = path
        .join("pyvenv.cfg")
        .is_file()
        .then(|| Found::Venv(path.to_owned()));
    let build_dir = BUILD_DIR_KINDS
        .iter()
        .copied()
        .find(|kind| kind.matches(path))
        .map(|kind| Found::BuildDir(BuildDir::new(kind, path)));
    match (build_dir, venv) {
        (None, None) if name.starts_with('.') || SKIPPED.contains(&name) => Vec::new(),
        (None, None) => repository(path)
            .into_iter()
            .chain(match depth > 1 {
                true => walk(path, depth - 1),
                false => Vec::new(),
            })
            .collect(),
        (build_dir, venv) => build_dir.into_iter().chain(venv).collect(),
    }
}

fn repository(dir: &Path) -> Option<Found> {
    Checkout::at(dir)
        .filter(|checkout| checkout.kind == CheckoutKind::Main)
        .map(Found::Repository)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checkout::tests::repo_with_worktree;
    use std::fs;

    fn names(paths: &[PathBuf], root: &Path) -> Vec<String> {
        let mut names: Vec<String> = paths
            .iter()
            .map(|path| path.strip_prefix(root).unwrap().display().to_string())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn finds_build_dirs_pins_venvs_and_outside_worktrees() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let src = home.join("src");
        let outside = home.join(".tool/worktrees/feature");
        let repo = repo_with_worktree(&src, &outside);
        let write = |path: PathBuf, contents: &str| {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        };
        write(repo.join("package-lock.json"), "{}");
        fs::create_dir_all(repo.join("node_modules/left-pad")).unwrap();
        // No lockfile, so nothing proves it can be reinstalled.
        fs::create_dir_all(repo.join("loose/node_modules/left-pad")).unwrap();
        write(repo.join("uv.lock"), "");
        write(repo.join(".venv/pyvenv.cfg"), "version_info = 3.13\n");
        // A venv with another name is not deleted, but its Python is still in use.
        write(repo.join("tools/env/pyvenv.cfg"), "version_info = 3.12\n");
        write(repo.join(".mypy_cache/CACHEDIR.TAG"), "");
        write(
            repo.join("rust-toolchain.toml"),
            "[toolchain]\nchannel = \"1.99.0\"\n",
        );
        write(
            outside.join("target/CACHEDIR.TAG"),
            "Signature: 8a477f597d28d172789f06886806bc55\n# created by cargo.\n",
        );

        let survey = Survey::take(std::slice::from_ref(&src), 6);
        let build_dirs: Vec<PathBuf> = survey
            .build_dirs
            .iter()
            .map(|dir| dir.path.clone())
            .collect();
        assert_eq!(
            names(&build_dirs, home),
            [
                ".tool/worktrees/feature/target",
                "src/repo/.mypy_cache",
                "src/repo/.venv",
                "src/repo/node_modules",
            ]
        );
        assert_eq!(
            names(&survey.venvs, home),
            ["src/repo/.venv", "src/repo/tools/env"]
        );
        assert_eq!(
            names(&survey.pin_files, home),
            ["src/repo/rust-toolchain.toml"]
        );
        let repositories: Vec<PathBuf> = survey
            .repositories
            .iter()
            .map(|repo| repo.root.clone())
            .collect();
        assert_eq!(names(&repositories, home), ["src/repo"]);
    }
}
