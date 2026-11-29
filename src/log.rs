//! A record of every deletion, in `$XDG_STATE_HOME/reclaim/log` (default
//! `~/.local/state/reclaim/log`), so a scheduled run never deletes something silently.

use crate::env::Env;
use crate::fsutil::human;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::PathBuf;

fn path(env: &Env) -> PathBuf {
    env.state_home.join("reclaim/log")
}

pub fn append(env: &Env, collector: &str, what: &str, bytes: u64) -> std::io::Result<()> {
    let path = path(env);
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let line = line(env, collector, what, bytes);
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?
        .write_all(line.as_bytes())
}

fn line(env: &Env, collector: &str, what: &str, bytes: u64) -> String {
    let size = match bytes {
        0 => String::new(),
        _ => format!("\t{}", human(bytes)),
    };
    format!(
        "{}\t{collector}\t{what}{size}\n",
        humantime::format_rfc3339_seconds(env.now)
    )
}

pub fn show(env: &Env) -> Result<(), String> {
    let path = path(env);
    match fs::read_to_string(&path) {
        Ok(text) => {
            print!("{text}");
            Ok(())
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            println!("reclaim has not deleted anything yet");
            Ok(())
        }
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::testing;
    use std::time::{Duration, SystemTime};

    #[test]
    fn appends_timestamped_lines() {
        let home = tempfile::tempdir().unwrap();
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let env = testing::scripted(home.path(), now, &[], |_, program, _| {
            Err(format!("{program} should not run"))
        });
        append(&env, "node-modules", "remove /x (idle 20d)", 1_500_000_000).unwrap();
        append(&env, "brew", "clean Homebrew downloads", 0).unwrap();
        assert_eq!(
            fs::read_to_string(path(&env)).unwrap(),
            "2027-01-15T08:00:00Z\tnode-modules\tremove /x (idle 20d)\t1.5 GB\n\
             2027-01-15T08:00:00Z\tbrew\tclean Homebrew downloads\n"
        );
    }
}
