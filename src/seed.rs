//! `ensa seed`, the git post-checkout hook that `ensa hook install` registers. When `git
//! worktree add` creates a worktree, its manifests tell us where to look for `target/` and
//! `node_modules` in sibling worktrees. A clone shares disk blocks until either side rewrites
//! a file. Cargo rebuilds only what its fingerprints say changed.

use crate::checkout::Checkout;
use crate::collectors::{BUILD_DIR_KINDS, BuildDir, BuildDirKind, Seed, SeedRefusal, SeedSource};
use crate::env::Env;
use crate::fsutil::{EntryKind, entries};
use crate::platform::Platform;
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Deep enough for nested crates (`server-rs/target`) and monorepo packages
/// (`packages/web/node_modules`).
const MAX_DEPTH: usize = 4;

#[derive(Debug, PartialEq, Eq)]
enum CheckoutEvent {
    Created,
    Switched,
}

/// A sibling's build dir that could seed the same relative path here.
struct Candidate {
    dir: BuildDir,
    written: SystemTime,
}

enum Outcome {
    Cloned {
        from: PathBuf,
        written: SystemTime,
    },
    AlreadyPresent,
    /// Every sibling copy is being built or was fingerprinted after this checkout began.
    NoSafeSource,
    Failed(String),
}

/// `args` are git's: `<previous-head> <new-head> <branch-flag>`.
pub fn run(args: &[String], env: &Env) -> Result<(), String> {
    match classify(args)? {
        CheckoutEvent::Switched => Ok(()),
        CheckoutEvent::Created => {
            let here = std::env::current_dir().map_err(|error| format!("current dir: {error}"))?;
            seed(&here, env).map(|outcomes| {
                outcomes
                    .into_iter()
                    .for_each(|(relative, outcome)| report(&relative, outcome, env.now));
            })
        }
    }
}

fn classify(args: &[String]) -> Result<CheckoutEvent, String> {
    match args {
        // The previous HEAD is the null object id only when git creates the checkout.
        [previous, _, _] if previous.bytes().all(|byte| byte == b'0') => Ok(CheckoutEvent::Created),
        [_, _, _] => Ok(CheckoutEvent::Switched),
        _ => Err(format!(
            "expected <previous-head> <new-head> <branch-flag>, got {} arguments",
            args.len()
        )),
    }
}

fn seed(here: &Path, env: &Env) -> Result<Vec<(PathBuf, Outcome)>, String> {
    let started = checkout_started(here)?;
    let roots = siblings(here);
    if roots.is_empty() {
        return Ok(Vec::new());
    }
    Ok(locations(here, Path::new(""), MAX_DEPTH)
        .into_iter()
        .filter_map(|(relative, kind)| {
            let mut candidates: Vec<_> = roots
                .iter()
                .filter_map(|root| candidate(root, &relative, kind))
                .collect();
            if candidates.is_empty() {
                return None;
            }
            candidates.sort_by_key(|candidate| std::cmp::Reverse(candidate.written));
            let outcome = place(&here.join(&relative), candidates, started, env);
            Some((relative, outcome))
        })
        .collect())
}

/// When git began this checkout. `git worktree add` writes the worktree's `.git` file before it
/// checks out any source, so its birth time precedes every source file's mtime.
fn checkout_started(here: &Path) -> Result<SystemTime, String> {
    let git = here.join(".git");
    fs::metadata(&git)
        .and_then(|meta| meta.created())
        .map_err(|error| format!("{}: {error}", git.display()))
}

/// The repository's other checkouts: the main clone and its linked worktrees. A fresh clone has
/// none, so it seeds nothing.
fn siblings(here: &Path) -> Vec<PathBuf> {
    let main = Checkout::at(here)
        .and_then(|checkout| checkout.main_root())
        .and_then(|main| Checkout::at(&main));
    let Some(main) = main else {
        return Vec::new();
    };
    let here = fs::canonicalize(here).unwrap_or_else(|_| here.to_owned());
    std::iter::once(main.root.clone())
        .chain(main.linked_worktrees())
        // A pruned worktree whose folder is gone fails to canonicalize and drops out.
        .filter_map(|root| fs::canonicalize(root).ok())
        .filter(|root| *root != here)
        .collect()
}

/// Walk the fresh checkout once. Only probe these exact paths in the populated siblings.
fn locations(
    here: &Path,
    relative: &Path,
    depth: usize,
) -> BTreeMap<PathBuf, &'static BuildDirKind> {
    let children = entries(&here.join(relative));
    let local = BUILD_DIR_KINDS
        .into_iter()
        .filter_map(|kind| match kind.seed {
            Seed::Never => None,
            Seed::Beside { markers, output } => children
                .iter()
                .any(|entry| {
                    matches!(entry.kind, EntryKind::File) && markers.contains(&entry.name.as_str())
                })
                .then(|| (relative.join(output), kind)),
        });
    let nested = children
        .iter()
        .filter(|entry| {
            depth > 1
                && matches!(entry.kind, EntryKind::Dir)
                && !entry.name.starts_with('.')
                && !matches!(
                    entry.name.as_str(),
                    "node_modules" | "target" | "__pycache__"
                )
        })
        .filter_map(|entry| entry.path.strip_prefix(here).ok())
        .flat_map(|child| locations(here, child, depth - 1));
    local.chain(nested).collect()
}

