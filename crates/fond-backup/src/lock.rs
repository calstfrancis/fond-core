//! The backup lock: `backup.lock` in the shared Fond data folder, held with an OS file lock
//! for the whole of a commit or a sync. Flatpak sandboxes share the host's kernel, so two
//! apps in two sandboxes see the same lock. The lock is released when the process ends,
//! however it ends, so a crash never leaves it stuck.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::Path;
use std::time::{Duration, Instant};

use crate::error::{BackupError, Result};

const FILE: &str = "backup.lock";

#[derive(Debug)]
pub struct BackupLock {
    _file: File,
}

impl BackupLock {
    /// Take the lock in `dir`, waiting up to `wait` for another app to finish.
    pub fn acquire(dir: &Path, wait: Duration) -> Result<BackupLock> {
        std::fs::create_dir_all(dir)?;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(FILE))?;
        let start = Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(BackupLock { _file: file }),
                Err(TryLockError::WouldBlock) => {
                    if start.elapsed() >= wait {
                        return Err(BackupError::LockBusy);
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(TryLockError::Error(e)) => return Err(e.into()),
            }
        }
    }
}
