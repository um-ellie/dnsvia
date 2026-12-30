//! dnsvia: switch this machine's DNS to your own saved profiles.
//!
//! Design in one paragraph: parse the command line into a typed
//! `Command`, validate names and servers into domain types, detect
//! which system component owns DNS (openresolv or systemd-resolved),
//! change DNS only through that owner's own interface, read the
//! result back to verify, and roll back on any failure. No shell,
//! no dependencies, no direct edits to /etc/resolv.conf.

#![forbid(unsafe_code)]

mod app;
mod backend;
mod cli;
mod completions;
mod domain;
mod error;
mod install;
mod json;
mod lock;
mod probe;
mod profiles;
mod state;
mod ui;

use error::{AppError, Result};
use std::process::ExitCode;

/// Effective uid from /proc/self/status ("Uid: real effective ...").
/// Effective, not real: that is what decides whether we may write to
/// /etc and talk to the system DNS manager.
fn effective_uid() -> Option<u32> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|l| l.starts_with("Uid:"))?;
    line.split_whitespace().nth(2)?.parse().ok()
}

fn run() -> Result<()> {
    // args_os, not args: std::env::args panics on non-UTF-8 input.
    let mut args = Vec::new();
    for arg in std::env::args_os().skip(1) {
        args.push(
            arg.into_string()
                .map_err(|_| AppError::usage("arguments must be valid UTF-8"))?,
        );
    }
    let command = cli::parse(&args)?;
    if command.needs_root() && effective_uid() != Some(0) {
        let quoted = args
            .iter()
            .map(|a| backend::shell_quote(a))
            .collect::<Vec<_>>()
            .join(" ");
        return Err(AppError::permission(format!(
            "this command changes the system; run it with sudo:\n  sudo dnsvia {quoted}"
        )));
    }
    app::run(command)
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            ui::error(&e.to_string());
            ExitCode::from(e.exit_code())
        }
    }
}
