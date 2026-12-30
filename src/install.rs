//! Self-install and self-uninstall.
//!
//! The compiled binary carries its own installer, so installing
//! never needs Cargo or a Rust toolchain on the target machine:
//!
//! ```text
//! sudo ./dnsvia install      # copy this binary to /usr/local/bin
//! sudo dnsvia uninstall      # back to system DNS, remove the binary
//! ```
//!
//! Installation is atomic (temp file in the destination directory,
//! fsync, rename, fsync directory) and refuses to install into a
//! directory that is not root-owned or is writable by others, or
//! over a symlink. The installed copy is root-owned 0755 and never
//! setuid. Profiles are kept on uninstall unless `--purge` is given.

use crate::error::{AppError, Result};
use crate::ui;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const INSTALL_PATH: &str = "/usr/local/bin/dnsvia";
pub const PROFILES_DIR: &str = "/etc/dnsvia";

pub fn install_self() -> Result<()> {
    let source = std::env::current_exe()
        .map_err(|e| AppError::runtime(format!("cannot locate the running binary: {e}")))?;
    let dest = Path::new(INSTALL_PATH);
    if same_file(&source, dest) {
        ui::ok(&format!(
            "dnsvia {} is already installed at {}",
            env!("CARGO_PKG_VERSION"),
            dest.display()
        ));
        return Ok(());
    }
    let existed = dest.exists();
    install_from(&source, dest)?;
    ui::heading("dnsvia install");
    ui::field("source", &source.display().to_string());
    ui::field(
        "installed",
        &format!("{} (root:root, 0755)", dest.display()),
    );
    ui::ok(&format!(
        "dnsvia {} {}",
        env!("CARGO_PKG_VERSION"),
        if existed { "updated" } else { "installed" }
    ));
    ui::field("next step", "dnsvia doctor");
    Ok(())
}

pub fn preview_install() {
    ui::heading("dnsvia install — dry-run, nothing will be changed");
    let source = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "this binary".to_string());
    ui::field("source", &source);
    ui::field(
        "destination",
        &format!("{INSTALL_PATH} (root:root, 0755, atomic replace)"),
    );
    ui::field(
        "profiles",
        "not created now; first 'add' creates /etc/dnsvia",
    );
    ui::ok("dry-run only; run with sudo and without --dry-run to install");
}

/// Copy `source` to `dest` atomically with mode 0755. The caller is
/// responsible for running as root in production; tests use temp dirs.
pub fn install_from(source: &Path, dest: &Path) -> Result<()> {
    let source_meta = fs::metadata(source)
        .map_err(|e| AppError::runtime(format!("cannot inspect {}: {e}", source.display())))?;
    if !source_meta.is_file() || source_meta.len() == 0 {
        return Err(AppError::runtime(format!(
            "{} is not a non-empty regular file",
            source.display()
        )));
    }
    let dir = dest
        .parent()
        .ok_or_else(|| AppError::runtime("install path has no parent directory"))?;
    check_trusted_dir(dir)?;
    if let Ok(meta) = fs::symlink_metadata(dest) {
        if meta.file_type().is_symlink() {
            return Err(AppError::runtime(format!(
                "{} is a symlink; remove it manually first, then install again",
                dest.display()
            )));
        }
        if !meta.is_file() {
            return Err(AppError::runtime(format!(
                "{} exists and is not a regular file",
                dest.display()
            )));
        }
    }

    let tmp = write_temp_copy(source, dir)?;
    let result = fs::rename(&tmp, dest).and_then(|()| sync_dir(dir));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.map_err(|e| AppError::runtime(format!("cannot install to {}: {e}", dest.display())))?;

    let meta = fs::metadata(dest).map_err(|e| {
        AppError::runtime(format!(
            "installed but cannot verify {}: {e}",
            dest.display()
        ))
    })?;
    if meta.len() != source_meta.len() || meta.mode() & 0o777 != 0o755 {
        return Err(AppError::runtime(format!(
            "installed file {} failed verification (size {}, mode {:o})",
            dest.display(),
            meta.len(),
            meta.mode() & 0o777
        )));
    }
    Ok(())
}

