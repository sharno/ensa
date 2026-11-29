//! `ensa hook install|remove`: registers `ensa seed` as a git config hook in the global
//! config. Config hooks run beside a repository's own hooks, husky's included, so
//! every repository gets seeding without touching its `.git/hooks`.

use crate::HookAction;
use crate::env::{Env, own_path};
use std::path::Path;

const KEY: &str = "hook.ensa-seed";

pub fn apply(action: HookAction, env: &Env) -> Result<(), String> {
    let git = |args: &[&str]| env.run(&env.home, "git", args).map(drop);
    match action {
        HookAction::Install => {
            let exe = own_path()?;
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
            println!("ensa: new git worktrees now get build output cloned from their siblings");
            Ok(())
        }
        HookAction::Remove => git(&["config", "--global", "--remove-section", KEY])
            .map_err(|error| format!("remove the ensa hook: {error}")),
    }
}

/// The hook's shell command; git appends the hook's arguments to it. The test keeps `git
/// worktree add` working after ensa is uninstalled, since git fails the command when a hook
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
            command(Path::new("/Users/o'neil/bin/ensa")),
            r"[ ! -x '/Users/o'\''neil/bin/ensa' ] || exec '/Users/o'\''neil/bin/ensa' seed"
        );
    }
}
