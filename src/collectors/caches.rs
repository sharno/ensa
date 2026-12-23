//! Tools that clean their own caches: each is one row naming the command. Opt-in rows empty the
//! whole cache rather than its unused part, so the next install downloads everything again.

use super::Enablement;
use crate::env::Env;
use crate::step::{Step, run};

pub struct CacheSpec {
    pub name: &'static str,
    pub what: &'static str,
    pub program: &'static str,
    pub args: &'static [&'static str],
    pub enablement: Enablement,
}

pub const BREW: CacheSpec = CacheSpec {
    name: "brew",
    what: "Homebrew downloads older than 7 days and superseded versions",
    program: "brew",
    args: &["cleanup", "--prune=7", "-s"],
    enablement: Enablement::Default,
};

pub const NIX: CacheSpec = CacheSpec {
    name: "nix",
    what: "Nix profile generations older than 30 days and store paths nothing references",
    program: "nix-collect-garbage",
    args: &["--delete-older-than", "30d"],
    enablement: Enablement::Default,
};

pub const MISE: CacheSpec = CacheSpec {
    name: "mise",
    what: "mise tool versions no config file selects",
    program: "mise",
    args: &["prune", "--yes"],
    enablement: Enablement::Default,
};

pub const UV: CacheSpec = CacheSpec {
    name: "uv-cache",
    what: "uv cache entries no longer used",
    program: "uv",
    args: &["cache", "prune"],
    enablement: Enablement::Default,
};

pub const PNPM: CacheSpec = CacheSpec {
    name: "pnpm-store",
    what: "pnpm store packages no project references",
    program: "pnpm",
    args: &["store", "prune"],
    enablement: Enablement::Default,
};

/// Blood keeps growing its cache until it is given a cap. Run outside a project, as here, this
/// trims the shared cache only; a project's own `.blood` store holds parts that cannot be rebuilt.
pub const BLOOD: CacheSpec = CacheSpec {
    name: "blood-cache",
    what: "Blood's shared build cache above 5 GB",
    program: "blood",
    args: &["cache", "prune", "--max-gb", "5"],
    enablement: Enablement::Default,
};

pub const CONDA: CacheSpec = CacheSpec {
    name: "conda",
    what: "conda package tarballs and packages no environment uses",
    program: "conda",
    args: &["clean", "--all", "--yes"],
    enablement: Enablement::Default,
};

pub const PIP: CacheSpec = CacheSpec {
    name: "pip-cache",
    what: "the whole pip download cache (opt-in)",
    program: "pip3",
    args: &["cache", "purge"],
    enablement: Enablement::OptIn,
};

pub const NPM: CacheSpec = CacheSpec {
    name: "npm-cache",
    what: "the whole npm cache (opt-in)",
    program: "npm",
    args: &["cache", "clean", "--force"],
    enablement: Enablement::OptIn,
};

pub const BUN: CacheSpec = CacheSpec {
    name: "bun-cache",
    what: "the whole Bun install cache (opt-in)",
    program: "bun",
    args: &["pm", "cache", "rm"],
    enablement: Enablement::OptIn,
};

pub const GO_MODULES: CacheSpec = CacheSpec {
    name: "go-modules",
    what: "the whole Go module cache (opt-in); Go trims its build cache itself",
    program: "go",
    args: &["clean", "-modcache"],
    enablement: Enablement::OptIn,
};

pub fn plan(cache: &CacheSpec, env: &Env) -> Vec<Step> {
    vec![match env.on_path(cache.program) {
        true => Step::Act {
            what: format!("clean {}", cache.what.trim_end_matches(" (opt-in)")),
            effect: run(cache.program, cache.args),
        },
        false => Step::Note(format!("skip: {} is not installed", cache.program)),
    }]
}
