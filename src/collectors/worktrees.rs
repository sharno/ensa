//! Removes linked worktrees whose work landed: every change is on the default branch, nothing is
//! uncommitted, git saw no activity for a while, and nothing holds the worktree. `git worktree
//! remove` itself refuses a worktree with modified or untracked files, so even a wrong verdict
//! cannot lose uncommitted work.

use super::{Collector, Context};
use crate::checkout::Checkout;
use crate::env::Env;
use crate::step::{Branch, Effect, Step, days};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const WHAT: &str =
    "linked git worktrees whose changes are all on the default branch, clean and idle 14 days";

pub const IDLE: Duration = Duration::from_secs(14 * 86_400);

/// Refs tried in order for the remote's default branch.
const DEFAULT_BRANCHES: [&str; 3] = [
    "refs/remotes/origin/HEAD",
    "refs/remotes/origin/main",
    "refs/remotes/origin/master",
];

#[derive(Debug, PartialEq, Eq)]
enum Landed {
    /// The default branch contains HEAD itself.
    AsCommits,
    /// The default branch holds every change on the branch under other commits: a squash or
    /// rebase merge.
    AsChanges,
    No,
}

pub fn plan(collector: &Collector, context: &Context) -> Vec<Step> {
    let env = context.env;
    let threshold = context.settings.idle(collector, IDLE);
    let idle: Vec<(Checkout, Duration)> = context
        .survey()
        .repositories
        .iter()
        .flat_map(Checkout::linked_worktrees)
        .filter_map(|root| Checkout::at(&root))
        .filter_map(|worktree| {
            let idle = env.now.duration_since(worktree.last_activity()?).ok()?;
            (idle > threshold).then_some((worktree, idle))
        })
        .collect();
    // Fetch each repository once, so the checks see what landed upstream.
    let repositories: BTreeSet<PathBuf> = idle
        .iter()
        .filter_map(|(worktree, _)| worktree.main_root())
        .collect();
    let fetches = repositories.into_iter().filter_map(|main| {
        env.run(&main, "git", &["fetch", "--quiet", "origin"])
            .err()
            .map(|error| Step::Note(format!("checks use the last fetch: {error}")))
    });
    // `chain` drains the fetches before judging any worktree.
    fetches
        .chain(
            idle.into_iter()
                .filter_map(|(worktree, idle)| judge(worktree, idle, env)),
        )
        .collect()
}

fn judge(worktree: Checkout, idle: Duration, env: &Env) -> Option<Step> {
    let shown = worktree.root.display().to_string();
    let Some(main) = worktree.main_root() else {
        return Some(Step::Problem(format!(
            "{shown}: cannot find its main checkout"
        )));
    };
    match env.run(&worktree.root, "git", &["status", "--porcelain"]) {
        Err(error) => Some(Step::Problem(error)),
        Ok(changes) if !changes.trim().is_empty() => None,
        Ok(_) => {
            let how = match landed(&worktree.root, env) {
                Landed::No => return None,
                Landed::AsCommits => "on the default branch",
                Landed::AsChanges => "its changes are on the default branch",
            };
            match (hold(&worktree, &env.cwds), branch(&worktree.root, env)) {
                (Some(reason), _) => {
                    Some(Step::Note(format!("keep {shown}: landed, but {reason}")))
                }
                (None, Err(error)) => Some(Step::Problem(format!("{shown}: {error}"))),
                (None, Ok(branch)) => {
                    let with_branch = match &branch {
                        Branch::Keep => String::new(),
                        Branch::Delete { reference, .. } => format!(
                            " and branch {}",
                            reference.trim_start_matches("refs/heads/")
                        ),
                    };
                    Some(Step::Act {
                        what: format!(
                            "remove worktree {shown}{with_branch} ({how}, idle {})",
                            days(idle)
                        ),
                        effect: Effect::RemoveWorktree {
                            main,
                            worktree: worktree.root,
                            branch,
                        },
                    })
                }
            }
        }
    }
}

/// Whether the worktree's branch goes with it. Its changes landed, so only the name is lost, but
/// the default branch stays: a linked worktree may be the one that has it checked out.
fn branch(root: &Path, env: &Env) -> Result<Branch, String> {
    let commit = env.run(root, "git", &["rev-parse", "HEAD"])?;
    // Fails on a detached HEAD.
    let reference = env
        .run(root, "git", &["symbolic-ref", "--quiet", "HEAD"])
        .ok();
    let remote_default = env
        .run(
            root,
            "git",
            &[
                "symbolic-ref",
                "--quiet",
                "--short",
                "refs/remotes/origin/HEAD",
            ],
        )
        .ok()
        .and_then(|name| name.trim().strip_prefix("origin/").map(str::to_owned));
    let is_default = |reference: &str| {
        let name = reference.trim_start_matches("refs/heads/");
        ["main", "master"].contains(&name) || remote_default.as_deref() == Some(name)
    };
    Ok(match reference.as_deref().map(str::trim) {
        None => Branch::Keep,
        Some(reference) if is_default(reference) => Branch::Keep,
        Some(reference) => Branch::Delete {
            reference: reference.to_owned(),
            commit: commit.trim().to_owned(),
        },
    })
}

