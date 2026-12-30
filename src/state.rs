//! Runtime state: what dnsvia itself activated, recorded in
//! `/run/dnsvia/state` (root-owned, mode 0644, cleared on reboot
//! like the DNS change itself).
//!
//! This is what lets `status` stop guessing, `off` refuse to
//! overwrite an external change, and `uninstall` know whether
//! there is anything to undo at all. It contains nothing secret:
//! the same servers are visible in /etc/resolv.conf and the
//! world-readable profiles file, so unprivileged `status` can
//! read it. Only root can write it: /run is root-owned and the
//! directory is created 0755 by root.

use crate::domain::{Nameserver, ProfileName};
use crate::error::{AppError, Result};
use std::fs;
use std::io::Write;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

pub const STATE_DIR: &str = "/run/dnsvia";
pub const STATE_PATH: &str = "/run/dnsvia/state";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub backend: String,
    pub target: String,
    pub profile: Option<ProfileName>,
    pub servers: Vec<Nameserver>,
    /// Servers in effect before dnsvia first activated. Kept across
    /// profile switches so `off` returns to the original system DNS,
    /// not to the previous dnsvia profile.
    pub previous: Vec<Nameserver>,
    pub applied_at: u64,
}

impl State {
    pub fn new(
        backend: &str,
        target: &str,
        profile: Option<&ProfileName>,
        servers: &[Nameserver],
        previous: Vec<Nameserver>,
    ) -> Self {
        Self {
            backend: backend.to_string(),
            target: target.to_string(),
            profile: profile.cloned(),
            servers: servers.to_vec(),
            previous,
            applied_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
        }
    }

    fn render(&self) -> String {
        let list = |servers: &[Nameserver]| {
            if servers.is_empty() {
                "-".to_string()
            } else {
                servers
                    .iter()
                    .map(Nameserver::to_string)
                    .collect::<Vec<_>>()
                    .join(" ")
            }
        };
        format!(
            "version=1\nbackend={}\ntarget={}\nprofile={}\nservers={}\nprevious={}\napplied_at={}\n",
            self.backend,
            self.target,
            self.profile.as_ref().map_or("-", ProfileName::as_str),
            list(&self.servers),
            list(&self.previous),
            self.applied_at,
        )
    }

    fn parse(text: &str) -> Result<Self> {
        let mut backend = None;
        let mut target = None;
        let mut profile = None;
        let mut servers = None;
        let mut previous = None;
        let mut applied_at = 0u64;
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            match key {
                "version" if value != "1" => {
                    return Err(AppError::runtime(format!(
                        "unsupported dnsvia state version: {value}"
                    )))
                }
                "backend" => backend = Some(value.to_string()),
                "target" => target = Some(value.to_string()),
                "profile" => {
                    profile = if value == "-" {
                        None
                    } else {
                        Some(ProfileName::parse(value)?)
                    }
                }
                "servers" => servers = Some(parse_list(value)?),
                "previous" => previous = Some(parse_list(value)?),
                "applied_at" => applied_at = value.parse().unwrap_or(0),
                _ => {}
            }
        }
        match (backend, target, servers) {
            (Some(backend), Some(target), Some(servers)) if !servers.is_empty() => Ok(Self {
                backend,
                target,
                profile,
                servers,
                previous: previous.unwrap_or_default(),
                applied_at,
            }),
            _ => Err(AppError::runtime(
                "dnsvia state file is incomplete; remove /run/dnsvia/state if it is stale",
            )),
        }
    }
}

fn parse_list(value: &str) -> Result<Vec<Nameserver>> {
    if value == "-" || value.is_empty() {
        return Ok(Vec::new());
    }
    value
        .split_whitespace()
        .map(|word| {
            Nameserver::parse(word)
                .map_err(|_| AppError::runtime(format!("bad server in dnsvia state: {word}")))
        })
        .collect()
}

pub struct StateStore {
    dir: PathBuf,
}

impl StateStore {
    pub fn production() -> Self {
        Self {
            dir: PathBuf::from(STATE_DIR),
        }
    }

    #[cfg(test)]
    pub fn in_dir(dir: PathBuf) -> Self {
        Self { dir }
    }

    fn path(&self) -> PathBuf {
        self.dir.join("state")
    }

    pub fn load(&self) -> Result<Option<State>> {
        let path = self.path();
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(AppError::runtime(format!(
                    "cannot inspect {}: {e}",
                    path.display()
                )))
            }
        };
        if meta.file_type().is_symlink() || !meta.is_file() || meta.mode() & 0o022 != 0 {
            return Err(AppError::runtime(format!(
                "{} is not a trusted state file; refusing to use it",
                path.display()
            )));
        }
        let text = fs::read_to_string(&path)
            .map_err(|e| AppError::runtime(format!("cannot read {}: {e}", path.display())))?;
        State::parse(&text).map(Some)
    }

    pub fn save(&self, state: &State) -> Result<()> {
        match fs::symlink_metadata(&self.dir) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_dir() || meta.mode() & 0o022 != 0 {
                    return Err(AppError::runtime(format!(
                        "{} is not a trusted directory; refusing to write state",
                        self.dir.display()
                    )));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&self.dir).map_err(|e| {
                    AppError::runtime(format!("cannot create {}: {e}", self.dir.display()))
                })?;
                fs::set_permissions(&self.dir, fs::Permissions::from_mode(0o755)).map_err(|e| {
                    AppError::runtime(format!(
                        "cannot set permissions on {}: {e}",
                        self.dir.display()
                    ))
                })?;
            }
            Err(e) => {
                return Err(AppError::runtime(format!(
                    "cannot inspect {}: {e}",
                    self.dir.display()
                )))
            }
        }

        let tmp = self.dir.join(format!(".state.tmp.{}", std::process::id()));
        let write = (|| -> std::io::Result<()> {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o644)
                .open(&tmp)?;
            file.write_all(state.render().as_bytes())?;
            // Explicit, so a strict umask cannot make status need root.
            file.set_permissions(fs::Permissions::from_mode(0o644))?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp, self.path())?;
            fs::File::open(&self.dir)?.sync_all()
        })();
        if write.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        write.map_err(|e| AppError::runtime(format!("cannot write dnsvia state: {e}")))
    }

    pub fn clear(&self) -> Result<()> {
        match fs::remove_file(self.path()) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(AppError::runtime(format!(
                "cannot remove dnsvia state: {e}"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_through_disk() {
        let dir = std::env::temp_dir().join(format!("dnsvia-state-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        let store = StateStore::in_dir(dir.clone());
        assert!(store.load().unwrap().is_none());

        let profile = ProfileName::parse("home").unwrap();
        let state = State::new(
            "NetworkManager",
            "enp1s0",
            Some(&profile),
            &[Nameserver::parse("1.1.1.1").unwrap()],
            vec![
                Nameserver::parse("192.168.1.1").unwrap(),
                Nameserver::parse("fe80::1%enp12s0").unwrap(),
            ],
        );
        store.save(&state).unwrap();
        assert_eq!(store.load().unwrap(), Some(state));
        assert_eq!(
            fs::metadata(dir.join("state")).unwrap().mode() & 0o777,
            0o644
        );
        store.clear().unwrap();
        assert!(store.load().unwrap().is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_incomplete_state() {
        assert!(State::parse("version=1\nbackend=x\n").is_err());
        assert!(State::parse("version=9\n").is_err());
    }
}
