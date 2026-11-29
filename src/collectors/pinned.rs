//! Version managers whose installs projects pin: a version no project pins any more is deleted,
//! and the manager installs it again when a project asks. Each manager says how to list its
//! installs, where pins come from and how a pin matches; one engine does the rest.

use super::{Context, Enablement};
use crate::env::Env;
use crate::fsutil::subdirs;
use crate::step::{Step, run};
use crate::survey::Survey;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy)]
pub enum Pinned {
    Rustup,
    UvPython,
}

/// An install the manager may delete: never a default, active or user-facing one.
#[derive(Debug, PartialEq, Eq)]
struct Installed {
    /// What the uninstall command takes.
    id: String,
    version: String,
}

impl Pinned {
    pub fn name(self) -> &'static str {
        match self {
            Self::Rustup => "rustup",
            Self::UvPython => "uv-python",
        }
    }

    pub fn what(self) -> &'static str {
        match self {
            Self::Rustup => {
                "Rust toolchains of a fixed version or date that no rust-toolchain file pins"
            }
            Self::UvPython => {
                "uv-installed Pythons no .python-version, venv or uv tool uses (opt-in)"
            }
        }
    }

    pub fn program(self) -> &'static str {
        match self {
            Self::Rustup => "rustup",
            Self::UvPython => "uv",
        }
    }

    /// Deleting an interpreter breaks scripts whose shebang names its path, so uv waits for a
    /// user to opt in. rustup toolchains are reached only through rustup.
    pub fn enablement(self) -> Enablement {
        match self {
            Self::Rustup => Enablement::Default,
            Self::UvPython => Enablement::OptIn,
        }
    }

    fn installed(self, env: &Env) -> Result<Vec<Installed>, String> {
        match self {
            Self::Rustup => env
                .run(&env.home, "rustup", &["toolchain", "list"])
                .map(|listing| parse_rustup(&listing)),
            Self::UvPython => {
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
        }
    }

    fn pins(self, survey: &Survey, env: &Env) -> Vec<String> {
        let from_files = |names: &[&str], parse: fn(&str) -> Option<String>| -> Vec<String> {
            survey
                .pin_files
                .iter()
                .filter(|file| {
                    file.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| names.contains(&name))
                })
                .filter_map(|file| parse(&fs::read_to_string(file).ok()?))
                .collect()
        };
        match self {
            Self::Rustup => from_files(&["rust-toolchain", "rust-toolchain.toml"], rust_pin),
            Self::UvPython => {
                let global = std::env::var_os("XDG_CONFIG_HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| env.home.join(".config"))
                    .join("uv/.python-version");
                // uv tools and every surviving venv run on a managed Python too.
                let tool_venvs = env
                    .run(&env.home, "uv", &["tool", "dir"])
                    .map(|dir| subdirs(Path::new(dir.trim())))
                    .unwrap_or_default();
                let venv_pins = survey.venvs.iter().chain(&tool_venvs).filter_map(|venv| {
                    venv_python(&fs::read_to_string(venv.join("pyvenv.cfg")).ok()?)
                });
                from_files(&[".python-version"], python_pin)
                    .into_iter()
                    .chain(
                        fs::read_to_string(global)
                            .ok()
                            .and_then(|text| python_pin(&text)),
                    )
                    .chain(venv_pins)
                    .collect()
            }
        }
    }

    fn pinned_by(self, installed: &Installed, pin: &str) -> bool {
        let separator = match self {
            // `1.99.0` pins `1.99.0-aarch64-apple-darwin`.
            Self::Rustup => '-',
            // `3.12` pins `3.12.4`.
            Self::UvPython => '.',
        };
        installed
            .version
            .strip_prefix(pin)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(separator))
    }

    fn uninstall_args(self) -> &'static [&'static str] {
        match self {
            Self::Rustup => &["toolchain", "uninstall"],
            Self::UvPython => &["python", "uninstall"],
        }
    }
}

