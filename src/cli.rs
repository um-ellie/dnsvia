//! Command line parsing: text in, typed `Command` out. No side effects.

use crate::completions::Shell;
use crate::domain::{DnsServers, ProfileName};
use crate::error::{AppError, Result};

pub const HELP: &str = "dnsvia — switch this machine's DNS to your own saved profiles

Daily
  sudo dnsvia on [name]            activate a profile (the name can be
                                   left out with only one profile)
  sudo dnsvia off [--force]        back to system DNS
  dnsvia status [--json]           backend, scope, servers in effect

Profiles
  sudo dnsvia add <name> <ip>...   save or update a profile (1-3 IPs)
  sudo dnsvia remove <name>        delete a profile
  dnsvia list [--names] [--json]   saved profiles (● = in effect now)
  dnsvia show <name>               show one profile
  sudo dnsvia set <ip>...          activate servers without saving

Check (read-only, no root)
  dnsvia test [name | ip...]       ask servers a real DNS question
  dnsvia doctor [--json]           what manages DNS here, and the
                                   files dnsvia keeps on this machine

System
  sudo ./dnsvia install            install to /usr/local/bin/dnsvia
                                   (no Cargo needed)
  sudo dnsvia uninstall            back to system DNS, remove the binary
  sudo dnsvia uninstall --purge    also delete saved profiles
  dnsvia completions <bash|zsh|fish>
                                   print a shell completion script
  dnsvia man                       print the man page (roff)
  dnsvia --version                 show version

Preview a change without root and without touching the system:
  dnsvia on [name] --dry-run
  dnsvia set <ip>... --dry-run
  dnsvia off --dry-run
  dnsvia install --dry-run
  dnsvia uninstall --dry-run

Changes are runtime-only: they last until 'dnsvia off', a link
reset/reconnect (systemd-resolved), or reboot. Profiles are stored
root-owned in /etc/dnsvia/profiles.

Examples:
  sudo dnsvia add home 192.168.1.1 1.1.1.1
  dnsvia test home
  sudo dnsvia on
  dnsvia status
  sudo dnsvia off";

#[derive(Debug, PartialEq)]
pub enum TestTarget {
    Current,
    Profile(ProfileName),
    Servers(DnsServers),
}

#[derive(Debug, PartialEq)]
pub enum Command {
    Help,
    Version,
    List {
        names_only: bool,
        json: bool,
    },
    Status {
        json: bool,
    },
    Doctor {
        json: bool,
    },
    Test(TestTarget),
    Completions(Shell),
    Man,
    Show(ProfileName),
    Add(ProfileName, DnsServers),
    Remove(ProfileName),
    On {
        name: Option<ProfileName>,
        dry_run: bool,
    },
    Set {
        servers: DnsServers,
        dry_run: bool,
    },
    Off {
        dry_run: bool,
        force: bool,
    },
    Install {
        dry_run: bool,
    },
    Uninstall {
        dry_run: bool,
        purge: bool,
        force: bool,
    },
}

impl Command {
    pub fn needs_root(&self) -> bool {
        match self {
            Self::Add(..) | Self::Remove(_) => true,
            Self::On { dry_run, .. }
            | Self::Set { dry_run, .. }
            | Self::Off { dry_run, .. }
            | Self::Install { dry_run }
            | Self::Uninstall { dry_run, .. } => !dry_run,
            _ => false,
        }
    }

    /// Commands that change profiles or system DNS take the lock.
    pub fn is_mutating(&self) -> bool {
        self.needs_root()
    }
}

pub fn parse(args: &[String]) -> Result<Command> {
    let (args, dry_run) = match args.split_last() {
        Some((last, rest)) if last == "--dry-run" => (rest, true),
        _ => (args, false),
    };
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let command = match words.as_slice() {
        [] | ["help" | "-h" | "--help"] => Command::Help,
        ["version" | "-V" | "--version"] => Command::Version,
        ["list"] => Command::List {
            names_only: false,
            json: false,
        },
        ["list", "--names"] => Command::List {
            names_only: true,
            json: false,
        },
        ["list", "--json"] => Command::List {
            names_only: false,
            json: true,
        },
        ["man"] => Command::Man,
        ["completions", shell] => match Shell::parse(shell) {
            Some(shell) => Command::Completions(shell),
            None => {
                return Err(AppError::usage(format!(
                    "unknown shell: {shell} (use bash, zsh, or fish)"
                )))
            }
        },
        ["status"] => Command::Status { json: false },
        ["status", "--json"] => Command::Status { json: true },
        ["doctor"] => Command::Doctor { json: false },
        ["doctor", "--json"] => Command::Doctor { json: true },
        ["test"] => Command::Test(TestTarget::Current),
        ["test", rest @ ..] => {
            if rest.iter().all(|w| w.parse::<std::net::IpAddr>().is_ok()) {
                Command::Test(TestTarget::Servers(DnsServers::parse(&args[1..])?))
            } else if rest.len() == 1 {
                Command::Test(TestTarget::Profile(ProfileName::parse(rest[0])?))
            } else {
                return Err(AppError::usage(
                    "usage: dnsvia test [profile | ip...]".to_string(),
                ));
            }
        }
        ["show", name] => Command::Show(ProfileName::parse(name)?),
        ["add", name, _, ..] => {
            Command::Add(ProfileName::parse(name)?, DnsServers::parse(&args[2..])?)
        }
        ["remove", name] => Command::Remove(ProfileName::parse(name)?),
        ["on"] => Command::On {
            name: None,
            dry_run,
        },
        ["on", name] => Command::On {
            name: Some(ProfileName::parse(name)?),
            dry_run,
        },
        ["set", _, ..] => Command::Set {
            servers: DnsServers::parse(&args[1..])?,
            dry_run,
        },
        ["off"] => Command::Off {
            dry_run,
            force: false,
        },
        ["off", "--force"] => Command::Off {
            dry_run,
            force: true,
        },
        ["install"] => Command::Install { dry_run },
        ["uninstall", flags @ ..] => {
            let mut purge = false;
            let mut force = false;
            for flag in flags {
                match *flag {
                    "--purge" => purge = true,
                    "--force" => force = true,
                    other => {
                        return Err(AppError::usage(format!(
                            "unknown uninstall option: {other} (use --purge and/or --force)"
                        )))
                    }
                }
            }
            Command::Uninstall {
                dry_run,
                purge,
                force,
            }
        }
        _ => {
            let hint = suggestion(args);
            return Err(AppError::usage(format!(
                "invalid command: {}{hint}\n\n{HELP}",
                args.join(" ")
            )));
        }
    };
    if dry_run
        && !matches!(
            command,
            Command::On { .. }
                | Command::Set { .. }
                | Command::Off { .. }
                | Command::Install { .. }
                | Command::Uninstall { .. }
        )
    {
        return Err(AppError::usage(
            "--dry-run only applies to on, set, off, install, and uninstall",
        ));
    }
    Ok(command)
}

