# ensa

Download free disk space for your AI agents.

Coding agents (Claude Code, Codex, opencode, Cursor and the rest) work in parallel, one git
worktree per task. Each worktree builds its own Cargo `target`, installs its own `node_modules`
and creates its own `.venv`, and none of them cleans up. A few weeks of agent work can fill a disk.

ensa handles both ends of a worktree's life:

- **When an agent starts**, `ensa hook install` seeds each new worktree with build output cloned
  from its siblings. On APFS and reflink filesystems the clones share disk blocks, so they
  cost no space up front, and the agent's first build compiles only its own changes.
- **When the work lands**, ensa removes the worktree and its branch. It also removes build output
  nothing touched for a while, toolchains no project pins, unused container images and stale
  package caches. Daily, on a schedule, and only what a rebuild or reinstall gives back.

It works just as well for humans, who also forget to clean up.

The name is Egyptian Arabic for "forget it" (إنسى): you can forget about all of this.

```console
$ ensa plan                 # show what would be deleted and how big it is
$ ensa run                  # delete it
$ ensa run node-modules     # run one collector, even an opt-in one
$ ensa list                 # every collector, on or off, tool installed or missing
$ ensa log                  # what earlier runs deleted
$ ensa schedule install     # run daily (launchd on macOS, systemd user timer on Linux)
$ ensa hook install         # seed new worktrees with their siblings' build output
```

Every deletion is appended to `~/.local/state/ensa/log` (or `$XDG_STATE_HOME/ensa/log`).

## Install

ensa runs on macOS and Linux, on arm64 and x86_64. Pick one way to install it:

