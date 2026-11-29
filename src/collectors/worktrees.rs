//! Removes linked worktrees whose work landed: merged, nothing uncommitted, no git activity for a
//! while, not locked, and no process inside. `git worktree remove` itself refuses a worktree with
//! modified or untracked files, so even a wrong merge verdict cannot lose uncommitted work.

use super::{Collector, Context};
use crate::checkout::Checkout;
use crate::env::Env;
use crate::step::{Effect, Step, days};
use serde::Deserialize;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const WHAT: &str = "linked git worktrees merged upstream, clean and idle 14 days; `git worktree add` restores them";

pub const IDLE: Duration = Duration::from_secs(14 * 86_400);

/// Refs tried in order for the remote's default branch.
const DEFAULT_BRANCHES: [&str; 3] = [
    "refs/remotes/origin/HEAD",
    "refs/remotes/origin/main",
    "refs/remotes/origin/master",
];

/// Whether merged pull requests can be looked up. Without `gh`, only commits that reached the
/// default branch unchanged count as merged, so squash-merged worktrees are kept.
#[derive(Clone, Copy)]
enum PullRequests {
    Gh,
    Unavailable,
}

enum Merge {
    Merged(&'static str),
    Unmerged,
    Unknown(String),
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
    let pull_requests = match env.on_path("gh") {
        true => PullRequests::Gh,
        false => PullRequests::Unavailable,
    };
    let gh_note = match (pull_requests, idle.is_empty()) {
        (PullRequests::Unavailable, false) => Some(Step::Note(
            "gh is not installed, so squash-merged worktrees are kept".to_owned(),
        )),
        _ => None,
    };
    // Fetch each repository once, so merge checks see what landed upstream.
    let repositories: BTreeSet<PathBuf> = idle
        .iter()
        .filter_map(|(worktree, _)| worktree.main_root())
        .collect();
    let fetches = repositories.into_iter().filter_map(|main| {
        env.run(&main, "git", &["fetch", "--quiet", "origin"])
            .err()
            .map(|error| Step::Note(format!("merge checks use the last fetch: {error}")))
    });
    // `chain` drains the fetches before judging any worktree.
    gh_note
        .into_iter()
        .chain(fetches)
        .chain(
            idle.into_iter()
                .filter_map(|(worktree, idle)| judge(worktree, idle, pull_requests, env)),
        )
        .collect()
}

fn judge(
    worktree: Checkout,
    idle: Duration,
    pull_requests: PullRequests,
    env: &Env,
) -> Option<Step> {
    let shown = worktree.root.display().to_string();
    let Some(main) = worktree.main_root() else {
        return Some(Step::Problem(format!(
            "{shown}: cannot find its main checkout"
        )));
    };
    match env.run(&worktree.root, "git", &["status", "--porcelain"]) {
        Err(error) => Some(Step::Problem(error)),
        Ok(changes) if !changes.trim().is_empty() => None,
        Ok(_) => match (
            merged(&worktree.root, pull_requests, env),
            hold(&worktree, &env.cwds),
        ) {
            (Merge::Unmerged, _) => None,
            (Merge::Unknown(error), _) => Some(Step::Note(format!("keep {shown}: {error}"))),
            (Merge::Merged(_), Some(reason)) => {
                Some(Step::Note(format!("keep {shown}: merged, but {reason}")))
            }
            (Merge::Merged(how), None) => Some(Step::Act {
                what: format!("remove worktree {shown} ({how}, idle {})", days(idle)),
                effect: Effect::RemoveWorktree {
                    main,
                    worktree: worktree.root,
                },
            }),
        },
    }
}

/// Why a merged worktree still stays, if it does.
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

/// Whether every commit in the worktree reached the default branch, directly or through a
/// merged pull request. A squash merge rewrites the commits, so only the PR shows they landed.
fn merged(root: &Path, pull_requests: PullRequests, env: &Env) -> Merge {
    let on_default = DEFAULT_BRANCHES
        .iter()
        .find(|branch| {
            env.run(root, "git", &["rev-parse", "--verify", "--quiet", branch])
                .is_ok()
        })
        .is_some_and(|branch| contains_head(root, env, branch));
    let branch = env
        .run(root, "git", &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .ok()
        .map(|branch| branch.trim().to_owned());
    match (on_default, branch, pull_requests) {
        (true, _, _) => Merge::Merged("on the default branch"),
        // A detached HEAD with commits of its own has no PR to check.
        (false, None, _) | (false, Some(_), PullRequests::Unavailable) => Merge::Unmerged,
        (false, Some(branch), PullRequests::Gh) => match merged_pr_heads(root, env, &branch) {
            Err(error) => Merge::Unknown(error),
            Ok(heads) if heads.iter().any(|head| contains_head(root, env, head)) => {
                Merge::Merged("its PR merged")
            }
            Ok(_) => Merge::Unmerged,
        },
    }
}

/// Whether `commit` contains HEAD. A commit missing locally contains nothing.
fn contains_head(root: &Path, env: &Env, commit: &str) -> bool {
    env.run(
        root,
        "git",
        &["merge-base", "--is-ancestor", "HEAD", commit],
    )
    .is_ok()
}

#[derive(Deserialize)]
struct PullRequest {
    #[serde(rename = "headRefOid")]
    head: String,
}

/// Head commits of merged PRs from `branch`. A PR's head holds every commit pushed to it, so a
/// HEAD it contains has nothing left to land.
fn merged_pr_heads(root: &Path, env: &Env, branch: &str) -> Result<Vec<String>, String> {
    let json = env.run(
        root,
        "gh",
        &[
            "pr",
            "list",
            "--head",
            branch,
            "--state",
            "merged",
            "--json",
            "headRefOid",
            "--limit",
            "20",
        ],
    )?;
    serde_json::from_str::<Vec<PullRequest>>(&json)
        .map(|prs| prs.into_iter().map(|pr| pr.head).collect())
        .map_err(|error| format!("gh pr list: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use std::time::SystemTime;

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
            .args([
                "-c",
                "init.defaultBranch=main",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(status.status.success(), "git {args:?}: {status:?}");
    }

    #[test]
    fn merged_means_the_default_branch_has_every_commit() {
        let _guard = crate::FORK_GUARD
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        git(root, &["init", "--bare", "origin.git"]);
        git(root, &["clone", "origin.git", "main"]);
        let main = root.join("main");
        git(&main, &["commit", "--allow-empty", "-m", "first"]);
        git(&main, &["push", "origin", "HEAD:main"]);
        git(&main, &["remote", "set-head", "origin", "main"]);
        git(&main, &["worktree", "add", "-b", "landed", "../landed"]);
        git(&main, &["worktree", "add", "-b", "pending", "../pending"]);
        git(
            &root.join("pending"),
            &["commit", "--allow-empty", "-m", "unpushed"],
        );

        let env = Env::for_test(root, SystemTime::now());
        assert!(matches!(
            merged(&root.join("landed"), PullRequests::Unavailable, &env),
            Merge::Merged(_)
        ));
        assert!(matches!(
            merged(&root.join("pending"), PullRequests::Unavailable, &env),
            Merge::Unmerged
        ));
    }
}
