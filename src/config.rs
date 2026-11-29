//! `~/.config/reclaim/config.toml`, decoded once into `Settings`. Every field is optional:
//!
//! ```toml
//! roots = ["~/src", "~/work"]   # where projects live; default: common code folders that exist
//! max_depth = 6                 # how deep to look below each root
//! enable = ["uv-python"]        # turn on opt-in collectors
//! disable = ["nix"]             # turn off default ones
//!
//! [idle]                        # override how long a collector waits before deleting
//! node-modules = "30d"
//! ```

use crate::collectors::{Collector, Enablement, by_name};
use crate::env::Env;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Folders under `$HOME` that commonly hold code, used when the config names no roots.
const DEFAULT_ROOTS: [&str; 10] = [
    "src",
    "code",
    "dev",
    "projects",
    "workspace",
    "repos",
    "git",
    "Developer",
    "work",
    "github",
];

const DEFAULT_MAX_DEPTH: usize = 6;

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    roots: Option<Vec<String>>,
    max_depth: Option<usize>,
    #[serde(default)]
    enable: Vec<String>,
    #[serde(default)]
    disable: Vec<String>,
    #[serde(default)]
    idle: BTreeMap<String, String>,
}

pub struct Settings {
    pub roots: Vec<PathBuf>,
    pub max_depth: usize,
    enable: Vec<&'static str>,
    disable: Vec<&'static str>,
    idle: BTreeMap<&'static str, Duration>,
}

impl Settings {
    pub fn load(env: &Env) -> Result<Self, String> {
        let path = config_path(env);
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == ErrorKind::NotFound => String::new(),
            Err(error) => return Err(format!("{}: {error}", path.display())),
        };
        Self::parse(&text, &env.home).map_err(|error| format!("{}: {error}", path.display()))
    }

    fn parse(text: &str, home: &Path) -> Result<Self, String> {
        let raw: RawConfig = toml::from_str(text).map_err(|error| error.to_string())?;
        let enable = names(&raw.enable)?;
        let disable = names(&raw.disable)?;
        if let Some(both) = enable.iter().find(|name| disable.contains(name)) {
            return Err(format!("{both} is both enabled and disabled"));
        }
        let idle = raw
            .idle
            .iter()
            .map(|(name, value)| idle_override(name, value))
            .collect::<Result<_, _>>()?;
        let roots = match raw.roots {
            Some(roots) => roots.iter().map(|root| expand(root, home)).collect(),
            None => DEFAULT_ROOTS.iter().map(|root| home.join(root)).collect(),
        };
        Ok(Self {
            roots: distinct_roots(roots),
            max_depth: raw.max_depth.unwrap_or(DEFAULT_MAX_DEPTH),
            enable,
            disable,
            idle,
        })
    }

    pub fn enabled(&self, collector: &Collector) -> bool {
        let name = collector.name();
        match (
            self.enable.contains(&name),
            self.disable.contains(&name),
            collector.enablement(),
        ) {
            (true, _, _) => true,
            (_, true, _) => false,
            (false, false, Enablement::Default) => true,
            (false, false, Enablement::OptIn) => false,
        }
    }

    /// How long `collector` waits; only collectors with a default idle time call this.
    pub fn idle(&self, collector: &Collector, default: Duration) -> Duration {
        self.idle.get(collector.name()).copied().unwrap_or(default)
    }
}

fn names(list: &[String]) -> Result<Vec<&'static str>, String> {
    list.iter()
        .map(|name| by_name(name).map(Collector::name))
        .collect()
}

fn idle_override(name: &str, value: &str) -> Result<(&'static str, Duration), String> {
    let collector = by_name(name)?;
    collector
        .default_idle()
        .ok_or_else(|| format!("{name} has no idle time to override"))?;
    humantime::parse_duration(value)
        .map(|duration| (collector.name(), duration))
        .map_err(|error| format!("idle.{name}: {error}"))
}

fn config_path(env: &Env) -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| env.home.join(".config"))
        .join("reclaim/config.toml")
}

fn expand(root: &str, home: &Path) -> PathBuf {
    match root.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None if root == "~" => home.to_owned(),
        None => PathBuf::from(root),
    }
}

/// Existing roots, resolved, without one nested in another; a nested root would be walked twice.
/// Resolving also merges `projects` and `Projects` on a case-insensitive volume.
fn distinct_roots(roots: Vec<PathBuf>) -> Vec<PathBuf> {
    let resolved: Vec<PathBuf> = roots
        .iter()
        .filter_map(|root| fs::canonicalize(root).ok())
        .collect();
    resolved
        .iter()
        .enumerate()
        .filter(|(index, root)| !resolved[..*index].contains(root))
        .map(|(_, root)| root)
        .filter(|root| {
            !resolved
                .iter()
                .any(|other| other != *root && root.starts_with(other))
        })
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collectors::ALL;

    fn collector(name: &str) -> &'static Collector {
        ALL.iter()
            .find(|collector| collector.name() == name)
            .unwrap()
    }

    #[test]
    fn decodes_a_full_config() {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir_all(home.path().join("src/worktrees")).unwrap();
        fs::create_dir_all(home.path().join("work")).unwrap();
        let settings = Settings::parse(
            r#"
            roots = ["~/src", "~/src/worktrees", "~/work", "~/missing"]
            max_depth = 4
            enable = ["uv-python"]
            disable = ["nix"]
            [idle]
            node-modules = "30d"
            "#,
            home.path(),
        )
        .unwrap();
        let home = fs::canonicalize(home.path()).unwrap();
        assert_eq!(settings.roots, [home.join("src"), home.join("work")]);
        assert_eq!(settings.max_depth, 4);
        assert!(settings.enabled(collector("uv-python")));
        assert!(!settings.enabled(collector("nix")));
        assert!(settings.enabled(collector("brew")));
        assert!(!settings.enabled(collector("npm-cache")));
        assert_eq!(
            settings.idle(collector("node-modules"), Duration::ZERO),
            Duration::from_secs(30 * 86_400)
        );
    }

    #[test]
    fn rejects_unknown_and_contradictory_settings() {
        let home = Path::new("/nonexistent");
        assert!(Settings::parse("enable = [\"nope\"]", home).is_err());
        assert!(Settings::parse("colour = true", home).is_err());
        assert!(Settings::parse("enable = [\"nix\"]\ndisable = [\"nix\"]", home).is_err());
        assert!(Settings::parse("[idle]\nbrew = \"3d\"", home).is_err());
        assert!(Settings::parse("[idle]\nworktrees = \"soon\"", home).is_err());
    }
}
