//! Every collector, grouped by the engine that runs it. Most are a row of data: adding a build
//! folder kind or a tool cache is one constant here, not new logic.

mod build_dirs;
mod caches;
mod containers;
mod pinned;
mod worktrees;

pub use build_dirs::{
    BUILD_DIR_KINDS, BuildDir, BuildDirKind, LockedTarget, Seed, SeedRefusal, SeedSource,
};

use crate::config::Settings;
use crate::env::Env;
use crate::step::Step;
use crate::survey::Survey;
use caches::CacheSpec;
use containers::Engine;
use pinned::VersionManager;
use std::cell::OnceCell;
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Enablement {
    Default,
    /// Off unless the config enables it or the command names it: deletes something a user may
    /// want kept, or empties a whole cache rather than its unused part.
    OptIn,
}

pub enum Collector {
    Worktrees,
    BuildDirs(&'static BuildDirKind),
    Pinned(&'static dyn VersionManager),
    Containers(Engine),
    Cache(&'static CacheSpec),
}

/// Run order. Worktrees go first: removing one also removes its build dirs and pins.
pub const ALL: &[Collector] = &[
    Collector::Worktrees,
    Collector::BuildDirs(&build_dirs::CARGO_TARGETS),
    Collector::BuildDirs(&build_dirs::NODE_MODULES),
    Collector::BuildDirs(&build_dirs::PYTHON_VENVS),
    Collector::BuildDirs(&build_dirs::PYTHON_CACHES),
    Collector::Pinned(&pinned::Rustup),
    Collector::Pinned(&pinned::UvPython),
    Collector::Pinned(&pinned::Pyenv),
    Collector::Containers(Engine::Podman),
    Collector::Containers(Engine::Docker),
    Collector::Cache(&caches::BREW),
    Collector::Cache(&caches::NIX),
    Collector::Cache(&caches::MISE),
    Collector::Cache(&caches::UV),
    Collector::Cache(&caches::PNPM),
    Collector::Cache(&caches::BLOOD),
    Collector::Cache(&caches::CONDA),
    Collector::Cache(&caches::PIP),
    Collector::Cache(&caches::NPM),
    Collector::Cache(&caches::BUN),
    Collector::Cache(&caches::GO_MODULES),
];

pub fn by_name(name: &str) -> Result<&'static Collector, String> {
    ALL.iter()
        .find(|collector| collector.name() == name)
        .ok_or_else(|| format!("unknown collector {name}; `ensa list` shows them all"))
}

impl Collector {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Worktrees => "worktrees",
            Self::BuildDirs(kind) => kind.name,
            Self::Pinned(pinned) => pinned.name(),
            Self::Containers(engine) => engine.name(),
            Self::Cache(cache) => cache.name,
        }
    }

    pub fn what(&self) -> &'static str {
        match self {
            Self::Worktrees => worktrees::WHAT,
            Self::BuildDirs(kind) => kind.what,
            Self::Pinned(pinned) => pinned.what(),
            Self::Containers(engine) => engine.what(),
            Self::Cache(cache) => cache.what,
        }
    }

    pub fn enablement(&self) -> Enablement {
        match self {
            Self::Worktrees | Self::BuildDirs(_) | Self::Containers(_) => Enablement::Default,
            Self::Pinned(pinned) => pinned.enablement(),
            Self::Cache(cache) => cache.enablement,
        }
    }

    /// How long a thing must sit unused before this collector deletes it, for collectors that
    /// judge by age.
    pub fn default_idle(&self) -> Option<Duration> {
        match self {
            Self::Worktrees => Some(worktrees::IDLE),
            Self::BuildDirs(kind) => Some(kind.idle),
            Self::Pinned(_) | Self::Containers(_) | Self::Cache(_) => None,
        }
    }

    /// The program this collector needs, for `ensa list`.
    pub fn program(&self) -> Option<&'static str> {
        match self {
            Self::Worktrees => Some("git"),
            Self::BuildDirs(_) => None,
            Self::Pinned(pinned) => Some(pinned.program()),
            Self::Containers(engine) => Some(engine.program()),
            Self::Cache(cache) => Some(cache.program),
        }
    }

    /// Take each step before asking for the next: a step can hold locks on what it deletes.
    pub fn plan<'a>(&self, context: &'a Context<'a>) -> Box<dyn Iterator<Item = Step> + 'a> {
        match self {
            Self::Worktrees => Box::new(worktrees::plan(self, context).into_iter()),
            Self::BuildDirs(kind) => Box::new(build_dirs::plan(self, kind, context)),
            Self::Pinned(manager) => Box::new(pinned::plan(*manager, context).into_iter()),
            Self::Containers(engine) => {
                Box::new(containers::plan(*engine, context.env).into_iter())
            }
            Self::Cache(cache) => Box::new(caches::plan(cache, context.env).into_iter()),
        }
    }
}

/// What collectors share during a run. The survey is taken on first use and retaken after a
/// collector deletes something.
pub struct Context<'a> {
    pub env: &'a Env,
    pub settings: &'a Settings,
    survey: OnceCell<Survey>,
}

impl<'a> Context<'a> {
    pub fn new(env: &'a Env, settings: &'a Settings) -> Self {
        Self {
            env,
            settings,
            survey: OnceCell::new(),
        }
    }

    pub fn survey(&self) -> &Survey {
        self.survey
            .get_or_init(|| Survey::take(&self.settings.roots, self.settings.max_depth))
    }

    pub fn resurvey(self) -> Self {
        Self::new(self.env, self.settings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// Names select collectors on the command line and in the config, so each picks one.
    #[test]
    fn collector_names_are_unique() {
        let names: BTreeSet<&str> = ALL.iter().map(Collector::name).collect();
        assert_eq!(names.len(), ALL.len());
    }
}
