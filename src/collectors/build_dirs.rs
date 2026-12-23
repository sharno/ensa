//! Folders a tool regenerates inside a project: Cargo targets, node_modules, virtual environments
//! and tool caches. Each kind is a row of data; one engine decides when a folder is idle.

use super::{Collector, Context};
use crate::checkout::Checkout;
use crate::fsutil::{entries, newest_mtime, subdirs, try_subdirs};
use crate::step::{Effect, Step, days};
use std::fs::{self, File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const DAY: u64 = 86_400;

pub struct BuildDirKind {
    pub name: &'static str,
    pub what: &'static str,
    pub idle: Duration,
    pub recognize: Recognize,
    pub seed: Seed,
}

/// Locate the output from files present *before* the first build in a new checkout.
pub enum Seed {
    Beside {
        markers: &'static [&'static str],
        output: &'static str,
    },
    /// A venv's scripts name the venv's own path, so a clone would run the sibling's Python; a
    /// cache rebuilds quickly anyway.
    Never,
}

pub enum Recognize {
    /// Cargo tags every target dir it creates with `CACHEDIR.TAG`, whatever the dir is called.
    /// Its own writes date it, and its locks show a build in progress.
    CargoTag,
    /// A folder with one of `names`, holding every file in `inside`, next to at least one file in
    /// `beside`. `beside` lists lockfiles: they prove a reinstall gives back the same folder, so a
    /// hand-filled folder is never deleted. Empty `beside` means a pure cache.
    Named {
        names: &'static [&'static str],
        inside: &'static [&'static str],
        beside: &'static [&'static str],
    },
}

pub const CARGO_TARGETS: BuildDirKind = BuildDirKind {
    name: "cargo-targets",
    what: "Cargo target dirs no build wrote to for 7 days; `cargo build` restores them",
    idle: Duration::from_secs(7 * DAY),
    recognize: Recognize::CargoTag,
    seed: Seed::Beside {
        markers: &["Cargo.toml"],
        output: "target",
    },
};

const NODE_LOCKFILES: &[&str] = &[
    "package-lock.json",
    "npm-shrinkwrap.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "bun.lock",
    "bun.lockb",
];

pub const NODE_MODULES: BuildDirKind = BuildDirKind {
    name: "node-modules",
    what: "node_modules with a lockfile, idle 14 days; reinstall restores them",
    // An install, unlike a build, does not rewrite node_modules on every use, so its age says
    // less; the checkout's git activity counts too.
    idle: Duration::from_secs(14 * DAY),
    recognize: Recognize::Named {
        names: &["node_modules"],
        inside: &[],
        beside: NODE_LOCKFILES,
    },
    seed: Seed::Beside {
        markers: NODE_LOCKFILES,
        output: "node_modules",
    },
};

pub const PYTHON_VENVS: BuildDirKind = BuildDirKind {
    name: "python-venvs",
    what: ".venv next to a lockfile, idle 14 days; `uv sync` or `poetry install` restores them",
    idle: Duration::from_secs(14 * DAY),
    recognize: Recognize::Named {
        names: &[".venv"],
        inside: &["pyvenv.cfg"],
        beside: &["uv.lock", "poetry.lock", "pdm.lock", "Pipfile.lock"],
    },
    seed: Seed::Never,
};

pub const PYTHON_CACHES: BuildDirKind = BuildDirKind {
    name: "python-caches",
    what: "mypy, pytest and ruff caches idle 14 days; the next run rebuilds them",
    idle: Duration::from_secs(14 * DAY),
    recognize: Recognize::Named {
        names: &[".mypy_cache", ".pytest_cache", ".ruff_cache"],
        inside: &[],
        beside: &[],
    },
    seed: Seed::Never,
};

/// Every kind, enabled or not: a survey stops at any of them, since none holds projects.
pub const BUILD_DIR_KINDS: [&BuildDirKind; 4] =
    [&CARGO_TARGETS, &NODE_MODULES, &PYTHON_VENVS, &PYTHON_CACHES];

impl BuildDirKind {
    pub fn matches(&self, dir: &Path) -> bool {
        match self.recognize {
            Recognize::CargoTag => fs::read_to_string(dir.join("CACHEDIR.TAG"))
                .is_ok_and(|tag| tag.contains("created by cargo")),
            Recognize::Named {
                names,
                inside,
                beside,
            } => {
                dir.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| names.contains(&name))
                    && inside.iter().all(|file| dir.join(file).exists())
                    && (beside.is_empty()
                        || dir.parent().is_some_and(|parent| {
                            beside.iter().any(|file| parent.join(file).is_file())
                        }))
            }
        }
    }
}

