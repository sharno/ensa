//! `reclaim seed`, the git post-checkout hook that `reclaim hook install` registers. When `git
//! worktree add` creates a worktree, it clones each build dir the repository's other worktrees
//! have (`target/`, `node_modules`) into the same place in the new one, taking the most recently
//! written copy. A clone shares disk blocks until either side rewrites a file, and Cargo rebuilds
//! only what its fingerprints say changed, so the first build compiles the worktree's own edits
//! instead of every dependency.

use crate::checkout::Checkout;
use crate::collectors::{BuildDir, Seed, SeedRefusal, SeedSource};
use crate::env::Env;
use crate::platform::Platform;
use crate::survey;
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
    relative: PathBuf,
    dir: BuildDir,
    written: SystemTime,
}

enum Outcome {
    Cloned {
        from: PathBuf,
        written: SystemTime,
    },
    AlreadyPresent,
    /// The crate or package does not exist at this commit.
    NotInThisCheckout,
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
    Ok(
        by_location(siblings(here).iter().flat_map(|root| candidates(root)))
            .into_iter()
            .map(|(relative, candidates)| {
                let outcome = place(here, &relative, candidates, started, env);
                (relative, outcome)
            })
            .collect(),
    )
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

fn candidates(root: &Path) -> Vec<Candidate> {
    survey::build_dirs(root, MAX_DEPTH)
        .into_iter()
        .filter(|dir| dir.kind.seed == Seed::Clone)
        .filter_map(|dir| {
            Some(Candidate {
                relative: dir.path.strip_prefix(root).ok()?.to_owned(),
                written: dir.last_written().ok()?,
                dir,
            })
        })
        .collect()
}

/// Candidates grouped by relative path, newest first.
fn by_location(candidates: impl Iterator<Item = Candidate>) -> BTreeMap<PathBuf, Vec<Candidate>> {
    candidates
        .fold(BTreeMap::new(), |mut groups, candidate| {
            groups
                .entry(candidate.relative.clone())
                .or_insert_with(Vec::new)
                .push(candidate);
            groups
        })
        .into_iter()
        .map(|(relative, mut group)| {
            group.sort_by_key(|candidate| std::cmp::Reverse(candidate.written));
            (relative, group)
        })
        .collect()
}

fn place(
    here: &Path,
    relative: &Path,
    candidates: Vec<Candidate>,
    started: SystemTime,
    env: &Env,
) -> Outcome {
    let destination = here.join(relative);
    let parent_exists = destination.parent().is_some_and(Path::is_dir);
    match (destination.exists(), parent_exists) {
        (true, _) => Outcome::AlreadyPresent,
        (false, false) => Outcome::NotInThisCheckout,
        (false, true) => {
            let source = candidates.into_iter().find_map(|candidate| {
                match candidate.dir.seed_source(started) {
                    Ok(source) => Some(Ok((source, candidate.written))),
                    Err(SeedRefusal::Building | SeedRefusal::TooNew) => None,
                    Err(SeedRefusal::Io(error)) => Some(Err(error.to_string())),
                }
            });
            match source {
                None => Outcome::NoSafeSource,
                Some(Err(error)) => Outcome::Failed(error),
                Some(Ok((source, written))) => match clone_tree(&source, &destination, env) {
                    Ok(()) => Outcome::Cloned {
                        from: source.path().to_owned(),
                        written,
                    },
                    Err(error) => Outcome::Failed(error),
                },
            }
        }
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
                "reclaim seed: cloned {relative} from {} (written {} ago)",
                from.display(),
                humantime::format_duration(Duration::from_secs(age.as_secs() / 60 * 60)),
            );
        }
        Outcome::NoSafeSource => {
            eprintln!("reclaim seed: skipped {relative}: every sibling copy is building or newer");
        }
        Outcome::Failed(error) => eprintln!("reclaim seed: could not clone {relative}: {error}"),
        Outcome::AlreadyPresent | Outcome::NotInThisCheckout => {}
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
    fn clones_idle_build_output_and_skips_venvs() {
        let _guard = crate::FORK_GUARD
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let root = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(root.path()).unwrap();
        let main = root.join("main");
        fs::create_dir_all(main.join("web")).unwrap();
        git(&main, &["init"]);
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
