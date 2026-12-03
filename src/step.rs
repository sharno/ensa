//! What a collector plans and how a planned deletion is carried out.

use crate::collectors::LockedTarget;
use crate::env::Env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub enum Step {
    Act {
        what: String,
        effect: Effect,
    },
    /// Something kept on purpose, or a check that could not decide; printed, not a failure.
    Note(String),
    Problem(String),
}

pub enum Effect {
    /// Holds the target's Cargo locks until it is gone, so no build starts in it meanwhile.
    RemoveCargoTarget(LockedTarget),
    RemoveDir(PathBuf),
    RemoveWorktree {
        main: PathBuf,
        worktree: PathBuf,
        branch: Branch,
    },
    Run {
        program: &'static str,
        args: Vec<String>,
    },
}

/// What happens to the branch a removed worktree had checked out.
pub enum Branch {
    /// A detached HEAD, or the default branch, which stays.
    Keep,
    /// A landed branch. It goes only if it still points at `commit`, so a commit made after the
    /// check keeps it.
    Delete { reference: String, commit: String },
}

/// Carries out an effect; returns a one-line summary of what the tool reported, if any.
pub fn apply(effect: Effect, env: &Env) -> Result<Option<String>, String> {
    match effect {
        Effect::RemoveCargoTarget(locked) => remove_dir(locked.path().to_owned()),
        Effect::RemoveDir(dir) => remove_dir(dir),
        Effect::RemoveWorktree {
            main,
            worktree,
            branch,
        } => {
            env.run(
                &main,
                "git",
                &["worktree", "remove", &worktree.to_string_lossy()],
            )?;
            // Tools nest worktrees one level down (`~/.codex/worktrees/<id>/<repo>`); drop the
            // parent once it is empty. remove_dir fails on a non-empty dir, which is the point.
            if let Some(parent) = worktree.parent() {
                let _ = fs::remove_dir(parent);
            }
            match branch {
                Branch::Keep => Ok(None),
                Branch::Delete { reference, commit } => env
                    .run(&main, "git", &["update-ref", "-d", &reference, &commit])
                    .map(|_| None),
            }
        }
        Effect::Run { program, args } => env.run(&env.home, program, &args).map(|stdout| {
            stdout
                .lines()
                .rev()
                .find(|line| !line.trim().is_empty())
                .map(str::to_owned)
        }),
    }
}

fn remove_dir(dir: PathBuf) -> Result<Option<String>, String> {
    fs::remove_dir_all(&dir)
        .map(|()| None)
        .map_err(|error| format!("{}: {error}", dir.display()))
}

impl Effect {
    /// The folder this effect deletes, if it deletes one.
    pub fn dir(&self) -> Option<&Path> {
        match self {
            Self::RemoveCargoTarget(locked) => Some(locked.path()),
            Self::RemoveDir(dir) => Some(dir),
            Self::RemoveWorktree { worktree, .. } => Some(worktree),
            Self::Run { .. } => None,
        }
    }
}

pub fn run(program: &'static str, args: &[&str]) -> Effect {
    Effect::Run {
        program,
        args: args.iter().map(|&arg| arg.to_owned()).collect(),
    }
}

pub fn days(duration: Duration) -> String {
    format!("{}d", duration.as_secs() / 86_400)
}