/// A gentle "did you mean" for the mistakes people actually make,
/// like typing the script name as a command: `dnsvia uninstall.sh`.
fn suggestion(args: &[String]) -> String {
    const COMMANDS: &[&str] = &[
        "list",
        "status",
        "doctor",
        "show",
        "add",
        "remove",
        "on",
        "set",
        "off",
        "install",
        "uninstall",
        "help",
        "version",
    ];
    let Some(first) = args.first() else {
        return String::new();
    };
    if let Some(stem) = first.strip_suffix(".sh") {
        if COMMANDS.contains(&stem) {
            return format!("\n\nDid you mean 'sudo dnsvia {stem}' or './{first}'?");
        }
    }
    if let Some(close) = COMMANDS
        .iter()
        .find(|c| c.starts_with(first.as_str()) || first.starts_with(**c))
    {
        return format!("\n\nDid you mean 'dnsvia {close}'?");
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(line: &str) -> Result<Command> {
        parse(
            &line
                .split_whitespace()
                .map(String::from)
                .collect::<Vec<_>>(),
        )
    }

    #[test]
    fn parses_commands() {
        assert_eq!(cmd("status").unwrap(), Command::Status { json: false });
        assert_eq!(
            cmd("status --json").unwrap(),
            Command::Status { json: true }
        );
        assert_eq!(
            cmd("doctor --json").unwrap(),
            Command::Doctor { json: true }
        );
        assert_eq!(cmd("--version").unwrap(), Command::Version);
        assert!(matches!(
            cmd("on home --dry-run").unwrap(),
            Command::On {
                name: Some(_),
                dry_run: true
            }
        ));
        assert_eq!(
            cmd("on").unwrap(),
            Command::On {
                name: None,
                dry_run: false
            }
        );
        assert!(cmd("use home").is_err());
    }

    #[test]
    fn rejects_bad_input() {
        assert!(cmd("set nope").is_err());
        assert!(cmd("add ../x 1.1.1.1").is_err());
        assert!(cmd("add -x 1.1.1.1").is_err());
        assert!(cmd("on off").is_err());
        assert!(cmd("set 1.1.1.1 1.1.1.1").is_err());
        assert!(cmd("list --dry-run").is_err());
        assert_eq!(cmd("test").unwrap(), Command::Test(TestTarget::Current));
        assert!(matches!(
            cmd("test home").unwrap(),
            Command::Test(TestTarget::Profile(_))
        ));
        assert!(matches!(
            cmd("test 1.1.1.1").unwrap(),
            Command::Test(TestTarget::Servers(_))
        ));
        assert!(!cmd("test home").unwrap().needs_root());
        assert_eq!(
            cmd("list --names").unwrap(),
            Command::List {
                names_only: true,
                json: false
            }
        );
        assert_eq!(
            cmd("completions bash").unwrap(),
            Command::Completions(Shell::Bash)
        );
        assert!(cmd("completions powershell").is_err());
        assert_eq!(cmd("man").unwrap(), Command::Man);
        assert!(cmd("frobnicate").is_err());
        let err = cmd("uninstall.sh").unwrap_err().to_string();
        assert!(err.contains("sudo dnsvia uninstall"), "{err}");
    }

    #[test]
    fn only_changes_need_root() {
        assert!(!cmd("status").unwrap().needs_root());
        assert!(!cmd("doctor").unwrap().needs_root());
        assert!(!cmd("on home --dry-run").unwrap().needs_root());
        assert!(!cmd("on --dry-run").unwrap().needs_root());
        assert!(cmd("on home").unwrap().needs_root());
        assert!(cmd("on").unwrap().needs_root());
        assert!(cmd("off").unwrap().needs_root());
        assert!(cmd("add home 1.1.1.1").unwrap().needs_root());
        assert!(cmd("install").unwrap().needs_root());
        assert!(!cmd("install --dry-run").unwrap().needs_root());
        assert!(matches!(
            cmd("uninstall --purge").unwrap(),
            Command::Uninstall { purge: true, .. }
        ));
        assert!(cmd("uninstall --bogus").is_err());
    }
}
