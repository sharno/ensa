//! Version managers whose installs projects pin: a version no project pins any more is deleted,
//! and the manager installs it again when a project asks. Each manager says how to list its
//! installs and where pins come from; one engine does the rest.

use super::{Context, Enablement};
use crate::env::Env;
use crate::fsutil::subdirs;
use crate::step::{Step, run};
use crate::survey::Survey;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

pub trait VersionManager: Sync {
    fn name(&self) -> &'static str;
    fn what(&self) -> &'static str;
    fn program(&self) -> &'static str;
    fn enablement(&self) -> Enablement;
    /// Installs it may delete: never a default, active or user-facing one.
    fn installed(&self, env: &Env) -> Result<Vec<Installed>, String>;
    /// Versions something still needs.
    fn pins(&self, survey: &Survey, env: &Env) -> Vec<String>;
    /// What follows a pin inside a version it pins: `1.99.0` pins `1.99.0-aarch64-apple-darwin`
    /// with `-`, and `3.12` pins `3.12.4` with `.`.
    fn separator(&self) -> char;
    /// The uninstall command's arguments before the install's id.
    fn uninstall(&self) -> &'static [&'static str];
}

#[derive(Debug, PartialEq, Eq)]
pub struct Installed {
    /// What the uninstall command takes.
    id: String,
    version: String,
}

impl Installed {
    fn same(name: &str) -> Self {
        Self {
            id: name.to_owned(),
            version: name.to_owned(),
        }
    }
}

pub fn plan(manager: &dyn VersionManager, context: &Context) -> Vec<Step> {
    let env = context.env;
    let program = manager.program();
    if !env.on_path(program) {
        return vec![Step::Note(format!("skip: {program} is not installed"))];
    }
    match manager.installed(env) {
        Err(error) => vec![Step::Problem(error)],
        Ok(installed) => {
            let pins = manager.pins(context.survey(), env);
            installed
                .into_iter()
                .filter(|install| !pins.iter().any(|pin| pinned_by(manager, install, pin)))
                .map(|install| {
                    let args: Vec<&str> = manager
                        .uninstall()
                        .iter()
                        .copied()
                        .chain([install.id.as_str()])
                        .collect();
                    Step::Act {
                        what: format!("uninstall {}", install.id),
                        effect: run(program, &args),
                    }
                })
                .collect()
        }
    }
}

fn pinned_by(manager: &dyn VersionManager, installed: &Installed, pin: &str) -> bool {
    installed
        .version
        .strip_prefix(pin)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(manager.separator()))
}

/// Pins from the survey's pin files called one of `names`.
fn file_pins(survey: &Survey, names: &[&str], parse: fn(&str) -> Vec<String>) -> Vec<String> {
    survey
        .pin_files
        .iter()
        .filter(|file| {
            file.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| names.contains(&name))
        })
        .filter_map(|file| fs::read_to_string(file).ok())
        .flat_map(|contents| parse(&contents))
        .collect()
}

/// The Pythons the survey's venvs, and any in `extra`, run on.
fn venv_pins<'a>(survey: &'a Survey, extra: &'a [PathBuf]) -> impl Iterator<Item = String> + 'a {
    survey
        .venvs
        .iter()
        .chain(extra)
        .filter_map(|venv| venv_python(&fs::read_to_string(venv.join("pyvenv.cfg")).ok()?))
}

pub struct Rustup;

impl VersionManager for Rustup {
    fn name(&self) -> &'static str {
        "rustup"
    }
    fn what(&self) -> &'static str {
        "Rust toolchains of a fixed version or date that no rust-toolchain file pins"
    }
    fn program(&self) -> &'static str {
        "rustup"
    }
    /// Toolchains are reached only through rustup, which reinstalls a pinned one on demand.
    fn enablement(&self) -> Enablement {
        Enablement::Default
    }
    fn installed(&self, env: &Env) -> Result<Vec<Installed>, String> {
        env.run(&env.home, "rustup", &["toolchain", "list"])
            .map(|listing| parse_rustup(&listing))
    }
    fn pins(&self, survey: &Survey, _env: &Env) -> Vec<String> {
        file_pins(survey, &["rust-toolchain", "rust-toolchain.toml"], |text| {
            rust_pin(text).into_iter().collect()
        })
    }
    fn separator(&self) -> char {
        '-'
    }
    fn uninstall(&self) -> &'static [&'static str] {
        &["toolchain", "uninstall"]
    }
}

