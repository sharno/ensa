//! What collectors read from the machine: home, the time, programs and running processes. All of
//! it is gathered here once, so the collectors stay deterministic given an `Env`.

use crate::platform::Platform;
use std::env;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

/// Runs external programs. Collectors reach programs only through this, so tests script their
/// output instead of needing the tools installed.
pub trait Runner {
    /// Runs a program to completion: its stdout on success, its stderr on failure.
    fn run(&self, dir: &Path, program: &str, args: &[&str]) -> Result<String, String>;
    fn on_path(&self, program: &str) -> bool;
}

/// Runs real programs found on `path`.
pub struct System {
    path: OsString,
}

impl Runner for System {
    fn run(&self, dir: &Path, program: &str, args: &[&str]) -> Result<String, String> {
        let shown = format!("{program} {}", args.join(" "));
        // Setting PATH on the command also makes it the PATH that resolves `program`.
        let output = Command::new(program)
            .args(args)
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

    fn on_path(&self, program: &str) -> bool {
        env::split_paths(&self.path).any(|dir| dir.join(program).is_file())
    }
}

pub struct Env {
    pub home: PathBuf,
    pub now: SystemTime,
    pub platform: Platform,
    /// Working directories of this user's processes; see `Platform::process_cwds`.
    pub cwds: Vec<PathBuf>,
    /// `$XDG_CONFIG_HOME`, or `~/.config`.
    pub config_home: PathBuf,
    /// `$XDG_STATE_HOME`, or `~/.local/state`.
    pub state_home: PathBuf,
    /// The PATH programs run with, kept for schedulers that start jobs with a minimal one.
    pub path: OsString,
    runner: Box<dyn Runner>,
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
        let xdg = |name: &str, fallback: &str| {
            env::var_os(name)
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(fallback))
        };
        let path = search_path(&home, env::var_os("PATH").unwrap_or_default())?;
        Ok(Self {
            config_home: xdg("XDG_CONFIG_HOME", ".config"),
            state_home: xdg("XDG_STATE_HOME", ".local/state"),
            runner: Box::new(System { path: path.clone() }),
            path,
            home,
            now: SystemTime::now(),
            platform,
            cwds: Vec::new(),
        })
    }

    pub fn on_path(&self, program: &str) -> bool {
        self.runner.on_path(program)
    }

    /// Runs a program to completion: its stdout on success, its stderr on failure.
    pub fn run<S: AsRef<str>>(
        &self,
        dir: &Path,
        program: &str,
        args: &[S],
    ) -> Result<String, String> {
        let args: Vec<&str> = args.iter().map(AsRef::as_ref).collect();
        self.runner.run(dir, program, &args)
    }
}

/// Schedulers start jobs with a minimal PATH, so add where developer tools usually live.
/// Where to find this program later, for a schedule or a hook that outlives this run. Homebrew
/// runs it from `<prefix>/Cellar/<formula>/<version>/bin`, which an upgrade deletes, so that maps
/// to the version-free `<prefix>/opt/<formula>/bin` link.
pub fn own_path() -> Result<PathBuf, String> {
    let exe = env::current_exe().and_then(std::fs::canonicalize);
    exe.map(|exe| stable_path(&exe))
        .map_err(|error| format!("cannot find this program: {error}"))
}

fn stable_path(exe: &Path) -> PathBuf {
    let parts: Vec<&OsStr> = exe.iter().collect();
    let cellar = parts.iter().position(|part| *part == "Cellar");
    match cellar.map(|at| parts.split_at(at)) {
        Some((prefix, [_cellar, formula, _version, rest @ ..])) => prefix
            .iter()
            .chain([&OsStr::new("opt"), formula])
            .chain(rest)
            .collect(),
        _ => exe.to_owned(),
    }
}

fn search_path(home: &Path, inherited: OsString) -> Result<OsString, String> {
    let usual = [
        home.join(".cargo/bin"),
        home.join(".local/bin"),
        home.join(".nix-profile/bin"),
        home.join(".pyenv/bin"),
        PathBuf::from("/nix/var/nix/profiles/default/bin"),
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/home/linuxbrew/.linuxbrew/bin"),
    ];
    env::join_paths(env::split_paths(&inherited).chain(usual))
        .map_err(|error| format!("PATH: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn homebrew_cellar_paths_map_to_the_opt_link() {
        assert_eq!(
            stable_path(Path::new("/opt/homebrew/Cellar/reclaim/0.2.0/bin/reclaim")),
            Path::new("/opt/homebrew/opt/reclaim/bin/reclaim")
        );
        assert_eq!(
            stable_path(Path::new("/home/u/.cargo/bin/reclaim")),
            Path::new("/home/u/.cargo/bin/reclaim")
        );
    }
}

#[cfg(test)]
pub mod testing {
    use super::*;

    type Script = Box<dyn Fn(&Path, &str, &[&str]) -> Result<String, String>>;

    /// A runner answering from a script. `installed` lists the programs it pretends exist.
    pub struct Scripted {
        installed: Vec<&'static str>,
        script: Script,
    }

    impl Runner for Scripted {
        fn run(&self, dir: &Path, program: &str, args: &[&str]) -> Result<String, String> {
            (self.script)(dir, program, args)
        }

        fn on_path(&self, program: &str) -> bool {
            self.installed.contains(&program)
        }
    }

    /// An `Env` rooted at `home` whose programs answer from `script`.
    pub fn scripted(
        home: &Path,
        now: SystemTime,
        installed: &[&'static str],
        script: impl Fn(&Path, &str, &[&str]) -> Result<String, String> + 'static,
    ) -> Env {
        with_runner(
            home,
            now,
            Box::new(Scripted {
                installed: installed.to_vec(),
                script: Box::new(script),
            }),
        )
    }

    /// An `Env` rooted at `home` that runs real programs, for tests of git itself.
    pub fn system(home: &Path, now: SystemTime) -> Env {
        let path = env::var_os("PATH").unwrap_or_default();
        with_runner(home, now, Box::new(System { path }))
    }

    /// Runs git for a test's fixture, isolated from the user's config and the hooks in it.
    pub fn git(dir: &Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
            .args([
                "-c",
                "init.defaultBranch=main",
                "-c",
                "commit.gpgsign=false",
            ])
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
    }

    fn with_runner(home: &Path, now: SystemTime, runner: Box<dyn Runner>) -> Env {
        Env {
            home: home.to_owned(),
            now,
            platform: Platform::current().unwrap(),
            cwds: Vec::new(),
            config_home: home.join(".config"),
            state_home: home.join(".local/state"),
            path: OsString::new(),
            runner,
        }
    }
}
