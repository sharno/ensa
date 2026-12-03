//! One `ensa run` at a time: a scheduled run and a manual one would race to delete the same
//! folders. The lock is an advisory file lock, so the OS drops it when a run exits or crashes.

use crate::env::Env;
use std::fs::{self, File, TryLockError};

pub struct RunLock {
    _file: File,
}

pub enum Taken {
    Held(RunLock),
    /// Another run holds it.
    Busy,
}

impl RunLock {
    pub fn take(env: &Env) -> Result<Taken, String> {
        let path = env.state_home.join("ensa/run.lock");
        let file = path
            .parent()
            .map_or(Ok(()), fs::create_dir_all)
            .and_then(|()| File::create(&path))
            .map_err(|error| format!("{}: {error}", path.display()))?;
        match file.try_lock() {
            Ok(()) => Ok(Taken::Held(RunLock { _file: file })),
            Err(TryLockError::WouldBlock) => Ok(Taken::Busy),
            Err(TryLockError::Error(error)) => Err(format!("{}: {error}", path.display())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::testing;
    use std::time::SystemTime;

    #[test]
    fn a_second_run_waits_for_the_first_to_end() {
        let _guard = crate::FORK_GUARD
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let home = tempfile::tempdir().unwrap();
        let env = testing::scripted(home.path(), SystemTime::UNIX_EPOCH, &[], |_, program, _| {
            Err(format!("{program} should not run"))
        });
        let first = RunLock::take(&env).unwrap();
        assert!(matches!(first, Taken::Held(_)));
        assert!(matches!(RunLock::take(&env), Ok(Taken::Busy)));
        drop(first);
        assert!(matches!(RunLock::take(&env), Ok(Taken::Held(_))));
    }
}
