//! What collectors read from the machine: home, the time, programs and running processes.

use crate::platform::Platform;
use std::env;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

pub struct Env {
    pub home: PathBuf,
    pub now: SystemTime,
    pub platform: Platform,
    /// Working directories of this user's processes; see `Platform::process_cwds`.
    pub cwds: Vec<PathBuf>,
    path: OsString,
}

impl Env {
    pub fn from_process(platform: Platform) -> Result<Self, String> {
        Ok(Self {
            cwds: platform.process_cwds()?,
            ..Self::without_processes(platform)?
        })
    }

    /// For commands that never delete, so they need not know which directories are in use.
    pub fn without_processes(platform: Platform) -> Result<Self, String> {
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or("HOME is not set")?;
        Ok(Self {
            path: search_path(&home, env::var_os("PATH").unwrap_or_default())?,
            home,
            now: SystemTime::now(),
            platform,
            cwds: Vec::new(),
        })
    }

    pub fn on_path(&self, program: &str) -> bool {
        env::split_paths(&self.path).any(|dir| dir.join(program).is_file())
    }

    pub fn path(&self) -> &OsString {
        &self.path
    }

    /// Runs a program to completion; its stdout on success, its stderr on failure.
    pub fn run<S: AsRef<str>>(
        &self,
        dir: &Path,
        program: &str,
        args: &[S],
    ) -> Result<String, String> {
        let args: Vec<&str> = args.iter().map(AsRef::as_ref).collect();
        let shown = format!("{program} {}", args.join(" "));
        // Setting PATH on the command also makes it the PATH that resolves `program`.
        let output = Command::new(program)
            .args(&args)
            .current_dir(dir)
            .env("PATH", &self.path)
            .output()
            .map_err(|error| format!("{shown}: {error}"))?;
        match output.status.success() {
            true => Ok(String::from_utf8_lossy(&output.stdout).into_owned()),
            false => Err(format!(
                "{shown}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )),
        }
    }

    #[cfg(test)]
    pub fn for_test(home: &Path, now: SystemTime) -> Self {
        Self {
            home: home.to_owned(),
            now,
            platform: Platform::current().unwrap(),
            cwds: Vec::new(),
            path: env::var_os("PATH").unwrap_or_default(),
        }
    }
}

/// Schedulers start jobs with a minimal PATH, so add where developer tools usually live.
fn search_path(home: &Path, inherited: OsString) -> Result<OsString, String> {
    let usual = [
        home.join(".cargo/bin"),
        home.join(".local/bin"),
        home.join(".nix-profile/bin"),
        PathBuf::from("/nix/var/nix/profiles/default/bin"),
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/home/linuxbrew/.linuxbrew/bin"),
    ];
    env::join_paths(env::split_paths(&inherited).chain(usual))
        .map_err(|error| format!("PATH: {error}"))
}