pub struct UvPython;

impl VersionManager for UvPython {
    fn name(&self) -> &'static str {
        "uv-python"
    }
    fn what(&self) -> &'static str {
        "uv-installed Pythons no .python-version, venv or uv tool uses (opt-in)"
    }
    fn program(&self) -> &'static str {
        "uv"
    }
    /// Deleting an interpreter breaks scripts whose shebang names its path.
    fn enablement(&self) -> Enablement {
        Enablement::OptIn
    }
    fn installed(&self, env: &Env) -> Result<Vec<Installed>, String> {
        let listing = env.run(
            &env.home,
            "uv",
            &[
                "python",
                "list",
                "--only-installed",
                "--output-format",
                "json",
            ],
        )?;
        let dir = env.run(&env.home, "uv", &["python", "dir"])?;
        parse_uv(&listing, Path::new(dir.trim()))
    }
    fn pins(&self, survey: &Survey, env: &Env) -> Vec<String> {
        let global = env.config_home.join("uv/.python-version");
        let tool_venvs = env
            .run(&env.home, "uv", &["tool", "dir"])
            .map(|dir| subdirs(Path::new(dir.trim())))
            .unwrap_or_default();
        file_pins(survey, &[".python-version"], python_pins)
            .into_iter()
            .chain(
                fs::read_to_string(global)
                    .map(|text| python_pins(&text))
                    .unwrap_or_default(),
            )
            .chain(venv_pins(survey, &tool_venvs))
            .collect()
    }
    fn separator(&self) -> char {
        '.'
    }
    fn uninstall(&self) -> &'static [&'static str] {
        &["python", "uninstall"]
    }
}

pub struct Pyenv;

impl VersionManager for Pyenv {
    fn name(&self) -> &'static str {
        "pyenv"
    }
    fn what(&self) -> &'static str {
        "pyenv Pythons no .python-version, global setting, virtualenv or venv uses (opt-in)"
    }
    fn program(&self) -> &'static str {
        "pyenv"
    }
    /// Deleting an interpreter breaks scripts whose shebang names its path.
    fn enablement(&self) -> Enablement {
        Enablement::OptIn
    }
    fn installed(&self, env: &Env) -> Result<Vec<Installed>, String> {
        env.run(
            &env.home,
            "pyenv",
            &["versions", "--bare", "--skip-aliases"],
        )
        .map(|listing| parse_pyenv(&listing).installed)
    }
    fn pins(&self, survey: &Survey, env: &Env) -> Vec<String> {
        let global = env
            .run(&env.home, "pyenv", &["global"])
            .map(|text| python_pins(&text))
            .unwrap_or_default();
        let virtualenv_bases = env
            .run(
                &env.home,
                "pyenv",
                &["versions", "--bare", "--skip-aliases"],
            )
            .map(|listing| parse_pyenv(&listing).virtualenv_bases)
            .unwrap_or_default();
        file_pins(survey, &[".python-version"], python_pins)
            .into_iter()
            .chain(global)
            .chain(virtualenv_bases)
            .chain(venv_pins(survey, &[]))
            .collect()
    }
    fn separator(&self) -> char {
        '.'
    }
    fn uninstall(&self) -> &'static [&'static str] {
        &["uninstall", "--force"]
    }
}

/// Toolchains from `rustup toolchain list` with a version or date in their name, skipping the
/// default and active ones. Channel toolchains (`stable`, `nightly`) update in place and stay.
fn parse_rustup(listing: &str) -> Vec<Installed> {
    let dated = |name: &str| {
        let digit = |text: &str| text.starts_with(|c: char| c.is_ascii_digit());
        digit(name)
            || ["nightly-", "beta-"]
                .iter()
                .any(|channel| name.strip_prefix(channel).is_some_and(digit))
    };
    listing
        .lines()
        .filter(|line| !line.contains("(default") && !line.contains("active"))
        .filter_map(|line| line.split_whitespace().next())
        .filter(|name| dated(name))
        .map(Installed::same)
        .collect()
}

