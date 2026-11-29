//! `reclaim hook install|remove`: registers `reclaim seed` as a git config hook in the global
//! config. Config hooks run beside a repository's own hooks, husky's included, so
//! every repository gets seeding without touching its `.git/hooks`.

use crate::HookAction;
use crate::env::Env;
use std::path::Path;

const KEY: &str = "hook.reclaim-seed";

pub fn apply(action: HookAction, env: &Env) -> Result<(), String> {
    let git = |args: &[&str]| env.run(&env.home, "git", args).map(drop);
    match action {
        HookAction::Install => {
            let exe = std::env::current_exe().map_err(|error| format!("own path: {error}"))?;
            git(&[
                "config",
                "--global",
                &format!("{KEY}.event"),
                "post-checkout",
            ])?;
            git(&[
                "config",
                "--global",
                &format!("{KEY}.command"),
                &command(&exe),
            ])?;
            println!("reclaim: new git worktrees now get build output cloned from their siblings");
            Ok(())
        }
        HookAction::Remove => git(&["config", "--global", "--remove-section", KEY])
            .map_err(|error| format!("no reclaim hook to remove: {error}")),
    }
}

/// The hook's shell command; git appends the hook's arguments to it. The test keeps `git
/// worktree add` working after reclaim is uninstalled, since git fails the command when a hook
/// fails.
fn command(exe: &Path) -> String {
    let exe = quote(&exe.to_string_lossy());
    format!("[ ! -x {exe} ] || exec {exe} seed")
}

fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_quotes_the_path() {
        assert_eq!(
            command(Path::new("/Users/o'neil/bin/reclaim")),
            r"[ ! -x '/Users/o'\''neil/bin/reclaim' ] || exec '/Users/o'\''neil/bin/reclaim' seed"
        );
    }
}
