//! The few things that differ between macOS and Linux.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    MacOs,
    Linux,
}

impl Platform {
    pub fn current() -> Result<Self, String> {
        match std::env::consts::OS {
            "macos" => Ok(Self::MacOs),
            "linux" => Ok(Self::Linux),
            other => Err(format!(
                "{other} is not supported; reclaim runs on macOS and Linux"
            )),
        }
    }

    /// Working directories of this user's running processes. A shell or server sitting in a
    /// checkout means someone uses it, however old its files are.
    pub fn process_cwds(self) -> Result<Vec<PathBuf>, String> {
        let cwds = match self {
            Self::MacOs => lsof_cwds()?,
            Self::Linux => proc_cwds(),
        };
        match cwds.is_empty() {
            true => Err("found no running processes to protect".to_owned()),
            false => Ok(cwds),
        }
    }
}

/// lsof exits 1 whenever it cannot inspect some process, so its status says nothing; an empty
/// listing does.
fn lsof_cwds() -> Result<Vec<PathBuf>, String> {
    Command::new("/usr/sbin/lsof")
        .args(["-a", "-d", "cwd", "-Fn"])
        .output()
        .map(|output| parse_lsof_names(&String::from_utf8_lossy(&output.stdout)))
        .map_err(|error| format!("lsof: {error}"))
}

/// `lsof -F n` prints one field per line, tagged by its first character; `n` is the file name.
fn parse_lsof_names(output: &str) -> Vec<PathBuf> {
    output
        .lines()
        .filter_map(|line| line.strip_prefix('n'))
        .map(PathBuf::from)
        .collect()
}

/// Other users' processes fail to read and drop out, which is fine: their files are theirs.
fn proc_cwds() -> Vec<PathBuf> {
    fs::read_dir("/proc")
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .bytes()
                        .all(|b| b.is_ascii_digit())
                })
                .filter_map(|entry| fs::read_link(entry.path().join("cwd")).ok())
                .collect()
        })
        .unwrap_or_default()
}

/// Bytes available to an unprivileged user on the volume holding `path`.
#[cfg(target_os = "macos")]
pub fn free_bytes(path: &Path) -> io::Result<u64> {
    use std::ffi::CString;
    use std::mem::MaybeUninit;
    use std::os::unix::ffi::OsStrExt;

    let path = CString::new(path.as_os_str().as_bytes())?;
    let mut stat = MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: `path` is NUL-terminated and `stat` is a valid out pointer that statfs fills.
    match unsafe { libc::statfs(path.as_ptr(), stat.as_mut_ptr()) } {
        0 => {
            // SAFETY: statfs returned 0, so it initialized `stat`.
            let stat = unsafe { stat.assume_init() };
            Ok(stat.f_bavail * u64::from(stat.f_bsize))
        }
        _ => Err(io::Error::last_os_error()),
    }
}

/// Bytes available to an unprivileged user on the volume holding `path`.
#[cfg(target_os = "linux")]
pub fn free_bytes(path: &Path) -> io::Result<u64> {
    use std::ffi::CString;
    use std::mem::MaybeUninit;
    use std::os::unix::ffi::OsStrExt;

    let path = CString::new(path.as_os_str().as_bytes())?;
    let mut stat = MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `path` is NUL-terminated and `stat` is a valid out pointer that statvfs fills.
    match unsafe { libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) } {
        0 => {
            // SAFETY: statvfs returned 0, so it initialized `stat`.
            let stat = unsafe { stat.assume_init() };
            Ok(stat.f_bavail * stat.f_frsize)
        }
        _ => Err(io::Error::last_os_error()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_names_from_lsof_fields() {
        let output = "p123\nfcwd\nn/Users/me/src/app\np456\nfcwd\nn/\n";
        assert_eq!(
            parse_lsof_names(output),
            [PathBuf::from("/Users/me/src/app"), PathBuf::from("/")]
        );
    }
}
