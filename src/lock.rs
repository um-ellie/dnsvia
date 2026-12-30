//! A tiny inter-process lock, with no dependencies and no unsafe code.
//!
//! `mkdir` is atomic on POSIX, so creating the lock directory is the
//! test-and-set. The owner's pid is stored inside; a lock left behind
//! by a crashed process is recognised (pid gone, or pid reused by a
//! program that is not dnsvia) and taken over. This stops two
//! simultaneous `sudo dnsvia ...` runs from interleaving profile
//! writes or backend changes.

use crate::error::{AppError, Result};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const LOCK_PATH: &str = "/run/dnsvia.lock";

#[derive(Debug)]
pub struct LockGuard {
    dir: PathBuf,
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.dir.join("pid"));
        let _ = fs::remove_dir(&self.dir);
    }
}

pub fn acquire() -> Result<LockGuard> {
    acquire_at(Path::new(LOCK_PATH))
}

pub fn acquire_at(dir: &Path) -> Result<LockGuard> {
    for _ in 0..3 {
        match fs::create_dir(dir) {
            Ok(()) => {
                let pid = std::process::id().to_string();
                if let Err(e) = fs::write(dir.join("pid"), pid) {
                    let _ = fs::remove_dir(dir);
                    return Err(AppError::runtime(format!(
                        "cannot write lock file in {}: {e}",
                        dir.display()
                    )));
                }
                return Ok(LockGuard {
                    dir: dir.to_path_buf(),
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                // The owner may have created the directory a moment ago
                // and not written its pid yet; that is not a stale lock.
                let fresh = fs::metadata(dir)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.elapsed().ok())
                    .is_some_and(|age| age < Duration::from_secs(2));
                if fresh && !dir.join("pid").exists() {
                    return Err(AppError::runtime(
                        "another dnsvia process is starting; wait a moment and retry",
                    ));
                }
                if let Some(pid) = active_owner(dir) {
                    return Err(AppError::runtime(format!(
                        "another dnsvia process is running (pid {pid}); wait for it to finish"
                    )));
                }
                // Stale lock: move it aside atomically, then retry.
                // If another contender wins the rename, we just retry.
                let trash = stale_path(dir);
                if fs::rename(dir, &trash).is_ok() {
                    let _ = fs::remove_dir_all(&trash);
                }
            }
            Err(e) => {
                return Err(AppError::runtime(format!(
                    "cannot create lock {}: {e}",
                    dir.display()
                )));
            }
        }
    }
    Err(AppError::runtime(
        "could not acquire the dnsvia lock; try again",
    ))
}

/// Returns the pid if a live dnsvia process owns the lock.
fn active_owner(dir: &Path) -> Option<u32> {
    let pid: u32 = fs::read_to_string(dir.join("pid"))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    if pid == std::process::id() {
        return Some(pid);
    }
    let comm = fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
    if comm.trim() == "dnsvia" {
        Some(pid)
    } else {
        None
    }
}

fn stale_path(dir: &Path) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_nanos();
    let name = format!(
        "{}.stale.{}.{}",
        dir.file_name().unwrap_or_default().to_string_lossy(),
        std::process::id(),
        nanos
    );
    dir.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("dnsvia-lock-test-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn second_acquire_fails_and_drop_releases() {
        let base = temp_dir("basic");
        let lock = base.join("dnsvia.lock");
        let guard = acquire_at(&lock).unwrap();
        assert!(acquire_at(&lock).is_err());
        drop(guard);
        assert!(acquire_at(&lock).is_ok());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn stale_lock_is_taken_over() {
        let base = temp_dir("stale");
        let lock = base.join("dnsvia.lock");
        fs::create_dir(&lock).unwrap();
        // A pid that cannot be a live dnsvia process.
        fs::write(lock.join("pid"), "999999999").unwrap();
        assert!(acquire_at(&lock).is_ok());
        let _ = fs::remove_dir_all(&base);
    }
}