#[derive(Debug, Default, PartialEq, Eq)]
struct PyenvListing {
    installed: Vec<Installed>,
    /// Versions a pyenv-virtualenv env (`3.12.1/envs/tools`) runs on.
    virtualenv_bases: Vec<String>,
}

/// `pyenv versions --bare --skip-aliases`: plain versions, and virtualenvs as
/// `<version>/envs/<name>`. `system` and other names without a version are not pyenv's to delete.
fn parse_pyenv(listing: &str) -> PyenvListing {
    listing
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with(|c: char| c.is_ascii_digit()))
        .fold(PyenvListing::default(), |mut listing, line| {
            match line.split_once("/envs/") {
                Some((base, _)) => listing.virtualenv_bases.push(base.to_owned()),
                None => listing.installed.push(Installed::same(line)),
            }
            listing
        })
}

#[derive(Deserialize)]
struct UvPythonEntry {
    key: String,
    version: String,
    path: PathBuf,
    symlink: Option<PathBuf>,
}

/// Pythons uv installed, from `uv python list --output-format json`, which also lists system and
/// Homebrew ones. An install is uv's when its files sit in uv's python dir; one also linked from
/// a bin dir (`~/.local/bin/python3`) is what the user's `python3` runs, so it stays.
fn parse_uv(listing: &str, python_dir: &Path) -> Result<Vec<Installed>, String> {
    let entries: Vec<UvPythonEntry> =
        serde_json::from_str(listing).map_err(|error| format!("uv python list: {error}"))?;
    let grouped = entries.into_iter().fold(
        BTreeMap::<String, Vec<UvPythonEntry>>::new(),
        |mut groups, entry| {
            groups.entry(entry.key.clone()).or_default().push(entry);
            groups
        },
    );
    Ok(grouped
        .into_values()
        .filter(|group| {
            let managed = |entry: &UvPythonEntry| {
                entry.path.starts_with(python_dir)
                    || entry
                        .symlink
                        .as_ref()
                        .is_some_and(|link| link.starts_with(python_dir))
            };
            let exposed = group
                .iter()
                .any(|entry| !entry.path.starts_with(python_dir) && managed(entry));
            group.iter().any(managed) && !exposed
        })
        .filter_map(|group| group.into_iter().next())
        .map(|entry| Installed {
            id: entry.key,
            version: entry.version,
        })
        .collect())
}

/// The channel a pin file names: `channel = "1.99.0"` in TOML, or the whole legacy file.
fn rust_pin(contents: &str) -> Option<String> {
    let lines = || contents.lines().map(str::trim);
    lines()
        .find_map(|line| line.strip_prefix("channel")?.trim_start().strip_prefix('='))
        .map(|value| value.trim().trim_matches('"').to_owned())
        .or_else(|| {
            lines()
                .find(|line| !line.is_empty())
                .filter(|line| !line.starts_with(['[', '#']) && !line.contains('='))
                .map(str::to_owned)
        })
}

/// The versions a `.python-version` file asks for, one per line (pyenv allows several):
/// `3.12`, `3.12.4`, `cpython@3.12` and `cpython-3.12` all mean 3.12.
fn python_pins(contents: &str) -> Vec<String> {
    contents
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(|line| line.rsplit('@').next())
        .map(|line| {
            line.trim_start_matches(|c: char| !c.is_ascii_digit())
                .to_owned()
        })
        .filter(|version| !version.is_empty())
        .collect()
}