fn candidate(root: &Path, relative: &Path, kind: &'static BuildDirKind) -> Option<Candidate> {
    // A real directory in this branch may be a symlink in a sibling. Never probe through it.
    let path = relative.iter().try_fold(root.to_owned(), |parent, name| {
        let path = parent.join(name);
        fs::symlink_metadata(&path).ok()?.is_dir().then_some(path)
    })?;
    if !kind.matches(&path) {
        return None;
    }
    let dir = BuildDir::new(kind, &path);
    Some(Candidate {
        written: dir.last_written().ok()?,
        dir,
    })
}

fn place(
    destination: &Path,
    candidates: Vec<Candidate>,
    started: SystemTime,
    env: &Env,
) -> Outcome {
    if destination.symlink_metadata().is_ok() {
        return Outcome::AlreadyPresent;
    }
    let source =
        candidates
            .into_iter()
            .find_map(|candidate| match candidate.dir.seed_source(started) {
                Ok(source) => Some(Ok((source, candidate.written))),
                Err(SeedRefusal::Building | SeedRefusal::TooNew) => None,
                Err(SeedRefusal::Io(error)) => Some(Err(error.to_string())),
            });
    match source {
        None => Outcome::NoSafeSource,
        Some(Err(error)) => Outcome::Failed(error),
        Some(Ok((source, written))) => match clone_tree(&source, destination, env) {
            Ok(()) => Outcome::Cloned {
                from: source.path().to_owned(),
                written,
            },
            Err(error) => Outcome::Failed(error),
        },
    }
}

/// Clones a tree so it shares disk blocks with the source. Copies nothing on a volume without
/// clones, where a full copy could fill the disk.
fn clone_tree(source: &SeedSource, destination: &Path, env: &Env) -> Result<(), String> {
    match env.platform {
        Platform::MacOs => clonefile(source.path(), destination).map_err(|error| error.to_string()),
        Platform::Linux => {
            let (from, to) = (
                source.path().to_string_lossy(),
                destination.to_string_lossy(),
            );
            let copied = env.run(
                destination.parent().unwrap_or(destination),
                "cp",
                &["-a", "--reflink=always", &from, &to],
            );
            // cp stops at the first file it cannot clone; drop what it made before that.
            if copied.is_err() {
                let _ = fs::remove_dir_all(destination);
            }
            copied.map(drop)
        }
    }
}

