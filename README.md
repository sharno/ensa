# reclaim

Developer machines fill up with things that can be rebuilt: Cargo `target` dirs, `node_modules`,
virtual environments, merged worktrees, old toolchains, container images and package caches.
`reclaim` finds what nothing uses any more and deletes it, on demand or on a schedule.

```console
$ reclaim plan                 # show what would be deleted
$ reclaim run                  # delete it
$ reclaim run node-modules     # run one collector, even an opt-in one
$ reclaim list                 # every collector, on or off, tool installed or missing
$ reclaim schedule install     # run daily (launchd on macOS, systemd user timer on Linux)
```

## What it will and won't delete

reclaim deletes only what a rebuild, re-pull or reinstall gives back:

- **A project folder needs proof it can be rebuilt.** `node_modules` is deleted only next to a
  lockfile, `.venv` only next to `uv.lock`, `poetry.lock`, `pdm.lock` or `Pipfile.lock`. A venv
  filled by hand with `pip install` is never touched.
- **Anything in use is kept.** A folder is idle only when its tool has not written to it and git
  has recorded no activity in its checkout for the idle period. reclaim also skips any checkout
  a running process sits in, and holds Cargo's locks while it deletes a `target`.
- **Worktrees go only when their work landed**: every commit is on the default branch, or in a
  merged pull request (checked with `gh`, so squash merges count). They must also be clean,
  idle and not locked. `git worktree remove` refuses one with uncommitted files anyway.
- **Containers keep their state.** Only images and anonymous volumes nothing uses are pruned.
  Stopped containers and named volumes stay.
- **Interpreters in use stay.** A toolchain or Python is uninstalled only when no project pins it.
  For Python, no venv or uv tool can be using it either.

## Collectors

| Collector | Deletes | Default |
|---|---|---|
| `worktrees` | linked git worktrees merged upstream, clean and idle 14 days | on |
| `cargo-targets` | Cargo target dirs no build wrote to for 7 days | on |
| `node-modules` | `node_modules` with a lockfile, idle 14 days | on |
| `python-venvs` | `.venv` next to a lockfile, idle 14 days | on |
| `python-caches` | `.mypy_cache`, `.pytest_cache`, `.ruff_cache` idle 14 days | on |
| `rustup` | Rust toolchains of a fixed version or date that no `rust-toolchain` file pins | on |
| `uv-python` | uv-installed Pythons no `.python-version`, venv or uv tool uses | opt-in |
| `podman` | unused images and anonymous volumes older than 7 days, then a VM disk trim | on |
| `docker` | unused images, build cache and anonymous volumes older than 7 days | on |
| `brew` | Homebrew downloads older than 7 days and superseded versions | on |
| `nix` | Nix generations older than 30 days and unreferenced store paths | on |
| `mise` | mise tool versions no config selects | on |
| `uv-cache` | uv cache entries no longer used | on |
| `pnpm-store` | pnpm store packages no project references | on |
| `conda` | conda tarballs and packages no environment uses | on |
| `pip-cache`, `npm-cache`, `bun-cache`, `go-modules` | the whole cache | opt-in |

Collectors whose tool is not installed are skipped. Opt-in collectors either empty a whole cache
(the next install downloads everything again) or delete something a user may want kept.

## Configuration

`~/.config/reclaim/config.toml` (or `$XDG_CONFIG_HOME/reclaim/config.toml`). Every field is
optional:

```toml
# Where projects live. Default: whichever of ~/src, ~/code, ~/dev, ~/projects, ~/workspace,
# ~/repos, ~/git, ~/Developer, ~/work and ~/github exist.
roots = ["~/src", "~/work"]
max_depth = 6               # how deep to look below each root
enable = ["uv-python"]      # turn on opt-in collectors
disable = ["nix"]           # turn off default ones

[idle]                      # how long a collector waits before deleting
node-modules = "30d"
worktrees = "7d"
```

Worktrees are found through each repository's own `.git/worktrees`, so ones that tools keep
elsewhere (Codex, opencode, Claude) are covered without listing their folders.

## Install

```console
$ cargo install --git https://github.com/sharno/reclaim
$ reclaim plan
$ reclaim schedule install
```

Runs on macOS and Linux. `gh` is optional; without it, squash-merged worktrees are kept.

## Adding a collector

Most collectors are one constant in `src/collectors/`:

- a build folder kind in `build_dirs.rs`: its folder names, files it must hold, and the
  lockfiles that prove it can be rebuilt;
- a tool cache in `caches.rs`: the tool's own cleanup command.

Version managers (`pinned.rs`) and container engines (`containers.rs`) are small enums with one
match arm per tool. Every collector only plans steps; one executor applies them, so `plan` always
shows exactly what `run` would do.

## License

MIT
