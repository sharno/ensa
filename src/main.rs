//! reclaim frees disk space by deleting what a rebuild, re-pull or reinstall restores: idle build
//! output, merged worktrees, toolchains no project pins, unused container images and tool caches.
//!
//! Every collector only plans: it returns steps, and one executor applies them. `reclaim plan`
//! prints the same steps `reclaim run` would take.

mod checkout;
mod collectors;
mod config;
mod env;
mod fsutil;
mod platform;
mod schedule;
mod step;
mod survey;

use clap::{Parser, Subcommand};
use collectors::{ALL, Collector, Context};
use config::Settings;
use env::Env;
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
    /// Show what `run` would delete, without deleting anything.
    Plan {
        /// Collectors to plan. Defaults to the enabled ones; naming one runs it even if disabled.
        #[arg(value_parser = collectors::by_name)]
        collectors: Vec<&'static Collector>,
    },
    /// Delete what the collectors find.
    Run {
        /// Collectors to run. Defaults to the enabled ones; naming one runs it even if disabled.
        #[arg(value_parser = collectors::by_name)]
        collectors: Vec<&'static Collector>,
    },
    /// List every collector, whether it is enabled and whether its tool is installed.
    List,
    /// Run `reclaim run` on a schedule: launchd on macOS, a systemd user timer on Linux.
    Schedule {
        #[command(subcommand)]
        action: ScheduleAction,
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

#[derive(Clone, Copy)]
enum Mode {
    Report,
    Apply,
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("reclaim: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<ExitCode, String> {
    let platform = Platform::current()?;
    match cli.command {
        Command::Plan { collectors } => collect(platform, collectors, Mode::Report),
        Command::Run { collectors } => collect(platform, collectors, Mode::Apply),
        Command::List => {
            let env = Env::without_processes(platform)?;
            list(&env, &Settings::load(&env)?);
            Ok(ExitCode::SUCCESS)
        }
        Command::Schedule { action } => {
            schedule::apply(action, &Env::without_processes(platform)?).map(|()| ExitCode::SUCCESS)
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
    let chosen: Vec<&Collector> = ALL
        .iter()
        .filter(|collector| match named.is_empty() {
            true => settings.enabled(collector),
            false => named.iter().any(|name| name.name() == collector.name()),
        })
        .collect();
    let before = platform::free_bytes(&env.home);
    let (_, failures) = chosen.iter().fold(
        (Context::new(&env, &settings), 0),
        |(context, failures), collector| {
            let tally = run_collector(collector, &context, mode);
            // What a collector deleted may be what the next one would look at.
            let context = match tally.applied {
                0 => context,
                _ => context.resurvey(),
            };
            (context, failures + tally.failed)
        },
    );
    if let (Mode::Apply, Ok(before), Ok(after)) = (mode, before, platform::free_bytes(&env.home)) {
        println!(
            "reclaim: freed {:.1} GB, {:.1} GB free",
            gb(after.saturating_sub(before)),
            gb(after)
        );
    }
    Ok(match failures {
        0 => ExitCode::SUCCESS,
        _ => ExitCode::FAILURE,
    })
}

#[derive(Default)]
struct Tally {
    applied: usize,
    failed: usize,
}

enum Outcome {
    Noted,
    Applied,
    Failed,
}

fn run_collector(collector: &Collector, context: &Context, mode: Mode) -> Tally {
    let name = collector.name();
    collector
        .plan(context)
        .into_iter()
        .map(|step| take(name, step, context.env, mode))
        .fold(Tally::default(), |tally, outcome| match outcome {
            Outcome::Noted => tally,
            Outcome::Applied => Tally {
                applied: tally.applied + 1,
                ..tally
            },
            Outcome::Failed => Tally {
                failed: tally.failed + 1,
                ..tally
            },
        })
}

/// Prints a step and, in `Apply` mode, carries out its effect.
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
        (Step::Act { what, .. }, Mode::Report) => {
            println!("{name}: would {what}");
            Outcome::Noted
        }
        (Step::Act { what, effect }, Mode::Apply) => match apply(effect, env) {
            Ok(summary) => {
                let summary = summary.map(|line| format!(": {line}")).unwrap_or_default();
                println!("{name}: {what}{summary}");
                Outcome::Applied
            }
            Err(error) => {
                eprintln!("{name}: failed to {what}: {error}");
                Outcome::Failed
            }
        },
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

fn gb(bytes: u64) -> f64 {
    bytes as f64 / 1e9
}

/// Serializes tests that hold file locks with tests that spawn processes. A child forked while a
/// lock file is open inherits the descriptor until it execs, so for a moment the lock outlives
/// the test's drop, and a lock test running alongside a spawning one fails at random.
#[cfg(test)]
pub static FORK_GUARD: std::sync::Mutex<()> = std::sync::Mutex::new(());