/// Why a landed worktree still stays, if it does.
fn hold(worktree: &Checkout, cwds: &[PathBuf]) -> Option<&'static str> {
    [
        (worktree.is_locked(), "locked by its tool"),
        (worktree.in_use(cwds), "a process runs in it"),
        // A submodule can hold commits pushed nowhere, and git refuses without --force anyway.
        (
            worktree.has_checked_out_submodules(),
            "it has checked-out submodules, which git removes only with --force",
        ),
    ]
    .into_iter()
    .find_map(|(held, reason)| held.then_some(reason))
}

fn landed(root: &Path, env: &Env) -> Landed {
    let base = DEFAULT_BRANCHES.iter().find(|branch| {
        env.run(root, "git", &["rev-parse", "--verify", "--quiet", branch])
            .is_ok()
    });
    match base {
        None => Landed::No,
        Some(base) if contains_head(root, env, base) => Landed::AsCommits,
        Some(base) if changes_on(root, env, base) => Landed::AsChanges,
        Some(_) => Landed::No,
    }
}

/// Whether `base` contains HEAD. A commit missing locally contains nothing.
fn contains_head(root: &Path, env: &Env, base: &str) -> bool {
    env.run(root, "git", &["merge-base", "--is-ancestor", "HEAD", base])
        .is_ok()
}

/// Whether merging HEAD into `base` would change nothing, so every change on the branch is
/// already there, however it got there. Needs no forge or network, unlike asking for merged pull
/// requests. A conflict counts as not landed, which keeps a branch whose lines `base` changed
/// again since, and so does an error from git older than 2.38, which lacks `--write-tree`.
fn changes_on(root: &Path, env: &Env, base: &str) -> bool {
    let merged = env.run(root, "git", &["merge-tree", "--write-tree", base, "HEAD"]);
    let tree = env.run(root, "git", &["rev-parse", &format!("{base}^{{tree}}")]);
    match (merged, tree) {
        (Ok(merged), Ok(tree)) => merged.lines().next().map(str::trim) == Some(tree.trim()),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::testing::{self, git};
    use std::fs;
    use std::time::SystemTime;

    fn commit_file(dir: &Path, name: &str, contents: &str) {
        fs::write(dir.join(name), contents).unwrap();
        git(dir, &["add", name]);
        git(dir, &["commit", "-m", name]);
    }

    #[test]
    fn landed_covers_merges_squashes_and_pending_work() {
        let _guard = crate::FORK_GUARD
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        git(root, &["init", "--bare", "origin.git"]);
        git(root, &["clone", "origin.git", "main"]);
        let main = root.join("main");
        commit_file(&main, "base.txt", "base\n");
        git(&main, &["push", "origin", "HEAD:main"]);
        git(&main, &["remote", "set-head", "origin", "main"]);

        git(&main, &["worktree", "add", "-b", "merged", "../merged"]);
        git(&main, &["worktree", "add", "-b", "squashed", "../squashed"]);
        commit_file(&root.join("squashed"), "feature.txt", "one\n");
        commit_file(&root.join("squashed"), "feature.txt", "one\ntwo\n");
        git(&main, &["worktree", "add", "-b", "pending", "../pending"]);
        commit_file(&root.join("pending"), "pending.txt", "work\n");

        // Land `squashed` as one new commit, the way a squash merge does.
        git(&main, &["merge", "--squash", "squashed"]);
        git(&main, &["commit", "-m", "squash"]);
        git(&main, &["push", "origin", "HEAD:main"]);
        git(&main, &["fetch", "origin"]);

        let env = testing::system(root, SystemTime::now());
        assert_eq!(landed(&root.join("merged"), &env), Landed::AsCommits);
        assert_eq!(landed(&root.join("squashed"), &env), Landed::AsChanges);
        assert_eq!(landed(&root.join("pending"), &env), Landed::No);

        // The default branch stays; a landed one goes with its worktree.
        assert!(matches!(branch(&main, &env), Ok(Branch::Keep)));
        let squashed = root.join("squashed");
        let effect = Effect::RemoveWorktree {
            main: main.clone(),
            branch: branch(&squashed, &env).unwrap(),
            worktree: squashed,
        };
        crate::step::apply(effect, &env).unwrap();
        let branches = std::process::Command::new("git")
            .args(["branch", "--format=%(refname:short)"])
            .current_dir(&main)
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&branches.stdout),
            "main\nmerged\npending\n"
        );
    }
}
