//! Container engines: prune images and anonymous volumes nothing uses. Stopped containers stay,
//! since some are dev environments whose writable layer is their state, and so do named volumes,
//! which hold databases.

use crate::env::Env;
use crate::platform::Platform;
use crate::step::{Effect, Step, run};

#[derive(Clone, Copy)]
pub enum Engine {
    Podman,
    Docker,
}

impl Engine {
    pub fn name(self) -> &'static str {
        match self {
            Self::Podman => "podman",
            Self::Docker => "docker",
        }
    }

    pub fn what(self) -> &'static str {
        match self {
            Self::Podman => {
                "unused Podman images and anonymous volumes older than 7 days, then a VM disk trim"
            }
            Self::Docker => {
                "unused Docker images, build cache and anonymous volumes older than 7 days"
            }
        }
    }

    pub fn program(self) -> &'static str {
        self.name()
    }
}

pub fn plan(engine: Engine, env: &Env) -> Vec<Step> {
    if !env.on_path(engine.program()) {
        return vec![Step::Note(format!(
            "skip: {} is not installed",
            engine.program()
        ))];
    }
    match engine {
        Engine::Podman => podman(env),
        Engine::Docker => docker(env),
    }
}

fn prune_images(program: &'static str) -> Step {
    Step::Act {
        what: "prune images no container uses, created over 7 days ago".to_owned(),
        effect: run(
            program,
            &[
                "image",
                "prune",
                "--all",
                "--force",
                "--filter",
                "until=168h",
            ],
        ),
    }
}

/// Where Podman runs containers. On macOS it is a VM: deleting files there frees blocks inside
/// the VM only, and its disk image keeps growing until something trims it. Everything needs the
/// VM up, so a stopped one is skipped, not started.
enum PodmanHost {
    Native,
    RunningVm,
    StoppedVm(String),
}

impl PodmanHost {
    fn detect(env: &Env) -> Result<Self, String> {
        match env.platform {
            Platform::Linux => Ok(Self::Native),
            Platform::MacOs => env
                .run(
                    &env.home,
                    "podman",
                    &["machine", "inspect", "--format", "{{.State}}"],
                )
                .map(|state| match state.trim() {
                    "running" => Self::RunningVm,
                    other => Self::StoppedVm(other.to_owned()),
                }),
        }
    }
}

fn podman(env: &Env) -> Vec<Step> {
    let volumes = || {
        env.run(
            &env.home,
            "podman",
            &[
                "volume",
                "ls",
                "--filter",
                "dangling=true",
                "--filter",
                "until=168h",
                "--format",
                "{{.Name}} {{.Anonymous}}",
            ],
        )
        .map(|listing| podman_anonymous(&listing))
    };
    let prune = || {
        [prune_images("podman")]
            .into_iter()
            .chain(remove_volumes("podman", volumes()))
    };
    match PodmanHost::detect(env) {
        Err(error) => vec![Step::Note(format!("skip: {error}"))],
        Ok(PodmanHost::StoppedVm(state)) => vec![Step::Note(format!("skip: the VM is {state}"))],
        Ok(PodmanHost::Native) => prune().collect(),
        Ok(PodmanHost::RunningVm) => prune()
            .chain([Step::Act {
                what: "trim the VM disk".to_owned(),
                effect: run("podman", &["machine", "ssh", "sudo", "fstrim", "-av"]),
            }])
            .collect(),
    }
}

/// What the docker CLI talks to. It may be Podman's compatible socket; the podman collector
/// covers that, and Docker-only commands such as `builder prune` would fail.
enum DockerDaemon {
    Docker,
    Podman,
}

impl DockerDaemon {
    /// Podman names itself among the server components; its platform name is the VM's distro.
    fn detect(env: &Env) -> Result<Self, String> {
        env.run(
            &env.home,
            "docker",
            &[
                "version",
                "--format",
                "{{range .Server.Components}}{{.Name}} {{end}}",
            ],
        )
        .map(|components| match components.contains("Podman") {
            true => Self::Podman,
            false => Self::Docker,
        })
    }
}

