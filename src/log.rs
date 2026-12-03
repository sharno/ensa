//! A record of every deletion, in `$XDG_STATE_HOME/ensa/log` (default
//! `~/.local/state/ensa/log`), so a scheduled run never deletes something silently.

use crate::env::Env;
use crate::fsutil::human;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::PathBuf;

fn path(env: &Env) -> PathBuf {
    env.state_home.join("ensa/log")
}

/// What a step freed, as far as ensa can tell.
pub enum Freed {
    /// The size of the folder it removed.
    Measured(u64),
    /// The last line the cleanup tool printed, which usually says what it freed.
    Reported(String),
    Unknown,
}

impl Freed {
    pub fn detail(&self) -> Option<String> {
        match self {
            Self::Measured(bytes) => Some(human(*bytes)),
            Self::Reported(line) => Some(line.clone()),
            Self::Unknown => None,
        }
    }
}

pub fn append(env: &Env, collector: &str, what: &str, freed: &Freed) -> std::io::Result<()> {
    let path = path(env);
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let line = line(env, collector, what, freed);
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?
        .write_all(line.as_bytes())
}

fn line(env: &Env, collector: &str, what: &str, freed: &Freed) -> String {
    let detail = freed
        .detail()
        .map(|detail| format!("\t{detail}"))
        .unwrap_or_default();
    format!(
        "{}\t{collector}\t{what}{detail}\n",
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
            println!("ensa has not deleted anything yet");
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
        let removed = Freed::Measured(1_500_000_000);
        append(&env, "node-modules", "remove /x (idle 20d)", &removed).unwrap();
        let cleaned = Freed::Reported("freed approximately 2.1GB".to_owned());
        append(&env, "brew", "clean Homebrew downloads", &cleaned).unwrap();
        append(&env, "mise", "clean mise tool versions", &Freed::Unknown).unwrap();
        assert_eq!(
            fs::read_to_string(path(&env)).unwrap(),
            "2027-01-15T08:00:00Z\tnode-modules\tremove /x (idle 20d)\t1.5 GB\n\
             2027-01-15T08:00:00Z\tbrew\tclean Homebrew downloads\tfreed approximately 2.1GB\n\
             2027-01-15T08:00:00Z\tmise\tclean mise tool versions\n"
        );
    }
}