impl BuildDirKind {
    /// How deep a tool writes new entries: `target/debug/deps`, but `node_modules/<package>`. A
    /// directory's mtime changes when entries are added, so these levels date the last write
    /// without walking the whole tree.
    fn activity_depth(&self) -> usize {
        match self.recognize {
            Recognize::CargoTag => 2,
            Recognize::Named { .. } => 1,
        }
    }
}

pub struct BuildDir {
    pub kind: &'static BuildDirKind,
    pub path: PathBuf,
}

impl BuildDir {
    pub fn new(kind: &'static BuildDirKind, path: &Path) -> Self {
        Self {
            kind,
            path: path.to_owned(),
        }
    }

    pub fn last_written(&self) -> io::Result<SystemTime> {
        newest_mtime(&self.path, self.kind.activity_depth())
    }

    /// Takes this dir as the source of a clone into a checkout that began at `checkout_started`.
    /// A Cargo target must be idle and fingerprinted before then: Cargo trusts a crate's output
    /// when its fingerprint is newer than each source file, without reading the sources, so a
    /// fingerprint written after the checkout began would vouch for sources it never saw. Other
    /// kinds have no fingerprints; their tool checks them against the lockfile.
    pub fn seed_source(&self, checkout_started: SystemTime) -> Result<SeedSource, SeedRefusal> {
        match self.kind.recognize {
            Recognize::CargoTag => match lock_target(&self.path) {
                Err(LockError::Building) => Err(SeedRefusal::Building),
                Err(LockError::Io(error)) => Err(SeedRefusal::Io(error)),
                Ok(locked) if fingerprinted_before(&self.path, checkout_started) => {
                    Ok(SeedSource::Cargo(locked))
                }
                Ok(_) => Err(SeedRefusal::TooNew),
            },
            Recognize::Named { .. } => Ok(SeedSource::Plain(self.path.clone())),
        }
    }
}

/// A build dir held still for cloning.
pub enum SeedSource {
    Cargo(LockedTarget),
    Plain(PathBuf),
}

impl SeedSource {
    pub fn path(&self) -> &Path {
        match self {
            Self::Cargo(locked) => locked.path(),
            Self::Plain(path) => path,
        }
    }
}

pub enum SeedRefusal {
    Building,
    /// A fingerprint was written after the new checkout began.
    TooNew,
    Io(io::Error),
}

fn fingerprinted_before(target: &Path, time: SystemTime) -> bool {
    profile_dirs(target).is_ok_and(|profiles| {
        profiles
            .iter()
            .flat_map(|profile| subdirs(&profile.join(".fingerprint")))
            .flat_map(|unit| entries(&unit))
            .filter_map(|file| {
                fs::metadata(file.path)
                    .and_then(|meta| meta.modified())
                    .ok()
            })
            .all(|modified| modified < time)
    })
}

/// Lazy, because a step for a Cargo target holds that target's lock files open: planning them all
/// first would run out of file descriptors (launchd gives a job 256). It also dates each folder
/// right before its removal rather than when the run began.
pub fn plan<'a>(
    collector: &Collector,
    kind: &'static BuildDirKind,
    context: &'a Context<'a>,
) -> impl Iterator<Item = Step> + use<'a> {
    let threshold = context.settings.idle(collector, kind.idle);
    context
        .survey()
        .build_dirs
        .iter()
        .filter(move |dir| dir.kind.name == kind.name)
        .filter_map(move |dir| match kind.recognize {
            Recognize::CargoTag => cargo_target(dir, threshold, context.env.now),
            Recognize::Named { .. } => project_dir(dir, threshold, context),
        })
}

/// A target is idle when no build wrote to `target/<profile>/<dir>` for a while; Cargo's locks
/// catch a build starting now.
fn cargo_target(dir: &BuildDir, threshold: Duration, now: SystemTime) -> Option<Step> {
    let path = &dir.path;
    let shown = path.display();
    let idle = match dir.last_written() {
        Ok(built) => now.duration_since(built).unwrap_or_default(),
        Err(error) => return Some(Step::Problem(format!("{shown}: {error}"))),
    };
    (idle > threshold).then(|| match lock_target(path) {
        Ok(locked) => Step::Act {
            what: format!("remove {shown} (idle {})", days(idle)),
            effect: Effect::RemoveCargoTarget(locked),
        },
        Err(LockError::Building) => Step::Note(format!("keep {shown}: Cargo is building in it")),
        Err(LockError::Io(error)) => Step::Problem(format!("lock {shown}: {error}")),
    })
}

