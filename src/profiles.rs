//! Personal DNS profiles, one per line: `<name> <ip> [ip] [ip]`.
//!
//! The file lives in a root-owned directory and must itself be
//! root-owned and not writable by anyone else; otherwise an
//! unprivileged process could plant a profile that root later
//! activates. Saves are atomic: write a fresh temp file in the same
//! directory, fsync it, rename over the old file, fsync the directory.

use crate::domain::{join_servers, DnsServers, ProfileName};
use crate::error::{AppError, Result};
use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use std::{fs, io};

pub type Profiles = BTreeMap<ProfileName, DnsServers>;

const PROFILES_PATH: &str = "/etc/dnsvia/profiles";
const MAX_FILE_BYTES: u64 = 64 * 1024;

#[derive(Debug)]
pub struct ProfileStore {
    path: PathBuf,
    /// Expected owner uid. `Some(0)` in production; tests use `None`.
    expected_owner: Option<u32>,
}

impl ProfileStore {
    pub fn production() -> Self {
        Self {
            path: PathBuf::from(PROFILES_PATH),
            expected_owner: Some(0),
        }
    }

    #[cfg(test)]
    fn at(path: PathBuf) -> Self {
        Self {
            path,
            expected_owner: None,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> Result<Profiles> {
        let meta = match fs::symlink_metadata(&self.path) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Profiles::new()),
            Err(e) => {
                return Err(AppError::runtime(format!(
                    "cannot inspect {}: {e}",
                    self.path.display()
                )))
            }
        };
        self.check_trusted(&meta, "profiles file")?;
        if meta.len() > MAX_FILE_BYTES {
            return Err(AppError::runtime(format!(
                "{} is unexpectedly large ({} bytes); refusing to read it",
                self.path.display(),
                meta.len()
            )));
        }
        let text = fs::read_to_string(&self.path)
            .map_err(|e| AppError::runtime(format!("cannot read {}: {e}", self.path.display())))?;
        parse_profiles(&text)
            .map_err(|e| AppError::runtime(format!("{}: {e}", self.path.display())))
    }

    pub fn save(&self, profiles: &Profiles) -> Result<()> {
        let dir = self
            .path
            .parent()
            .ok_or_else(|| AppError::runtime("profiles path has no parent directory"))?;
        self.ensure_dir(dir)?;
        let tmp = self.write_temp(dir, &serialize(profiles))?;
        let result = fs::rename(&tmp, &self.path).and_then(|()| sync_dir(dir));
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result.map_err(|e| AppError::runtime(format!("cannot save {}: {e}", self.path.display())))
    }

    /// A trusted path is a real file/directory (not a symlink), owned
    /// by the expected user, and not writable by group or others.
    fn check_trusted(&self, meta: &fs::Metadata, what: &str) -> Result<()> {
        if meta.file_type().is_symlink() {
            return Err(AppError::runtime(format!(
                "{} is a symlink; refusing to trust it",
                self.path.display()
            )));
        }
        if let Some(owner) = self.expected_owner {
            if meta.uid() != owner {
                return Err(AppError::runtime(format!(
                    "{what} {} is owned by uid {}, expected uid {owner}; \
                     fix with: sudo chown -R root:root {}",
                    self.path.display(),
                    meta.uid(),
                    self.path.parent().unwrap_or(&self.path).display()
                )));
            }
        }
        if meta.mode() & 0o022 != 0 {
            return Err(AppError::runtime(format!(
                "{what} {} is writable by group/others (mode {:o}); \
                 fix with: sudo chmod 755 {} && sudo chmod 644 {}",
                self.path.display(),
                meta.mode() & 0o777,
                self.path.parent().unwrap_or(&self.path).display(),
                self.path.display()
            )));
        }
        Ok(())
    }

