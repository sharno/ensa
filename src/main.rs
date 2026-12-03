//! ensa frees disk space by deleting what a rebuild, re-pull or reinstall restores: idle build
//! output, merged worktrees, toolchains no project pins, unused container images and tool caches.
//! It also seeds new git worktrees with build output cloned from their siblings.
//!
//! Every collector only plans: it returns steps, and one executor applies them. `ensa plan`
//! prints the same steps `ensa run` would take.

mod checkout;
mod collectors;
mod config;
mod env;
mod fsutil;
mod hook;
mod lock;
mod log;
mod platform;
mod schedule;
mod seed;
mod step;
mod survey;

use clap::{Parser, Subcommand};
use collectors::{ALL, Collector, Context};
use config::Settings;
use env::Env;
use log::Freed;
use platform::Platform;
use std::process::ExitCode;
use std::time::Duration;
use step::{Step, apply};

#[derive(Parser)]
#[command(
    version,
    about = "Free disk space by deleting what a rebuild or reinstall restores"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show what `run` would delete and how much space it takes, without deleting anything.
    Plan {
        /// Collectors to plan. Defaults to the enabled ones; naming one runs it even if disabled.
        #[arg(value_parser = collectors::by_name)]
        collectors: Vec<&'static Collector>,
    },
    /// Delete what the collectors find, and record it in the log.
    Run {
        /// Collectors to run. Defaults to the enabled ones; naming one runs it even if disabled.
        #[arg(value_parser = collectors::by_name)]
        collectors: Vec<&'static Collector>,
    },
    /// List every collector, whether it is enabled and whether its tool is installed.
    List,
    /// Show what earlier runs deleted.
    Log,
    /// Run `ensa run` on a schedule: launchd on macOS, a systemd user timer on Linux.
    Schedule {
        #[command(subcommand)]
        action: ScheduleAction,
    },
    /// Seed every new git worktree with build output cloned from its siblings.
    Hook {
        #[command(subcommand)]
        action: HookAction,
    },
    /// The git post-checkout hook that `hook install` registers.
    #[command(hide = true)]
    Seed {
        /// `<previous-head> <new-head> <branch-flag>`, as git passes them.
        args: Vec<String>,
    },
}

#[derive(Subcommand)]
pub enum ScheduleAction {
    Install {
        /// How often to run.
        #[arg(long, default_value = "1d", value_parser = humantime::parse_duration)]
        every: Duration,
    },
    Remove,
}

#[derive(Subcommand)]
pub enum HookAction {
    Install,
    Remove,
}

