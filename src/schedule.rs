//! Runs `reclaim run` on a schedule: a launchd agent on macOS, a systemd user timer on Linux.

use crate::ScheduleAction;
use crate::env::Env;
use crate::platform::Platform;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

const LABEL: &str = "io.github.sharno.reclaim";

pub fn apply(action: ScheduleAction, env: &Env) -> Result<(), String> {
    match (action, env.platform) {
        (ScheduleAction::Install { every }, Platform::MacOs) => {
            install_launchd(env, &current_exe()?, every)
        }
        (ScheduleAction::Install { every }, Platform::Linux) => {
            install_systemd(env, &current_exe()?, every)
        }
        (ScheduleAction::Remove, Platform::MacOs) => remove_launchd(env),
        (ScheduleAction::Remove, Platform::Linux) => remove_systemd(env),
    }
}

fn current_exe() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|error| format!("cannot find this program: {error}"))
}

fn launchd_plist(env: &Env) -> PathBuf {
    env.home.join(format!("Library/LaunchAgents/{LABEL}.plist"))
}

fn launchd_domain() -> String {
    // SAFETY: getuid has no preconditions and cannot fail.
    format!("gui/{}", unsafe { libc::getuid() })
}

fn install_launchd(env: &Env, exe: &Path, every: Duration) -> Result<(), String> {
    let plist = launchd_plist(env);
    let log = env.home.join("Library/Logs/reclaim.log");
    write(
        &plist,
        &plist_text(exe, every, &env.path().to_string_lossy(), &log),
    )?;
    let domain = launchd_domain();
    // Replacing a loaded agent needs it unloaded first; a first install has nothing to unload.
    let _ = env.run(
        &env.home,
        "launchctl",
        &["bootout", &format!("{domain}/{LABEL}")],
    );
    env.run(
        &env.home,
        "launchctl",
        &["bootstrap", &domain, &plist.to_string_lossy()],
    )?;
    println!(
        "reclaim runs every {}; log: {}",
        humantime::format_duration(every),
        log.display()
    );
    Ok(())
}

fn remove_launchd(env: &Env) -> Result<(), String> {
    let plist = launchd_plist(env);
    let _ = env.run(
        &env.home,
        "launchctl",
        &["bootout", &format!("{}/{LABEL}", launchd_domain())],
    );
    remove(&plist)
}

fn systemd_dir(env: &Env) -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| env.home.join(".config"))
        .join("systemd/user")
}

fn install_systemd(env: &Env, exe: &Path, every: Duration) -> Result<(), String> {
    let dir = systemd_dir(env);
    write(
        &dir.join("reclaim.service"),
        &service_text(exe, &env.path().to_string_lossy()),
    )?;
    write(&dir.join("reclaim.timer"), &timer_text(every))?;
    env.run(&env.home, "systemctl", &["--user", "daemon-reload"])?;
    env.run(
        &env.home,
        "systemctl",
        &["--user", "enable", "--now", "reclaim.timer"],
    )?;
    println!(
        "reclaim runs every {}; log: journalctl --user -u reclaim",
        humantime::format_duration(every)
    );
    Ok(())
}

fn remove_systemd(env: &Env) -> Result<(), String> {
    let dir = systemd_dir(env);
    let _ = env.run(
        &env.home,
        "systemctl",
        &["--user", "disable", "--now", "reclaim.timer"],
    );
    remove(&dir.join("reclaim.timer"))?;
    remove(&dir.join("reclaim.service"))?;
    env.run(&env.home, "systemctl", &["--user", "daemon-reload"])
        .map(drop)
}

fn write(path: &Path, text: &str) -> Result<(), String> {
    path.parent()
        .map(fs::create_dir_all)
        .transpose()
        .and_then(|_| fs::write(path, text))
        .map_err(|error| format!("{}: {error}", path.display()))
}

fn remove(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => {
            println!("removed {}", path.display());
            Ok(())
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

/// Schedulers start jobs with a minimal PATH, so the agent keeps the PATH it was installed from.
fn plist_text(exe: &Path, every: Duration, path: &str, log: &Path) -> String {
    let exe = xml_escape(&exe.to_string_lossy());
    let log = xml_escape(&log.to_string_lossy());
    let path = xml_escape(path);
    let seconds = every.as_secs();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key><array><string>{exe}</string><string>run</string></array>
  <key>StartInterval</key><integer>{seconds}</integer>
  <key>EnvironmentVariables</key><dict><key>PATH</key><string>{path}</string></dict>
  <key>StandardOutPath</key><string>{log}</string>
  <key>StandardErrorPath</key><string>{log}</string>
  <key>ProcessType</key><string>Background</string>
  <key>LowPriorityIO</key><true/>
  <key>Nice</key><integer>10</integer>
</dict>
</plist>
"#
    )
}

fn service_text(exe: &Path, path: &str) -> String {
    format!(
        "[Unit]\nDescription=Free disk space with reclaim\n\n\
         [Service]\nType=oneshot\nExecStart=\"{}\" run\nEnvironment=\"PATH={path}\"\n\
         Nice=10\nIOSchedulingClass=idle\n",
        exe.display()
    )
}

fn timer_text(every: Duration) -> String {
    format!(
        "[Unit]\nDescription=Run reclaim every {}\n\n\
         [Timer]\nOnBootSec=15min\nOnUnitActiveSec={}s\n\n\
         [Install]\nWantedBy=timers.target\n",
        humantime::format_duration(every),
        every.as_secs()
    )
}

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_carry_the_program_interval_and_path() {
        let day = Duration::from_secs(86_400);
        let plist = plist_text(
            Path::new("/bin/re&claim"),
            day,
            "/usr/bin",
            Path::new("/log"),
        );
        assert!(plist.contains("<string>/bin/re&amp;claim</string><string>run</string>"));
        assert!(plist.contains("<integer>86400</integer>"));
        assert!(
            service_text(Path::new("/bin/reclaim"), "/usr/bin")
                .contains("ExecStart=\"/bin/reclaim\" run")
        );
        assert!(timer_text(day).contains("OnUnitActiveSec=86400s"));
    }
}