    fn ensure_dir(&self, dir: &Path) -> Result<()> {
        match fs::symlink_metadata(dir) {
            Ok(meta) => {
                if !meta.is_dir() {
                    return Err(AppError::runtime(format!(
                        "{} exists but is not a directory",
                        dir.display()
                    )));
                }
                // Reuse the file checks, but report the directory path.
                let probe = ProfileStore {
                    path: dir.to_path_buf(),
                    expected_owner: self.expected_owner,
                };
                probe.check_trusted(&meta, "profiles directory")
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => fs::DirBuilder::new()
                .recursive(true)
                .mode(0o755)
                .create(dir)
                .and_then(|()| {
                    // The mode above is masked by umask; set the intended
                    // permissions explicitly so unprivileged list/status
                    // can read profiles.
                    fs::set_permissions(dir, fs::Permissions::from_mode(0o755))
                })
                .map_err(|e| AppError::runtime(format!("cannot create {}: {e}", dir.display()))),
            Err(e) => Err(AppError::runtime(format!(
                "cannot inspect {}: {e}",
                dir.display()
            ))),
        }
    }

    fn write_temp(&self, dir: &Path, content: &str) -> Result<PathBuf> {
        for attempt in 0..16 {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let tmp = dir.join(format!(
                ".profiles.tmp.{}.{}.{}",
                std::process::id(),
                nanos,
                attempt
            ));
            // create_new is O_EXCL: it never follows a planted symlink
            // and never truncates somebody else's temp file.
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&tmp)
            {
                Ok(mut file) => {
                    let write = file
                        .write_all(content.as_bytes())
                        .and_then(|()| file.set_permissions(fs::Permissions::from_mode(0o644)))
                        .and_then(|()| file.sync_all());
                    if let Err(e) = write {
                        let _ = fs::remove_file(&tmp);
                        return Err(AppError::runtime(format!(
                            "cannot write {}: {e}",
                            tmp.display()
                        )));
                    }
                    return Ok(tmp);
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => {
                    return Err(AppError::runtime(format!(
                        "cannot create {}: {e}",
                        tmp.display()
                    )))
                }
            }
        }
        Err(AppError::runtime(
            "could not create a temporary profiles file",
        ))
    }
}

fn sync_dir(dir: &Path) -> io::Result<()> {
    fs::File::open(dir)?.sync_all()
}

/// Pure parser, so it is trivial to test. Blank lines and `#` comments
/// are allowed; duplicate profile names are an error, not last-wins.
pub fn parse_profiles(text: &str) -> Result<Profiles> {
    let mut profiles = Profiles::new();
    for (i, raw_line) in text.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let parts: Vec<String> = line.split_whitespace().map(String::from).collect();
        let (name, ips) = parts.split_first().expect("non-empty line");
        let parsed = ProfileName::parse(name)
            .and_then(|name| DnsServers::parse(ips).map(|servers| (name, servers)))
            .map_err(|e| AppError::runtime(format!("line {}: {e}", i + 1)))?;
        if profiles.insert(parsed.0.clone(), parsed.1).is_some() {
            return Err(AppError::runtime(format!(
                "line {}: duplicate profile '{}'",
                i + 1,
                parsed.0
            )));
        }
    }
    Ok(profiles)
}

pub fn serialize(profiles: &Profiles) -> String {
    let mut out = String::from("# dnsvia profiles: <name> <ip> [ip] [ip]\n");
    for (name, servers) in profiles {
        out.push_str(&format!("{name} {}\n", join_servers(servers.as_slice())));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let text = "# comment\n\nhome 192.168.1.1 1.1.1.1\nwork 10.0.0.53\n";
        let profiles = parse_profiles(text).unwrap();
        assert_eq!(profiles.len(), 2);
        let again = parse_profiles(&serialize(&profiles)).unwrap();
        assert_eq!(profiles, again);
    }

    #[test]
    fn duplicate_profile_is_an_error() {
        assert!(parse_profiles("home 1.1.1.1\nhome 8.8.8.8\n").is_err());
        assert!(parse_profiles("home nope\n").is_err());
    }

    #[test]
    fn save_and_load_through_disk() {
        let dir = std::env::temp_dir().join(format!("dnsvia-profiles-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store = ProfileStore::at(dir.join("profiles"));
        assert!(store.load().unwrap().is_empty());
        let profiles = parse_profiles("home 1.1.1.1\n").unwrap();
        store.save(&profiles).unwrap();
        assert_eq!(store.load().unwrap(), profiles);
        let mode = fs::metadata(store.path()).unwrap().mode() & 0o777;
        assert_eq!(mode, 0o644);
        let _ = fs::remove_dir_all(&dir);
    }
}