/// The Python a venv runs: `version_info` (uv) or `version` (the venv module) in `pyvenv.cfg`.
fn venv_python(config: &str) -> Option<String> {
    config.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        matches!(key.trim(), "version_info" | "version").then(|| value.trim().to_owned())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collectors::Context;
    use crate::config::Settings;
    use crate::env::testing;
    use std::time::SystemTime;

    #[test]
    fn plans_uninstalls_for_unpinned_toolchains_only() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("src/app");
        fs::create_dir_all(&project).unwrap();
        fs::write(
            project.join("rust-toolchain.toml"),
            "[toolchain]\nchannel = \"1.99.0\"\n",
        )
        .unwrap();
        let env =
            testing::scripted(
                home.path(),
                SystemTime::now(),
                &["rustup"],
                |_, _, args| match args {
                    ["toolchain", "list"] => Ok("\
stable-aarch64-apple-darwin (active, default)
nightly-aarch64-apple-darwin
nightly-2026-08-21-aarch64-apple-darwin
1.90-aarch64-apple-darwin
1.99.0-aarch64-apple-darwin
"
                    .to_owned()),
                    other => Err(format!("unscripted rustup {other:?}")),
                },
            );
        let settings = Settings::parse("roots = [\"~/src\"]", home.path()).unwrap();
        let steps = plan(&Rustup, &Context::new(&env, &settings));
        let planned: Vec<String> = steps
            .iter()
            .map(|step| match step {
                Step::Act { what, .. } => what.clone(),
                Step::Note(note) | Step::Problem(note) => panic!("unexpected {note}"),
            })
            .collect();
        assert_eq!(
            planned,
            [
                "uninstall nightly-2026-08-21-aarch64-apple-darwin",
                "uninstall 1.90-aarch64-apple-darwin"
            ]
        );
    }

    #[test]
    fn skips_a_manager_that_is_not_installed() {
        let home = tempfile::tempdir().unwrap();
        let env = testing::scripted(home.path(), SystemTime::now(), &[], |_, program, _| {
            Err(format!("{program} should not run"))
        });
        let settings = Settings::parse("", home.path()).unwrap();
        assert!(matches!(
            plan(&Pyenv, &Context::new(&env, &settings))[..],
            [Step::Note(_)]
        ));
    }

    #[test]
    fn uv_deletes_only_its_own_unexposed_pythons() {
        let listing = r#"[
          {"key":"cpython-3.15.2-macos","version":"3.15.2","path":"/opt/homebrew/bin/python3.15","symlink":"../Cellar/python@3.15/bin/python3.15"},
          {"key":"cpython-3.14.6-macos","version":"3.14.6","path":"/home/u/.local/bin/python3","symlink":"/uv/python/cpython-3.14-macos/bin/python3.14"},
          {"key":"cpython-3.14.6-macos","version":"3.14.6","path":"/uv/python/cpython-3.14.6-macos/bin/python3.14","symlink":null},
          {"key":"cpython-3.13.1-macos","version":"3.13.1","path":"/uv/python/cpython-3.13.1-macos/bin/python3.13","symlink":null}
        ]"#;
        assert_eq!(
            parse_uv(listing, Path::new("/uv/python")).unwrap(),
            [Installed::same("3.13.1").with_id("cpython-3.13.1-macos")]
        );
    }

    #[test]
    fn pyenv_splits_versions_from_virtualenvs() {
        assert_eq!(
            parse_pyenv("system\n3.11.9\n3.12.1\n3.12.1/envs/tools\n"),
            PyenvListing {
                installed: vec![Installed::same("3.11.9"), Installed::same("3.12.1")],
                virtualenv_bases: vec!["3.12.1".to_owned()],
            }
        );
    }

    #[test]
    fn reads_pins_in_every_format() {
        assert_eq!(
            rust_pin("[toolchain]\nchannel = \"1.99.0\"\n").as_deref(),
            Some("1.99.0")
        );
        assert_eq!(
            rust_pin("nightly-2026-07-29\n").as_deref(),
            Some("nightly-2026-07-29")
        );
        assert_eq!(rust_pin("[toolchain]\ncomponents = [\"clippy\"]\n"), None);
        assert_eq!(python_pins("cpython@3.12\n"), ["3.12"]);
        assert_eq!(python_pins("# pinned\n3.13.1\n3.11\n"), ["3.13.1", "3.11"]);
        assert_eq!(
            venv_python("home = /x\nversion_info = 3.13\n").as_deref(),
            Some("3.13")
        );
        let install = Installed::same("3.13.1");
        assert!(pinned_by(&UvPython, &install, "3.13"));
        assert!(!pinned_by(&UvPython, &install, "3.1"));
        assert!(pinned_by(
            &Rustup,
            &Installed::same("1.99.0-aarch64"),
            "1.99.0"
        ));
    }

    impl Installed {
        fn with_id(self, id: &str) -> Self {
            Self {
                id: id.to_owned(),
                ..self
            }
        }
    }
}