fn write_temp_copy(source: &Path, dir: &Path) -> Result<PathBuf> {
    let mut input = fs::File::open(source)
        .map_err(|e| AppError::runtime(format!("cannot read {}: {e}", source.display())))?;
    for attempt in 0..16 {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let tmp = dir.join(format!(
            ".dnsvia.tmp.{}.{}.{}",
            std::process::id(),
            nanos,
            attempt
        ));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o700)
            .open(&tmp)
        {
            Ok(mut output) => {
                let copy = copy_and_hash(&mut input, &mut output).and_then(|hash| {
                    output
                        .set_permissions(fs::Permissions::from_mode(0o755))
                        .and_then(|()| output.sync_all())
                        .map(|()| hash)
                });
                match copy {
                    Ok(hash) => {
                        // Read the temp file back and compare content,
                        // so a short write cannot become the install.
                        let verify = fs::File::open(&tmp).and_then(|mut f| hash_reader(&mut f));
                        match verify {
                            Ok(read_back) if read_back == hash => return Ok(tmp),
                            _ => {
                                let _ = fs::remove_file(&tmp);
                                return Err(AppError::runtime(
                                    "copied binary failed read-back verification",
                                ));
                            }
                        }
                    }
                    Err(e) => {
                        let _ = fs::remove_file(&tmp);
                        return Err(AppError::runtime(format!(
                            "cannot write {}: {e}",
                            tmp.display()
                        )));
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(AppError::runtime(format!(
                    "cannot create {}: {e}",
                    tmp.display()
                )))
            }
        }
    }
    Err(AppError::runtime(
        "could not create a temporary install file",
    ))
}

/// FNV-1a 64-bit: a content check for the copy, not a security hash.
/// Authenticity comes from the release checksum file, verified
/// before running the binary at all.
fn copy_and_hash(input: &mut fs::File, output: &mut fs::File) -> std::io::Result<u64> {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        for &byte in &buf[..n] {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        output.write_all(&buf[..n])?;
    }
    Ok(hash)
}

fn hash_reader(input: &mut fs::File) -> std::io::Result<u64> {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        for &byte in &buf[..n] {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    Ok(hash)
}

fn check_trusted_dir(dir: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(dir)
        .map_err(|e| AppError::runtime(format!("cannot inspect {}: {e}", dir.display())))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(AppError::runtime(format!(
            "{} is not a real directory; refusing to install there",
            dir.display()
        )));
    }
    // In production we run as root and the directory must be
    // root-owned. Tests run unprivileged in temp dirs, so only
    // enforce ownership when we actually are root.
    if effective_uid() == Some(0) && meta.uid() != 0 {
        return Err(AppError::runtime(format!(
            "{} is owned by uid {}, not root; refusing to install there",
            dir.display(),
            meta.uid()
        )));
    }
    if meta.mode() & 0o022 != 0 {
        return Err(AppError::runtime(format!(
            "{} is writable by group/others (mode {:o}); refusing to install there",
            dir.display(),
            meta.mode() & 0o777
        )));
    }
    Ok(())
}

fn effective_uid() -> Option<u32> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|l| l.starts_with("Uid:"))?;
    line.split_whitespace().nth(2)?.parse().ok()
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn sync_dir(dir: &Path) -> std::io::Result<()> {
    fs::File::open(dir)?.sync_all()
}

/// Remove the installed binary. Removing a running executable is
/// fine on Linux; the inode lives until the process exits.
pub fn remove_installed() -> Result<bool> {
    let dest = Path::new(INSTALL_PATH);
    match fs::symlink_metadata(dest) {
        Ok(_) => {
            fs::remove_file(dest)
                .map_err(|e| AppError::runtime(format!("cannot remove {}: {e}", dest.display())))?;
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(AppError::runtime(format!(
            "cannot inspect {}: {e}",
            dest.display()
        ))),
    }
}

/// Delete profiles too (`uninstall --purge`), with the same trust
/// checks as everywhere else: real directory, root-owned.
pub fn purge_profiles() -> Result<bool> {
    let dir = Path::new(PROFILES_DIR);
    let meta = match fs::symlink_metadata(dir) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => {
            return Err(AppError::runtime(format!(
                "cannot inspect {}: {e}",
                dir.display()
            )))
        }
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(AppError::runtime(format!(
            "{} is not a real directory; remove it manually",
            dir.display()
        )));
    }
    if effective_uid() == Some(0) && meta.uid() != 0 {
        return Err(AppError::runtime(format!(
            "{} is owned by uid {}, not root; remove it manually",
            dir.display(),
            meta.uid()
        )));
    }
    fs::remove_dir_all(dir)
        .map_err(|e| AppError::runtime(format!("cannot remove {}: {e}", dir.display())))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("dnsvia-install-test-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn installs_atomically_with_mode_755() {
        let base = temp_dir("basic");
        let source = base.join("dnsvia-new");
        fs::write(&source, b"fake binary v2").unwrap();
        let dest_dir = base.join("bin");
        fs::create_dir(&dest_dir).unwrap();
        fs::set_permissions(&dest_dir, fs::Permissions::from_mode(0o755)).unwrap();
        let dest = dest_dir.join("dnsvia");
        fs::write(&dest, b"old").unwrap();

        install_from(&source, &dest).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"fake binary v2");
        assert_eq!(fs::metadata(&dest).unwrap().mode() & 0o777, 0o755);
        // No temp files left behind.
        assert_eq!(fs::read_dir(&dest_dir).unwrap().count(), 1);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn refuses_symlink_destination() {
        let base = temp_dir("symlink");
        let source = base.join("dnsvia-new");
        fs::write(&source, b"fake").unwrap();
        let target = base.join("important");
        fs::write(&target, b"do not touch").unwrap();
        let dest = base.join("dnsvia");
        std::os::unix::fs::symlink(&target, &dest).unwrap();

        assert!(install_from(&source, &dest).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"do not touch");
        let _ = fs::remove_dir_all(&base);
    }
}