/// Without a lock to consult, a folder counts as used when its tool wrote to it, when git
/// recorded activity in its checkout, or while a process works inside the checkout.
fn project_dir(dir: &BuildDir, threshold: Duration, context: &Context) -> Option<Step> {
    let path = &dir.path;
    let shown = path.display();
    let written = match dir.last_written() {
        Ok(written) => written,
        Err(error) => return Some(Step::Problem(format!("{shown}: {error}"))),
    };
    let project = path.parent().unwrap_or(path);
    let checkout = Checkout::containing(project);
    let last_used = checkout
        .as_ref()
        .and_then(Checkout::last_activity)
        .map_or(written, |activity| activity.max(written));
    let idle = context
        .env
        .now
        .duration_since(last_used)
        .unwrap_or_default();
    let cwds = &context.env.cwds;
    let in_use = match &checkout {
        Some(checkout) => checkout.in_use(cwds),
        None => cwds.iter().any(|cwd| cwd.starts_with(project)),
    };
    match (idle > threshold, in_use) {
        (false, _) => None,
        (true, true) => Some(Step::Note(format!(
            "keep {shown}: a process runs in its project"
        ))),
        (true, false) => Some(Step::Act {
            what: format!("remove {shown} (idle {})", days(idle)),
            effect: Effect::RemoveDir(path.to_owned()),
        }),
    }
}

/// Lock files in a Cargo profile dir. Cargo 1.99 holds `.cargo-lock` shared and the other two
/// exclusively for a whole build; older Cargo has only `.cargo-lock`.
const CARGO_LOCKS: [&str; 3] = [".cargo-lock", ".cargo-build-lock", ".cargo-artifact-lock"];

enum LockError {
    Building,
    Io(io::Error),
}

/// A Cargo target dir whose locks this value holds, so no build writes to it until it drops.
pub struct LockedTarget {
    path: PathBuf,
    _locks: Vec<File>,
}