#[derive(Clone, Copy)]
enum Mode {
    Report,
    Apply,
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("ensa: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<ExitCode, String> {
    let platform = Platform::current()?;
    let quiet_env = || Env::without_processes(platform);
    match cli.command {
        Command::Plan { collectors } => collect(platform, collectors, Mode::Report),
        Command::Run { collectors } => collect(platform, collectors, Mode::Apply),
        Command::List => {
            let env = quiet_env()?;
            list(&env, &Settings::load(&env)?);
            Ok(ExitCode::SUCCESS)
        }
        Command::Log => log::show(&quiet_env()?).map(|()| ExitCode::SUCCESS),
        Command::Schedule { action } => {
            schedule::apply(action, &quiet_env()?).map(|()| ExitCode::SUCCESS)
        }
        Command::Hook { action } => hook::apply(action, &quiet_env()?).map(|()| ExitCode::SUCCESS),
        // Seeding is an optimization: git turns a failing hook into a failed `git worktree add`
        // even though the worktree exists, so problems are printed and the hook succeeds.
        Command::Seed { args } => {
            if let Err(error) = quiet_env().and_then(|env| seed::run(&args, &env)) {
                eprintln!("ensa seed: {error}");
            }
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn collect(
    platform: Platform,
    named: Vec<&'static Collector>,
    mode: Mode,
) -> Result<ExitCode, String> {
    let env = Env::from_process(platform)?;
    let settings = Settings::load(&env)?;
    // Held until this run ends. A plan deletes nothing, so it never waits on a run.
    let _lock = match mode {
        Mode::Report => None,
        Mode::Apply => match lock::RunLock::take(&env)? {
            lock::Taken::Held(lock) => Some(lock),
            lock::Taken::Busy => {
                println!("ensa: another run is deleting; skipping this one");
                return Ok(ExitCode::SUCCESS);
            }
        },
    };
    let chosen: Vec<&Collector> = ALL
        .iter()
        .filter(|collector| match named.is_empty() {
            true => settings.enabled(collector),
            false => named.iter().any(|name| name.name() == collector.name()),
        })
        .collect();
    let before = platform::free_bytes(&env.home);
    let (_, tally) = chosen.iter().fold(
        (Context::new(&env, &settings), Tally::default()),
        |(context, total), collector| {
            let tally = run_collector(collector, &context, mode);
            // What a collector deleted may be what the next one would look at.
            let context = match tally.applied {
                0 => context,
                _ => context.resurvey(),
            };
            (context, total.add(tally))
        },
    );
    match (mode, before, platform::free_bytes(&env.home)) {
        (Mode::Report, _, _) => println!(
            "ensa: would free up to {} of folders (less where clones share disk blocks), plus what the tools clean",
            fsutil::human(tally.bytes)
        ),
        (Mode::Apply, Ok(before), Ok(after)) => println!(
            "ensa: freed {}, {} free",
            fsutil::human(after.saturating_sub(before)),
            fsutil::human(after)
        ),
        (Mode::Apply, _, _) => {}
    }
    Ok(match tally.failed {
        0 => ExitCode::SUCCESS,
        _ => ExitCode::FAILURE,
    })
}

#[derive(Default)]
struct Tally {
    applied: usize,
    failed: usize,
    /// Disk space of the folders planned or removed.
    bytes: u64,
}

impl Tally {
    fn add(self, other: Self) -> Self {
        Self {
            applied: self.applied + other.applied,
            failed: self.failed + other.failed,
            bytes: self.bytes + other.bytes,
        }
    }
}

enum Outcome {
    Noted,
    Planned { bytes: u64 },
    Applied { bytes: u64 },
    Failed,
}

fn run_collector(collector: &Collector, context: &Context, mode: Mode) -> Tally {
    let name = collector.name();
    collector
        .plan(context)
        .into_iter()
        .map(|step| take(name, step, context.env, mode))
        .map(|outcome| match outcome {
            Outcome::Noted => Tally::default(),
            Outcome::Planned { bytes } => Tally {
                bytes,
                ..Tally::default()
            },
            Outcome::Applied { bytes } => Tally {
                applied: 1,
                bytes,
                ..Tally::default()
            },
            Outcome::Failed => Tally {
                failed: 1,
                ..Tally::default()
            },
        })
        .fold(Tally::default(), Tally::add)
}

/// Prints a step and, in `Apply` mode, carries out its effect and logs it.
fn take(name: &str, step: Step, env: &Env, mode: Mode) -> Outcome {
    match (step, mode) {
        (Step::Note(note), _) => {
            println!("{name}: {note}");
            Outcome::Noted
        }
        (Step::Problem(problem), _) => {
            eprintln!("{name}: {problem}");
            Outcome::Failed
        }
        (Step::Act { what, effect }, Mode::Report) => {
            let bytes = effect.dir().map_or(0, fsutil::disk_usage);
            println!("{name}: would {what}{}", size_suffix(bytes));
            Outcome::Planned { bytes }
        }
        (Step::Act { what, effect }, Mode::Apply) => {
            let measured = effect.dir().map(fsutil::disk_usage);
            match apply(effect, env) {
                Ok(summary) => {
                    let freed = match (measured, summary) {
                        (Some(bytes), _) => Freed::Measured(bytes),
                        (None, Some(line)) => Freed::Reported(line),
                        (None, None) => Freed::Unknown,
                    };
                    let detail = freed.detail().map(|detail| format!(", {detail}"));
                    println!("{name}: {what}{}", detail.unwrap_or_default());
                    if let Err(error) = log::append(env, name, &what, &freed) {
                        eprintln!("{name}: could not log the deletion: {error}");
                    }
                    Outcome::Applied {
                        bytes: measured.unwrap_or(0),
                    }
                }
                Err(error) => {
                    eprintln!("{name}: failed to {what}: {error}");
                    Outcome::Failed
                }
            }
        }
    }
}

fn size_suffix(bytes: u64) -> String {
    match bytes {
        0 => String::new(),
        _ => format!(", {}", fsutil::human(bytes)),
    }
}

fn list(env: &Env, settings: &Settings) {
    let rows: Vec<[String; 4]> = ALL
        .iter()
        .map(|collector| {
            let state = match settings.enabled(collector) {
                true => "on",
                false => "off",
            };
            let tool = match collector.program() {
                None => "-",
                Some(program) if env.on_path(program) => "installed",
                Some(_) => "missing",
            };
            [
                collector.name().to_owned(),
                state.to_owned(),
                tool.to_owned(),
                collector.what().to_owned(),
            ]
        })
        .collect();
    let width = |column: usize| rows.iter().map(|row| row[column].len()).max().unwrap_or(0);
    let (name, state, tool) = (width(0), width(1), width(2));
    rows.iter().for_each(|[n, s, t, what]| {
        println!("{n:name$}  {s:state$}  {t:tool$}  {what}");
    });
}

/// Serializes tests that hold file locks with tests that spawn processes. A child forked while a
/// lock file is open inherits the descriptor until it execs, so for a moment the lock outlives
/// the test's drop, and a lock test running alongside a spawning one fails at random.
#[cfg(test)]
pub static FORK_GUARD: std::sync::Mutex<()> = std::sync::Mutex::new(());