pub fn plan(pinned: Pinned, context: &Context) -> Vec<Step> {
    let env = context.env;
    if !env.on_path(pinned.program()) {
        return vec![Step::Note(format!(
            "skip: {} is not installed",
            pinned.program()
        ))];
    }
    match pinned.installed(env) {
        Err(error) => vec![Step::Problem(error)],
        Ok(installed) => {
            let pins = pinned.pins(context.survey(), env);
            installed
                .into_iter()
                .filter(|install| !pins.iter().any(|pin| pinned.pinned_by(install, pin)))
                .map(|install| {
                    let args: Vec<&str> = pinned
                        .uninstall_args()
                        .iter()
                        .copied()
                        .chain([install.id.as_str()])
                        .collect();
                    Step::Act {
                        what: format!("uninstall {}", install.id),
                        effect: run(pinned.program(), &args),
                    }
                })
                .collect()
        }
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
        .map(|name| Installed {
            id: name.to_owned(),
            version: name.to_owned(),
        })
        .collect()
}

#[derive(Deserialize)]
struct UvPython {
    key: String,
    version: String,
    path: PathBuf,
    symlink: Option<PathBuf>,
}

/// Pythons uv installed, from `uv python list --output-format json`, which also lists system and
/// Homebrew ones. An install is uv's when its files sit in uv's python dir; one also linked from
/// a bin dir (`~/.local/bin/python3`) is what the user's `python3` runs, so it stays.
fn parse_uv(listing: &str, python_dir: &Path) -> Result<Vec<Installed>, String> {
    let entries: Vec<UvPython> =
        serde_json::from_str(listing).map_err(|error| format!("uv python list: {error}"))?;
    let grouped = entries.into_iter().fold(
        BTreeMap::<String, Vec<UvPython>>::new(),
        |mut groups, entry| {
            groups.entry(entry.key.clone()).or_default().push(entry);
            groups
        },
    );
    Ok(grouped
        .into_values()
        .filter(|group| {
            let managed = |entry: &UvPython| {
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

/// The version a `.python-version` line asks for: `3.12`, `3.12.4`, `cpython@3.12` or
/// `cpython-3.12` all mean 3.12.
fn python_pin(contents: &str) -> Option<String> {
    contents
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('#'))
        .and_then(|line| line.rsplit('@').next())
        .map(|line| {
            line.trim_start_matches(|c: char| !c.is_ascii_digit())
                .to_owned()
        })
        .filter(|version| !version.is_empty())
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

    #[test]
    fn rustup_keeps_channels_defaults_and_pins() {
        let listing = "\
stable-aarch64-apple-darwin (active, default)
nightly-aarch64-apple-darwin
nightly-2026-08-21-aarch64-apple-darwin
1.90-aarch64-apple-darwin
1.99.0-aarch64-apple-darwin
";
        let installed = parse_rustup(listing);
        let unpinned: Vec<&str> = installed
            .iter()
            .filter(|install| !Pinned::Rustup.pinned_by(install, "1.99.0"))
            .map(|install| install.id.as_str())
            .collect();
        assert_eq!(
            unpinned,
            [
                "nightly-2026-08-21-aarch64-apple-darwin",
                "1.90-aarch64-apple-darwin"
            ]
        );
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
            [Installed {
                id: "cpython-3.13.1-macos".to_owned(),
                version: "3.13.1".to_owned()
            }]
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
        assert_eq!(python_pin("cpython@3.12\n").as_deref(), Some("3.12"));
        assert_eq!(python_pin("# pinned\n3.13.1\n").as_deref(), Some("3.13.1"));
        assert_eq!(
            venv_python("home = /x\nversion_info = 3.13\n").as_deref(),
            Some("3.13")
        );
        let install = Installed {
            id: String::new(),
            version: "3.13.1".to_owned(),
        };
        assert!(Pinned::UvPython.pinned_by(&install, "3.13"));
        assert!(!Pinned::UvPython.pinned_by(&install, "3.1"));
    }
}