impl LockedTarget {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Takes every Cargo lock in the target exclusively; fails with `Building` when a build holds any,
/// and with `Io` when part of the target is unreadable, since a lock there would go unseen.
fn lock_target(target: &Path) -> Result<LockedTarget, LockError> {
    let locks = profile_dirs(target)
        .map_err(LockError::Io)?
        .iter()
        .flat_map(|profile| CARGO_LOCKS.map(|name| profile.join(name)))
        .filter(|lock| lock.is_file())
        .map(|lock| lock_exclusive(&lock))
        .collect::<Result<Vec<File>, LockError>>()?;
    Ok(LockedTarget {
        path: target.to_owned(),
        _locks: locks,
    })
}

/// `target/<profile>`, plus `target/<triple>/<profile>` for cross builds and nested targets such
/// as rust-analyzer's. Every profile dir holds a `.cargo-lock`.
fn profile_dirs(target: &Path) -> io::Result<Vec<PathBuf>> {
    let with_nested = try_subdirs(target)?
        .into_iter()
        .map(|dir| {
            let nested = try_subdirs(&dir)?;
            Ok(std::iter::once(dir).chain(nested))
        })
        .collect::<io::Result<Vec<_>>>()?;
    Ok(with_nested
        .into_iter()
        .flatten()
        .filter(|dir| dir.join(".cargo-lock").is_file())
        .collect())
}

fn lock_exclusive(path: &Path) -> Result<File, LockError> {
    let file = File::open(path).map_err(LockError::Io)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(LockError::Building),
        Err(TryLockError::Error(error)) => Err(LockError::Io(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Settings;
    use crate::env::testing::scripted;

    fn target(root: &Path) -> PathBuf {
        let target = root.join("target");
        fs::create_dir_all(target.join("debug/deps")).unwrap();
        fs::write(target.join("CACHEDIR.TAG"), "# created by cargo.\n").unwrap();
        File::create(target.join("debug/.cargo-lock")).unwrap();
        target
    }

    #[test]
    fn a_build_holding_any_lock_keeps_the_target() {
        let _guard = crate::FORK_GUARD
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let root = tempfile::tempdir().unwrap();
        let target = target(root.path());
        let shared = File::open(target.join("debug/.cargo-lock")).unwrap();
        shared.lock_shared().unwrap();
        assert!(matches!(lock_target(&target), Err(LockError::Building)));
        drop(shared);

        let cross = target.join("aarch64-apple-darwin/debug");
        fs::create_dir_all(&cross).unwrap();
        let cross_lock = File::create(cross.join(".cargo-lock")).unwrap();
        cross_lock.lock().unwrap();
        assert!(matches!(lock_target(&target), Err(LockError::Building)));
        drop(cross_lock);

        let locked = lock_target(&target).ok().unwrap();
        let build = File::open(target.join("debug/.cargo-lock")).unwrap();
        assert!(build.try_lock().is_err());
        drop(locked);
        assert!(build.try_lock().is_ok());
    }

    #[test]
    fn idle_targets_are_removed_and_fresh_ones_kept() {
        let root = tempfile::tempdir().unwrap();
        let target = BuildDir::new(&CARGO_TARGETS, &target(root.path()));
        let later = SystemTime::now() + Duration::from_secs(8 * DAY);
        assert!(matches!(
            cargo_target(&target, CARGO_TARGETS.idle, later),
            Some(Step::Act { .. })
        ));
        assert!(cargo_target(&target, CARGO_TARGETS.idle, SystemTime::now()).is_none());
    }

    #[test]
    fn an_unreadable_profile_is_an_error_rather_than_unlocked() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let path = target(root.path());
        let profile = path.join("debug");
        fs::set_permissions(&profile, fs::Permissions::from_mode(0o000)).unwrap();
        let locked = lock_target(&path);
        let step = cargo_target(
            &BuildDir::new(&CARGO_TARGETS, &path),
            CARGO_TARGETS.idle,
            SystemTime::now() + Duration::from_secs(8 * DAY),
        );
        fs::set_permissions(&profile, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(matches!(locked, Err(LockError::Io(_))));
        assert!(matches!(step, Some(Step::Problem(_))));
    }

    /// Holding every idle target's locks at once ran a launchd job out of file descriptors.
    #[test]
    fn planning_locks_one_target_at_a_time() {
        let _guard = crate::FORK_GUARD
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let root = tempfile::tempdir().unwrap();
        let targets = ["a", "b", "c"].map(|project| target(&root.path().join("src").join(project)));
        let later = SystemTime::now() + Duration::from_secs(8 * DAY);
        let env = scripted(root.path(), later, &[], |_, _, _| Ok(String::new()));
        let settings = Settings::parse("roots = [\"~/src\"]", root.path()).unwrap();
        let context = Context::new(&env, &settings);
        let locked = || {
            targets
                .iter()
                .filter(|target| matches!(lock_target(target), Err(LockError::Building)))
                .count()
        };
        let held: Vec<usize> = Collector::BuildDirs(&CARGO_TARGETS)
            .plan(&context)
            .map(|_step| locked())
            .collect();
        assert_eq!(held, [1, 1, 1]);
        assert_eq!(locked(), 0);
    }

    #[test]
    fn seeds_only_from_targets_fingerprinted_before_the_checkout() {
        let _guard = crate::FORK_GUARD
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let root = tempfile::tempdir().unwrap();
        let target = BuildDir::new(&CARGO_TARGETS, &target(root.path()));
        let before = SystemTime::now() - Duration::from_secs(60);
        let unit = target.path.join("debug/.fingerprint/app-1234");
        fs::create_dir_all(&unit).unwrap();
        fs::write(unit.join("dep-bin-app"), "").unwrap();
        assert!(matches!(
            target.seed_source(before),
            Err(SeedRefusal::TooNew)
        ));
        let after = SystemTime::now() + Duration::from_secs(60);
        assert!(target.seed_source(after).is_ok());
    }

    #[test]
    fn named_kinds_need_their_proof() {
        let root = tempfile::tempdir().unwrap();
        let venv = root.path().join(".venv");
        fs::create_dir_all(&venv).unwrap();
        fs::write(venv.join("pyvenv.cfg"), "").unwrap();
        assert!(!PYTHON_VENVS.matches(&venv));
        fs::write(root.path().join("uv.lock"), "").unwrap();
        assert!(PYTHON_VENVS.matches(&venv));
        assert!(!NODE_MODULES.matches(&venv));
    }
}