| Method | Install | Upgrade |
|---|---|---|
| Homebrew | `brew install sharno/tap/ensa` | `brew upgrade ensa` |
| Prebuilt binary | download from [releases](https://github.com/sharno/ensa/releases) (below) | download again |
| Cargo | `cargo install --locked --git https://github.com/sharno/ensa` | run the same command again |

### Homebrew

```console
$ brew install sharno/tap/ensa
```

The tap gets a new formula with every release. A schedule or hook set up from a Homebrew install
points at Homebrew's version-free `opt` path, so upgrades keep them working.

### Prebuilt binary

Each release has a `ensa-<target>.tar.gz` holding just the binary, with a `.sha256` checksum
next to it:

| Platform | Target |
|---|---|
| macOS, Apple silicon | `aarch64-apple-darwin` |
| macOS, Intel | `x86_64-apple-darwin` |
| Linux, arm64 | `aarch64-unknown-linux-gnu` |
| Linux, x86_64 | `x86_64-unknown-linux-gnu` |

For example, on Apple silicon:

```console
$ mkdir -p ~/.local/bin
$ curl -fsSL https://github.com/sharno/ensa/releases/latest/download/ensa-aarch64-apple-darwin.tar.gz | tar -xz -C ~/.local/bin
```

A schedule or hook records where the binary is, so to upgrade, download it again into the same
folder.

### From source

Needs Rust 1.89 or newer:

```console
$ cargo install --locked --git https://github.com/sharno/ensa
```

### Requirements

- git 2.38 or newer, for the check that a worktree's changes landed.
- A git with config hooks (`hook.<name>.command`), for `ensa hook install`.
- The tools of the collectors you use (`podman`, `brew`, `uv`, ...). A collector whose tool is
  missing is skipped.

### Getting started

```console
$ ensa plan               # see what would go, and how much space it frees
$ ensa run                # delete it
$ ensa schedule install   # run daily
$ ensa hook install       # seed new worktrees with their siblings' build output
```

### Uninstall

Remove the schedule and the hook first, since both point at the binary:

```console
$ ensa schedule remove
$ ensa hook remove
```

Then remove the binary (`brew uninstall ensa`, `cargo uninstall ensa`, or delete the
downloaded file). The config is in `~/.config/ensa` and the deletion log in
`~/.local/state/ensa`.

## What it will and won't delete

ensa deletes only what a rebuild, re-pull or reinstall gives back:

- **A project folder needs proof it can be rebuilt.** `node_modules` is deleted only next to a
  lockfile, `.venv` only next to `uv.lock`, `poetry.lock`, `pdm.lock` or `Pipfile.lock`. A venv
  filled by hand with `pip install` is never touched.
- **Anything in use is kept.** A folder is idle only when its tool has not written to it and git
  has recorded no activity in its checkout for the idle period. ensa also skips any checkout
  a running process sits in, and holds Cargo's locks while it deletes a `target`. Only one
  `ensa run` deletes at a time; a second one started meanwhile skips.
- **Worktrees go only when their work landed**: the default branch contains the branch's commits,
  or already holds all its changes (a squash or rebase merge; checked locally with
  `git merge-tree`, no forge needed). They must also be clean, idle, not locked and without
  checked-out submodules. `git worktree remove` refuses one with uncommitted files anyway. The
  worktree's branch goes with it, unless it is the default branch or moved since the check.
- **Containers keep their state.** Only images and anonymous volumes nothing uses are pruned.
  Stopped containers and named volumes stay.
- **Interpreters in use stay.** A toolchain or Python is uninstalled only when no project pins it.
  For Python, no venv or uv tool can be using it either.

## Collectors

| Collector | Deletes | Default |
|---|---|---|
| `worktrees` | linked git worktrees whose changes are all on the default branch, clean and idle 14 days | on |
| `cargo-targets` | Cargo target dirs no build wrote to for 7 days | on |
| `node-modules` | `node_modules` with a lockfile, idle 14 days | on |
| `python-venvs` | `.venv` next to a lockfile, idle 14 days | on |
| `python-caches` | `.mypy_cache`, `.pytest_cache`, `.ruff_cache` idle 14 days | on |
| `rustup` | Rust toolchains of a fixed version or date that no `rust-toolchain` file pins | on |
| `uv-python` | uv-installed Pythons no `.python-version`, venv or uv tool uses | opt-in |
| `pyenv` | pyenv Pythons no `.python-version`, `pyenv global`, virtualenv or venv uses | opt-in |
| `podman` | unused images and anonymous volumes older than 7 days, then a VM disk trim | on |
| `docker` | unused images, build cache and anonymous volumes older than 7 days | on |
| `brew` | Homebrew downloads older than 7 days and superseded versions | on |
| `nix` | Nix generations older than 30 days and unreferenced store paths | on |
| `mise` | mise tool versions no config selects | on |
| `uv-cache` | uv cache entries no longer used | on |
| `pnpm-store` | pnpm store packages no project references | on |
| `blood-cache` | Blood's shared build cache above 5 GB | on |
| `conda` | conda tarballs and packages no environment uses | on |
| `pip-cache`, `npm-cache`, `bun-cache`, `go-modules` | the whole cache | opt-in |

Collectors whose tool is not installed are skipped. Opt-in collectors either empty a whole cache
(the next install downloads everything again) or delete something a user may want kept.

## Configuration

`~/.config/ensa/config.toml` (or `$XDG_CONFIG_HOME/ensa/config.toml`). Every field is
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

`plan` sizes count allocated disk blocks, and hard links once, like `du`. A tree cloned on APFS
or a reflink filesystem shares blocks with its source, so deleting it frees less than shown.

## Seeding new worktrees

`ensa hook install` adds a git config hook to your global config that runs `ensa seed`
after every checkout. When `git worktree add` creates a worktree, ensa scans the new checkout
once for `Cargo.toml` and JavaScript lockfiles. It checks only the corresponding `target/` and
`node_modules/` paths in sibling worktrees and clones the most recently written eligible copy.
The scan includes the root and three levels of subdirectories. It skips hidden directories,
symlinks and custom Cargo output paths. Clones share disk blocks until either side changes a file.

A Cargo target is cloned only when no build holds its locks and every fingerprint in it predates
the new checkout, so Cargo never trusts output built from other sources. Virtual environments are
never cloned: their scripts name their own path. Clones need APFS (macOS) or a reflink filesystem
such as Btrfs or XFS (Linux); elsewhere nothing is copied. Seeding never fails the checkout.

## Adding a collector

Most collectors are one constant in `src/collectors/`:

- a build folder kind in `build_dirs.rs`: its folder names, files it must hold, and the
  lockfiles that prove it can be rebuilt;
- a tool cache in `caches.rs`: the tool's own cleanup command.

A version manager (`pinned.rs`) implements one trait: list what is installed, find the pins,
uninstall. Container engines (`containers.rs`) are an enum with one match arm per engine. Every
collector only plans steps; one executor applies them, so `plan` always shows exactly what `run`
would do. External commands go through a swappable runner, so tests script them.

## License

MIT