/// Clones a whole hierarchy in one call. Fails without copying anything when the paths are on
/// different volumes or the volume is not APFS.
#[cfg(target_os = "macos")]
fn clonefile(source: &Path, destination: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let source = CString::new(source.as_os_str().as_bytes())?;
    let destination = CString::new(destination.as_os_str().as_bytes())?;
    // SAFETY: both pointers are NUL-terminated strings that outlive the call.
    match unsafe { libc::clonefile(source.as_ptr(), destination.as_ptr(), 0) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

#[cfg(not(target_os = "macos"))]
fn clonefile(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

fn report(relative: &Path, outcome: Outcome, now: SystemTime) {
    let relative = relative.display();
    match outcome {
        Outcome::Cloned { from, written } => {
            let age = now.duration_since(written).unwrap_or_default();
            eprintln!(
                "ensa seed: cloned {relative} from {} (written {} ago)",
                from.display(),
                humantime::format_duration(Duration::from_secs(age.as_secs() / 60 * 60)),
            );
        }
        Outcome::NoSafeSource => {
            eprintln!("ensa seed: skipped {relative}: every sibling copy is building or newer");
        }
        Outcome::Failed(error) => eprintln!("ensa seed: could not clone {relative}: {error}"),
        Outcome::AlreadyPresent => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::testing::{self, git};

    fn args(previous: &str) -> Vec<String> {
        [previous, "abc123", "1"].map(String::from).to_vec()
    }

    #[test]
    fn only_a_null_previous_head_is_a_new_checkout() {
        assert_eq!(classify(&args(&"0".repeat(40))), Ok(CheckoutEvent::Created));
        assert_eq!(classify(&args(&"0".repeat(64))), Ok(CheckoutEvent::Created));
        assert_eq!(classify(&args("def456")), Ok(CheckoutEvent::Switched));
        assert!(classify(&[]).is_err());
    }

    #[test]
    fn only_projects_in_the_new_checkout_get_a_destination() {
        let root = tempfile::tempdir().unwrap();
        let here = root.path();
        for marker in [
            "package-lock.json",
            "bun.lock",
            "packages/web/pnpm-lock.yaml",
            "tools/rs/Cargo.toml",
            "old/package.json",
            ".hidden/yarn.lock",
            "node_modules/pkg/yarn.lock",
            "a/b/c/yarn.lock",
            "a/b/c/d/yarn.lock",
        ] {
            let path = here.join(marker);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "").unwrap();
        }
        std::os::unix::fs::symlink(here.join("tools"), here.join("link")).unwrap();
        let outputs: Vec<_> = locations(here, Path::new(""), MAX_DEPTH)
            .into_keys()
            .collect();
        assert_eq!(
            outputs,
            [
                "a/b/c/node_modules",
                "node_modules",
                "packages/web/node_modules",
                "tools/rs/target",
            ]
            .map(PathBuf::from)
        );
    }

    #[test]
    fn project_paths_keep_their_original_bytes() {
        use std::os::unix::ffi::OsStrExt;

        let root = tempfile::tempdir().unwrap();
        // APFS requires UTF-8. Linux also accepts names that cannot round-trip through String.
        #[cfg(target_os = "macos")]
        let name = "web 🦀\n".as_bytes();
        #[cfg(not(target_os = "macos"))]
        let name = b"web-\xff";
        let package = Path::new(std::ffi::OsStr::from_bytes(name));
        let dir = root.path().join(package);
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("bun.lock"), "").unwrap();
        let outputs = locations(root.path(), Path::new(""), MAX_DEPTH);
        assert!(outputs.contains_key(&package.join("node_modules")));
    }

    #[test]
    fn sibling_probes_require_a_lockfile_and_never_follow_directory_links() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        let here = root.path().join("here");
        let sibling = root.path().join("sibling");
        fs::create_dir_all(here.join("web")).unwrap();
        fs::write(here.join("web/yarn.lock"), "").unwrap();
        let (relative, kind) = locations(&here, Path::new(""), MAX_DEPTH)
            .pop_first()
            .unwrap();

        fs::create_dir_all(sibling.join("web/node_modules")).unwrap();
        assert!(candidate(&sibling, &relative, kind).is_none());
        fs::write(sibling.join("web/yarn.lock"), "").unwrap();
        assert!(candidate(&sibling, &relative, kind).is_some());

        fs::rename(sibling.join("web"), root.path().join("outside")).unwrap();
        symlink("../outside", sibling.join("web")).unwrap();
        assert!(candidate(&sibling, &relative, kind).is_none());
    }

    #[test]
    fn clones_idle_build_output_and_skips_venvs() {
        let _guard = crate::FORK_GUARD
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let root = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(root.path()).unwrap();
        let main = root.join("main");
        fs::create_dir_all(main.join("web")).unwrap();
        git(&main, &["init"]);
        fs::write(main.join("Cargo.toml"), "[workspace]").unwrap();
        fs::write(main.join("web/package.json"), "{}").unwrap();
        fs::write(main.join("web/package-lock.json"), "{}").unwrap();
        fs::write(main.join("uv.lock"), "").unwrap();
        git(&main, &["add", "."]);
        git(&main, &["commit", "-m", "init"]);
        fs::create_dir_all(main.join("web/node_modules/left-pad")).unwrap();
        // A file, not just folders: cp copies a folder-only tree even without reflinks.
        fs::write(main.join("web/node_modules/left-pad/index.js"), "").unwrap();
        fs::create_dir_all(main.join(".venv")).unwrap();
        fs::write(main.join(".venv/pyvenv.cfg"), "home = /usr/bin\n").unwrap();
        let target = main.join("target");
        fs::create_dir_all(target.join("debug/.fingerprint/app-1")).unwrap();
        fs::write(target.join("CACHEDIR.TAG"), "# created by cargo.\n").unwrap();
        fs::write(target.join("debug/.cargo-lock"), "").unwrap();
        // A fingerprint from an earlier build, so it predates the new checkout.
        fs::File::create(target.join("debug/.fingerprint/app-1/bin-app"))
            .and_then(|file| file.set_modified(SystemTime::now() - Duration::from_secs(3600)))
            .unwrap();

        git(&main, &["worktree", "add", "-b", "feature", "../feature"]);
        let here = root.join("feature");
        let env = testing::system(&root, SystemTime::now());
        let outcomes: Vec<(String, bool)> = seed(&here, &env)
            .unwrap()
            .into_iter()
            .map(|(relative, outcome)| {
                let cloned = matches!(outcome, Outcome::Cloned { .. });
                (relative.display().to_string(), cloned)
            })
            .collect();
        // Clones need APFS or a reflink filesystem; elsewhere every clone fails cleanly.
        let clones = here.join("web/node_modules/left-pad/index.js").is_file();
        // Temp dirs on macOS are on APFS, so there the clones must happen.
        assert!(clones || cfg!(not(target_os = "macos")));
        assert_eq!(
            outcomes,
            [
                ("target".to_owned(), clones),
                ("web/node_modules".to_owned(), clones),
            ]
        );
        assert!(!here.join(".venv").exists());
    }
}