fn docker(env: &Env) -> Vec<Step> {
    match DockerDaemon::detect(env) {
        Err(error) => vec![Step::Note(format!(
            "skip: the daemon is not reachable: {error}"
        ))],
        Ok(DockerDaemon::Podman) => vec![Step::Note(
            "skip: docker talks to Podman; the podman collector covers it".to_owned(),
        )],
        Ok(DockerDaemon::Docker) => {
            let builder = Step::Act {
                what: "prune build cache unused for 7 days".to_owned(),
                effect: run(
                    "docker",
                    &["builder", "prune", "--force", "--filter", "until=168h"],
                ),
            };
            // Docker labels the volumes it creates for a container's anonymous mounts.
            let volumes = env
                .run(
                    &env.home,
                    "docker",
                    &[
                        "volume",
                        "ls",
                        "--quiet",
                        "--filter",
                        "dangling=true",
                        "--filter",
                        "label=com.docker.volume.anonymous",
                    ],
                )
                .map(|listing| listing.lines().map(str::to_owned).collect());
            [prune_images("docker"), builder]
                .into_iter()
                .chain(remove_volumes("docker", volumes))
                .collect()
        }
    }
}

fn remove_volumes(program: &'static str, names: Result<Vec<String>, String>) -> Option<Step> {
    match names {
        Err(error) => Some(Step::Problem(error)),
        Ok(names) if names.is_empty() => None,
        Ok(names) => Some(Step::Act {
            what: format!("remove {} anonymous volumes no container uses", names.len()),
            effect: Effect::Run {
                program,
                args: ["volume".to_owned(), "rm".to_owned()]
                    .into_iter()
                    .chain(names)
                    .collect(),
            },
        }),
    }
}

fn podman_anonymous(listing: &str) -> Vec<String> {
    listing
        .lines()
        .filter_map(
            |line| match line.split_whitespace().collect::<Vec<_>>()[..] {
                [name, "true"] => Some(name.to_owned()),
                _ => None,
            },
        )
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::testing;
    use std::path::Path;
    use std::time::SystemTime;

    /// What each planned step says, without carrying it out.
    fn plan_lines(
        engine: Engine,
        platform: Platform,
        script: fn(&[&str]) -> &'static str,
    ) -> Vec<String> {
        let mut env = testing::scripted(
            Path::new("/home"),
            SystemTime::UNIX_EPOCH,
            &["podman", "docker"],
            move |_, _, args| Ok(script(args).to_owned()),
        );
        env.platform = platform;
        plan(engine, &env)
            .into_iter()
            .map(|step| match step {
                Step::Act { what, .. } => what,
                Step::Note(note) => format!("note: {note}"),
                Step::Problem(problem) => format!("problem: {problem}"),
            })
            .collect()
    }

    #[test]
    fn skips_a_stopped_podman_vm_and_trims_a_running_one() {
        let stopped = plan_lines(Engine::Podman, Platform::MacOs, |args| match args {
            ["machine", "inspect", ..] => "stopped\n",
            _ => panic!("ran {args:?} with the VM stopped"),
        });
        assert_eq!(stopped, ["note: skip: the VM is stopped"]);

        let running = plan_lines(Engine::Podman, Platform::MacOs, |args| match args {
            ["machine", "inspect", ..] => "running\n",
            ["volume", "ls", ..] => "d382f0 true\npostgres false\n",
            _ => panic!("unexpected podman {args:?}"),
        });
        assert_eq!(
            running,
            [
                "prune images no container uses, created over 7 days ago",
                "remove 1 anonymous volumes no container uses",
                "trim the VM disk",
            ]
        );
    }

    #[test]
    fn leaves_docker_on_podman_to_the_podman_collector() {
        let lines = plan_lines(Engine::Docker, Platform::Linux, |args| match args {
            ["version", ..] => "Podman Engine Conmon \n",
            _ => panic!("unexpected docker {args:?}"),
        });
        assert_eq!(
            lines,
            ["note: skip: docker talks to Podman; the podman collector covers it"]
        );
    }

    #[test]
    fn keeps_named_podman_volumes() {
        assert_eq!(
            podman_anonymous("d382f0 true\nworkflows_dbos-postgres false\n8cfb0a true\n"),
            ["d382f0", "8cfb0a"]
        );
    }
}
