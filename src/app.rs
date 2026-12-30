//! Application logic: what each command does, in order.
//!
//! The important invariant lives in `activate`: a change is only
//! reported as successful after reading the system state back and
//! seeing exactly the requested servers. Any failure after the
//! backend was touched triggers a rollback attempt, and both the
//! original failure and the rollback result are reported.

use crate::backend::{self, Backend};
use crate::cli::{Command, TestTarget};
use crate::domain::{format_nameservers, DnsServers, Nameserver, ProfileName};
use crate::error::{AppError, Result};
use crate::install;
use crate::lock;
use crate::profiles::{ProfileStore, Profiles};
use crate::state::{State, StateStore};
use crate::ui;
use std::net::IpAddr;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

pub fn run(command: Command) -> Result<()> {
    let store = ProfileStore::production();
    // Hold the lock for the whole mutating command. The guard is
    // released on drop, including on error paths.
    let _guard = if command.is_mutating() {
        Some(lock::acquire()?)
    } else {
        None
    };

    match command {
        Command::Help => {
            println!("{}", crate::cli::HELP);
            Ok(())
        }
        Command::Version => {
            println!("dnsvia {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Command::List { names_only, json } => list(&store, names_only, json),
        Command::Status { json } => status(&store, json),
        Command::Doctor { json } => doctor(&store, json),
        Command::Test(target) => test(&store, target),
        Command::Completions(shell) => {
            print!("{}", shell.script());
            Ok(())
        }
        Command::Man => {
            print!("{}", crate::completions::MAN_PAGE);
            Ok(())
        }
        Command::Show(name) => show(&store, &name),
        Command::Add(name, servers) => add(&store, name, servers),
        Command::Remove(name) => remove(&store, &name),
        Command::On { name, dry_run } => {
            let profiles = store.load()?;
            let (name, servers) = resolve_profile(&profiles, name.as_ref())?;
            activate_or_preview(&servers, Some(&name), dry_run)
        }
        Command::Set { servers, dry_run } => activate_or_preview(&servers, None, dry_run),
        Command::Off { dry_run, force } => off(dry_run, force),
        Command::Install { dry_run } => {
            if dry_run {
                install::preview_install();
                Ok(())
            } else {
                install::install_self()
            }
        }
        Command::Uninstall {
            dry_run,
            purge,
            force,
        } => uninstall(dry_run, purge, force),
    }
}

// ---------------------------------------------------------------------
// Activation with verification and rollback
// ---------------------------------------------------------------------

/// Which profile `dnsvia on` activates. With a name, that profile.
/// Without one, the only saved profile; with several, nothing is
/// activated and the names are listed so the user can choose.
fn resolve_profile(
    profiles: &Profiles,
    name: Option<&ProfileName>,
) -> Result<(ProfileName, DnsServers)> {
    if let Some(name) = name {
        let servers = profiles.get(name).cloned().ok_or_else(|| {
            AppError::runtime(format!("no such profile: {name} (see 'dnsvia list')"))
        })?;
        return Ok((name.clone(), servers));
    }
    match profiles.len() {
        0 => Err(AppError::runtime(
            "no profiles saved yet; save one first, for example: \
             sudo dnsvia add home 1.1.1.1 1.0.0.1",
        )),
        1 => {
            let (name, servers) = profiles.iter().next().expect("one profile");
            Ok((name.clone(), servers.clone()))
        }
        _ => {
            let names: Vec<&str> = profiles.keys().map(ProfileName::as_str).collect();
            Err(AppError::runtime(format!(
                "which profile? saved profiles: {}\n  run: sudo dnsvia on <name>",
                names.join(", ")
            )))
        }
    }
}

fn activate_or_preview(
    servers: &DnsServers,
    profile: Option<&ProfileName>,
    dry_run: bool,
) -> Result<()> {
    let backend = backend::detect()?;
    if dry_run {
        ui::heading("dnsvia dry-run — nothing will be changed");
        ui::field("backend", backend.name());
        ui::field("scope", &backend.scope());
        ui::field(
            "before",
            &format_nameservers(&backend.current().unwrap_or_default()),
        );
        ui::field("target", &servers.to_string());
        if let Some(name) = profile {
            ui::field("profile", name.as_str());
        }
        ui::field("lasts", backend.persistence());
        for line in backend.plan_apply(servers) {
            ui::step(&line);
        }
        ui::ok("dry-run only; re-run with sudo and without --dry-run to apply");
        return Ok(());
    }
    activate(
        backend.as_ref(),
        &StateStore::production(),
        servers,
        profile,
    )
}

fn activate(
    backend: &dyn Backend,
    store: &StateStore,
    servers: &DnsServers,
    profile: Option<&ProfileName>,
) -> Result<()> {
    match profile {
        Some(name) => ui::heading(&format!("dnsvia on {name}")),
        None => ui::heading("dnsvia set"),
    }
    for warning in servers.warnings() {
        ui::warn(&warning);
    }
    ui::field("backend", backend.name());
    ui::field("scope", &backend.scope());
    let before = backend.current()?;
    ui::field("before", &format_nameservers(&before));
    if let Some(name) = profile {
        ui::field("profile", name.as_str());
    }
    ui::field("target", &servers.to_string());

    // Snapshot: switching profiles keeps the original system DNS as
    // "previous", so off returns there, not to the last profile.
    let previous = match store.load()? {
        Some(old) if old.backend == backend.name() && old.target == backend.target() => {
            old.previous
        }
        Some(old) => {
            ui::warn(&format!(
                "previous dnsvia setting was on {} ({}); it may remain until \
                 reconnect or reboot",
                old.backend, old.target
            ));
            before.clone()
        }
        None => before.clone(),
    };

    // Apply even if the servers already match: the same addresses
    // could be there by DHCP without dnsvia's exclusivity/routing.
    if let Err(e) = backend.apply(servers) {
        return Err(rollback(backend, &format!("apply failed: {e}")));
    }

    match backend.current() {
        Ok(now) if nameservers_match_ips(&now, servers.as_slice()) => {
            ui::field("after", &format_nameservers(&now));
            ui::field("verified", "system reports the requested servers");
            let state = State::new(
                backend.name(),
                &backend.target(),
                profile,
                &servers.to_nameservers(),
                previous,
            );
            if let Err(e) = store.save(&state) {
                return Err(rollback(
                    backend,
                    &format!("could not record runtime state: {e}"),
                ));
            }
            ui::field("state", "recorded in /run/dnsvia/state (cleared on reboot)");
            ui::field("lasts", backend.persistence());
            match profile {
                Some(name) => ui::ok(&format!("DNS is now '{name}', verified")),
                None => ui::ok("DNS changed, verified"),
            }
            Ok(())
        }
        Ok(now) => Err(rollback(
            backend,
            &format!(
                "verification failed: system reports {} instead of {}",
                format_nameservers(&now),
                servers
            ),
        )),
        Err(e) => Err(rollback(
            backend,
            &format!("could not verify the change: {e}"),
        )),
    }
}

/// Same observed servers, any order and with duplicates counted:
/// some backends group by address family, and `fe80::1%eth0` is not
/// the same server as `fe80::1%wlan0`.
fn same_servers(a: &[Nameserver], b: &[Nameserver]) -> bool {
    a.len() == b.len()
        && a.iter().all(|server| {
            a.iter().filter(|x| *x == server).count() == b.iter().filter(|x| *x == server).count()
        })
}

/// Do the observed servers equal a profile's plain IPs? A scoped
/// system server never matches a plain profile address.
fn nameservers_match_ips(now: &[Nameserver], ips: &[IpAddr]) -> bool {
    same_servers(
        now,
        &ips.iter()
            .copied()
            .map(Nameserver::from)
            .collect::<Vec<_>>(),
    )
}

/// Undo our change after a failure, and say plainly whether the undo
/// worked. Never mask the original error.
fn rollback(backend: &dyn Backend, reason: &str) -> AppError {
    match backend.reset() {
        Ok(()) => AppError::runtime(format!(
            "{reason}. dnsvia's setting was removed; system DNS is back in charge"
        )),
        Err(reset_error) => AppError::runtime(format!(
            "{reason}. Rollback also failed: {reset_error}. \
             Check 'dnsvia status' and run 'sudo dnsvia off'"
        )),
    }
}

fn off(dry_run: bool, force: bool) -> Result<()> {
    let backend = backend::detect()?;
    let store = StateStore::production();
    let state = store.load()?;
    if dry_run {
        ui::heading("dnsvia dry-run — nothing will be changed");
        ui::field("backend", backend.name());
        ui::field("scope", &backend.scope());
        ui::field(
            "before",
            &format_nameservers(&backend.current().unwrap_or_default()),
        );
        match &state {
            Some(state) => ui::field("dnsvia", &describe_state(state)),
            None => ui::field("dnsvia", "not active (no recorded state)"),
        }
        if let Some(warning) = backend.reset_warning() {
            ui::warn(warning);
        }
        for line in backend.plan_reset() {
            ui::step(&line);
        }
        ui::ok("dry-run only; re-run with sudo and without --dry-run to apply");
        return Ok(());
    }

    ui::heading("dnsvia off");
    ui::field("backend", backend.name());
    ui::field("scope", &backend.scope());
    let before = backend.current()?;
    ui::field("before", &format_nameservers(&before));

    if let Some(state) = &state {
        if state.backend != backend.name() || state.target != backend.target() {
            if force {
                store.clear()?;
                ui::warn(&format!(
                    "recorded setting was on {} ({}), not the current {} ({}); \
                     state cleared, but that setting may remain until \
                     reconnect or reboot",
                    state.backend,
                    state.target,
                    backend.name(),
                    backend.target()
                ));
                return Ok(());
            }
            return Err(AppError::runtime(format!(
                "recorded dnsvia setting is on {} ({}), but the current \
                 backend is {} ({}). Reconnect that link, reboot (runtime \
                 settings clear), or run 'sudo dnsvia off --force' to \
                 clear the record",
                state.backend,
                state.target,
                backend.name(),
                backend.target()
            )));
        }
        if !same_servers(&before, &state.servers) && !force {
            return Err(AppError::runtime(format!(
                "DNS changed outside dnsvia since activation (recorded {}, \
                 now {}); not overwriting it. Run 'sudo dnsvia off --force' \
                 to reset anyway",
                format_nameservers(&state.servers),
                format_nameservers(&before)
            )));
        }
    } else {
        ui::field("dnsvia", "no recorded state; resetting the backend anyway");
    }

    if let Some(warning) = backend.reset_warning() {
        ui::warn(warning);
    }
    backend.reset()?;
    let after = backend.current()?;
    ui::field("after", &format_nameservers(&after));
    if let Some(state) = &state {
        if !state.previous.is_empty() && !same_servers(&after, &state.previous) {
            ui::warn(&format!(
                "system returned {} instead of the pre-dnsvia {}; DHCP may \
                 have changed it in the meantime",
                format_nameservers(&after),
                format_nameservers(&state.previous)
            ));
        }
    }
    store.clear()?;
    ui::ok("system DNS is back in charge");
    Ok(())
}

fn describe_state(state: &State) -> String {
    let what = match &state.profile {
        Some(name) => format!("active profile '{name}'"),
        None => "active (unsaved servers)".to_string(),
    };
    format!(
        "{what} on {} ({}) since {}",
        state.backend,
        state.target,
        age(state.applied_at)
    )
}

fn age(applied_at: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let secs = now.saturating_sub(applied_at);
    if secs < 90 {
        "just now".to_string()
    } else if secs < 5400 {
        format!("{} min ago", secs / 60)
    } else if secs < 172_800 {
        format!("{} h ago", secs / 3600)
    } else {
        format!("{} days ago", secs / 86_400)
    }
}

fn uninstall(dry_run: bool, purge: bool, force: bool) -> Result<()> {
    if dry_run {
        ui::heading("dnsvia uninstall — dry-run, nothing will be changed");
        match StateStore::production().load()? {
            Some(_) => ui::field("first", "return to system DNS (dnsvia off)"),
            None => ui::field("dns", "dnsvia not active; nothing to undo"),
        }
        ui::field("remove", install::INSTALL_PATH);
        ui::field(
            "profiles",
            if purge {
                "/etc/dnsvia (deleted, --purge)"
            } else {
                "/etc/dnsvia (kept; use --purge to delete)"
            },
        );
        ui::ok("dry-run only; run with sudo and without --dry-run to uninstall");
        return Ok(());
    }

    ui::heading("dnsvia uninstall");
    // Never remove the tool while its DNS setting is still active,
    // unless the user explicitly forces it. With no recorded state,
    // dnsvia never activated (or reboot cleared it): nothing to undo.
    let state = StateStore::production().load()?;
    if state.is_none() {
        ui::field("dns", "dnsvia not active; nothing to undo");
    } else if let Err(e) = off(false, false) {
        if force {
            ui::warn(&format!("could not return to system DNS: {e}"));
            ui::warn(
                "continuing because --force was given; rebooting also clears runtime DNS settings",
            );
            let _ = StateStore::production().clear();
        } else {
            return Err(AppError::runtime(format!(
                "uninstall stopped: could not return to system DNS ({e}). \
                 If you never activated dnsvia, nothing was changed and \
                 you can safely re-run with --force"
            )));
        }
    }
    if install::remove_installed()? {
        ui::field("removed", install::INSTALL_PATH);
    } else {
        ui::field("removed", "nothing (binary was not installed)");
    }
    if purge {
        if install::purge_profiles()? {
            ui::field("profiles", "/etc/dnsvia deleted");
        } else {
            ui::field("profiles", "none to delete");
        }
    } else {
        ui::field(
            "profiles",
            "kept in /etc/dnsvia (delete later with: sudo rm -r /etc/dnsvia)",
        );
    }
    ui::ok("dnsvia uninstalled");
    Ok(())
}

/// Preflight: ask each candidate server one real question before
/// activating it. Read-only, no root, changes nothing.
fn test(store: &ProfileStore, target: TestTarget) -> Result<()> {
    let (label, servers): (String, Vec<Nameserver>) = match target {
        TestTarget::Current => {
            let servers = current_servers()
                .or_else(|| backend::resolv_conf_info().servers.ok())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| AppError::runtime("no current DNS servers to test"))?;
            ("current system DNS".to_string(), servers)
        }
        TestTarget::Profile(name) => {
            let profiles = store.load()?;
            let servers = profiles.get(&name).cloned().ok_or_else(|| {
                AppError::runtime(format!("no such profile: {name} (see 'dnsvia list')"))
            })?;
            (format!("profile '{name}'"), servers.to_nameservers())
        }
        TestTarget::Servers(servers) => ("given servers".to_string(), servers.to_nameservers()),
    };

    ui::heading(&format!("dnsvia test — {label}"));
    ui::note("query: example.com A, 2 s timeout per server");
    ui::blank();
    let width = servers
        .iter()
        .map(|server| server.to_string().len())
        .max()
        .unwrap_or(0);
    let mut healthy = 0usize;
    for server in &servers {
        match crate::probe::query(server, "example.com", std::time::Duration::from_secs(2)) {
            Ok(result) if result.is_healthy() => {
                healthy += 1;
                println!(
                    "  {} {:<width$}  {}  {}",
                    ui::ok_mark(),
                    server.to_string(),
                    ui::dim(&ui::latency_bar(result.latency.as_millis())),
                    ui::dim(&format!(
                        "{} ms, {} answer(s)",
                        result.latency.as_millis(),
                        result.answers
                    ))
                );
            }
            Ok(result) => {
                println!(
                    "  {} {:<width$}  {}",
                    ui::warn_mark(),
                    server.to_string(),
                    ui::dim(&format!(
                        "answered {} with {}",
                        crate::probe::rcode_name(result.rcode),
                        result.describe()
                    ))
                );
            }
            Err(e) => {
                println!(
                    "  {} {:<width$}  {}",
                    ui::warn_mark(),
                    server.to_string(),
                    ui::dim(&e)
                );
            }
        }
    }
    ui::blank();
    if healthy == 0 {
        return Err(AppError::runtime(format!(
            "no healthy DNS server in {label}; activating it would break name resolution"
        )));
    }
    if healthy < servers.len() {
        ui::warn(&format!(
            "{healthy}/{} servers healthy; the unhealthy ones may cause delays",
            servers.len()
        ));
    }
    ui::ok(&format!("{healthy}/{} servers healthy", servers.len()));
    Ok(())
}

// ---------------------------------------------------------------------
// Read-only reporting
// ---------------------------------------------------------------------

/// Servers in effect, if a backend can be detected. Best-effort for
/// list/show, where a broken backend should not hide the profiles.
fn current_servers() -> Option<Vec<Nameserver>> {
    backend::detect().ok()?.current().ok()
}

fn matching_profiles<'a>(profiles: &'a Profiles, now: &[Nameserver]) -> Vec<&'a ProfileName> {
    profiles
        .iter()
        .filter(|(_, servers)| nameservers_match_ips(now, servers.as_slice()))
        .map(|(name, _)| name)
        .collect()
}

fn list(store: &ProfileStore, names_only: bool, json: bool) -> Result<()> {
    let profiles = store.load()?;
    if names_only {
        for name in profiles.keys() {
            println!("{}", name.as_str());
        }
        return Ok(());
    }
    if json {
        let now = current_servers();
        let active_profile = StateStore::production()
            .load()
            .ok()
            .flatten()
            .and_then(|state| state.profile);
        let items: Vec<String> = profiles
            .iter()
            .map(|(name, servers)| {
                let active = active_profile.as_ref() == Some(name)
                    || (active_profile.is_none()
                        && now
                            .as_ref()
                            .is_some_and(|now| nameservers_match_ips(now, servers.as_slice())));
                format!(
                    "{{\"name\": {}, \"servers\": {}, \"active\": {}}}",
                    crate::json::string(name.as_str()),
                    crate::json::ip_servers(servers.as_slice()),
                    active
                )
            })
            .collect();
        println!("[{}]", items.join(", "));
        return Ok(());
    }
    if profiles.is_empty() {
        ui::heading("dnsvia profiles");
        ui::note("no profiles yet");
        ui::blank();
        ui::note("create one with:  sudo dnsvia add home 1.1.1.1 1.0.0.1");
        return Ok(());
    }
    ui::heading("dnsvia profiles");
    let now = current_servers();
    let active_profile = StateStore::production()
        .load()
        .ok()
        .flatten()
        .and_then(|state| state.profile);
    let width = profiles
        .keys()
        .map(|name| name.as_str().len())
        .max()
        .unwrap_or(0);
    for (name, servers) in &profiles {
        let active = active_profile.as_ref() == Some(name)
            || (active_profile.is_none()
                && now
                    .as_ref()
                    .is_some_and(|now| nameservers_match_ips(now, servers.as_slice())));
        if active {
            println!(
                "  {} {:<width$}  {}  {}",
                ui::active_dot(),
                ui::bold(name.as_str()),
                servers,
                ui::dim("active")
            );
        } else {
            println!(
                "  {} {:<width$}  {}",
                ui::inactive_dot(),
                name.as_str(),
                ui::dim(&servers.to_string())
            );
        }
    }
    if now.is_some() {
        ui::blank();
        ui::note("● = profile in effect now");
    }
    Ok(())
}

fn show(store: &ProfileStore, name: &ProfileName) -> Result<()> {
    let profiles = store.load()?;
    let servers = profiles
        .get(name)
        .ok_or_else(|| AppError::runtime(format!("no such profile: {name}")))?;
    ui::heading(&format!("dnsvia profile — {name}"));
    ui::field("servers", &servers.to_string());
    ui::field("file", &store.path().display().to_string());
    if let Some(now) = current_servers() {
        ui::field_strong(
            "in effect",
            if nameservers_match_ips(&now, servers.as_slice()) {
                "yes"
            } else {
                "no"
            },
        );
    }
    for warning in servers.warnings() {
        ui::warn(&warning);
    }
    Ok(())
}

fn status(store: &ProfileStore, json: bool) -> Result<()> {
    if json {
        return status_json(store);
    }
    ui::heading("dnsvia status");
    let resolv_conf = backend::resolv_conf_info();

    match backend::detect() {
        Ok(backend) => {
            let now = backend.current()?;
            let profiles = store.load()?;
            let matched = matching_profiles(&profiles, &now);
            match StateStore::production().load()? {
                Some(state) => {
                    ui::field_strong("dnsvia", &describe_state(&state));
                    ui::field_strong("servers", &format_nameservers(&now));
                    if !same_servers(&now, &state.servers) {
                        ui::warn(
                            "current servers differ from the recorded dnsvia \
                             setting; something changed DNS outside dnsvia",
                        );
                    }
                    ui::field("before dnsvia", &format_nameservers(&state.previous));
                    ui::field("lasts", backend.persistence());
                }
                None => {
                    ui::field_strong("dnsvia", "not active — system DNS is in charge");
                    ui::field_strong("servers", &format_nameservers(&now));
                }
            }
            if !matched.is_empty() {
                ui::field(
                    "matches",
                    &matched
                        .iter()
                        .map(|n| n.as_str())
                        .collect::<Vec<_>>()
                        .join(", "),
                );
            }
            ui::section("system");
            ui::field("backend", backend.name());
            ui::field("scope", &backend.scope());
            ui::field("managed by", resolv_conf.manager);
            ui::field("resolv.conf", &resolv_conf.description);
            Ok(())
        }
        Err(e) => {
            // Status is a diagnostic: show what we can, then explain.
            match &resolv_conf.servers {
                Ok(servers) => ui::field_strong("servers", &format_nameservers(servers)),
                Err(err) => ui::field("servers", &format!("unreadable: {err}")),
            }
            ui::field("managed by", resolv_conf.manager);
            ui::field("resolv.conf", &resolv_conf.description);
            ui::blank();
            ui::warn(&e.to_string());
            Ok(())
        }
    }
}

fn state_json(state: &Option<State>) -> String {
    match state {
        Some(state) => format!(
            "{{\"active\": true, \"profile\": {}, \"backend\": {}, \"target\": {}, \
              \"servers\": {}, \"previous\": {}, \"applied_at\": {}}}",
            crate::json::opt_string(state.profile.as_ref().map(ProfileName::as_str)),
            crate::json::string(&state.backend),
            crate::json::string(&state.target),
            crate::json::servers(&state.servers),
            crate::json::servers(&state.previous),
            state.applied_at
        ),
        None => "{\"active\": false}".to_string(),
    }
}

fn status_json(store: &ProfileStore) -> Result<()> {
    let resolv_conf = backend::resolv_conf_info();
    let state = StateStore::production().load()?;
    let profiles = store.load()?;
    let (backend_name, scope, servers, lasts, error) = match backend::detect() {
        Ok(backend) => {
            let servers = backend.current().unwrap_or_default();
            (
                Some(backend.name().to_string()),
                Some(backend.scope()),
                servers,
                Some(backend.persistence().to_string()),
                None,
            )
        }
        Err(e) => (
            None,
            None,
            resolv_conf.servers.as_ref().cloned().unwrap_or_default(),
            None,
            Some(e.to_string()),
        ),
    };
    let matched: Vec<String> = matching_profiles(&profiles, &servers)
        .iter()
        .map(|n| n.as_str().to_string())
        .collect();
    println!(
        "{{\"backend\": {}, \"scope\": {}, \"servers\": {}, \
          \"matches_profile\": {}, \"dnsvia\": {}, \"lasts\": {}, \
          \"resolv_conf\": {{\"description\": {}, \"manager\": {}}}, \
          \"error\": {}}}",
        crate::json::opt_string(backend_name.as_deref()),
        crate::json::opt_string(scope.as_deref()),
        crate::json::servers(&servers),
        crate::json::strings(&matched),
        state_json(&state),
        crate::json::opt_string(lasts.as_deref()),
        crate::json::string(&resolv_conf.description),
        crate::json::string(resolv_conf.manager),
        crate::json::opt_string(error.as_deref())
    );
    Ok(())
}

fn doctor_json(store: &ProfileStore) -> Result<()> {
    let resolv_conf = backend::resolv_conf_info();
    let state = StateStore::production().load()?;
    let (backend_name, scope, lasts, error) = match backend::detect() {
        Ok(backend) => (
            Some(backend.name().to_string()),
            Some(backend.scope()),
            Some(backend.persistence().to_string()),
            None,
        ),
        Err(e) => (None, None, None, Some(e.to_string())),
    };
    println!(
        "{{\"os\": {}, \"arch\": {}, \
          \"resolv_conf\": {{\"description\": {}, \"manager\": {}, \"servers\": {}}}, \
          \"services\": {{\"systemd_resolved\": {}, \"network_manager\": {}}}, \
          \"tools\": {{\"resolvconf\": {}, \"resolvectl\": {}, \"nmcli\": {}, \"nm_dns_mode\": {}}}, \
          \"default_link\": {}, \"backend\": {}, \"scope\": {}, \"lasts\": {}, \
          \"dnsvia\": {}, \"profiles_file\": {}, \"error\": {}}}",
        crate::json::string(&backend::os_name()),
        crate::json::string(std::env::consts::ARCH),
        crate::json::string(&resolv_conf.description),
        crate::json::string(resolv_conf.manager),
        crate::json::servers(resolv_conf.servers.as_ref().map_or(&[][..], Vec::as_slice)),
        crate::json::string(&backend::service_state("systemd-resolved")),
        crate::json::string(&backend::service_state("NetworkManager")),
        crate::json::string(&backend::binary_version("resolvconf", "--version")),
        crate::json::string(&backend::binary_version("resolvectl", "--version")),
        crate::json::string(&backend::binary_version("nmcli", "--version")),
        crate::json::string(&backend::nm_dns_mode()),
        crate::json::opt_string(backend::default_link().ok().as_deref()),
        crate::json::opt_string(backend_name.as_deref()),
        crate::json::opt_string(scope.as_deref()),
        crate::json::opt_string(lasts.as_deref()),
        state_json(&state),
        crate::json::string(&store.path().display().to_string()),
        crate::json::opt_string(error.as_deref())
    );
    Ok(())
}

fn doctor(store: &ProfileStore, json: bool) -> Result<()> {
    if json {
        return doctor_json(store);
    }
    ui::heading("dnsvia doctor — read-only, nothing is changed");
    ui::section("system");
    ui::field(
        "os",
        &format!(
            "{} ({}/{})",
            backend::os_name(),
            std::env::consts::OS,
            std::env::consts::ARCH
        ),
    );
    let resolv_conf = backend::resolv_conf_info();
    ui::field("resolv.conf", &resolv_conf.description);
    ui::field("managed by", resolv_conf.manager);
    match &resolv_conf.servers {
        Ok(servers) => ui::field("file servers", &format_nameservers(servers)),
        Err(e) => ui::field("file servers", &format!("unreadable: {e}")),
    }
    ui::field(
        "resolved",
        &format!(
            "systemd-resolved: {}",
            backend::service_state("systemd-resolved")
        ),
    );
    ui::field(
        "network",
        &format!(
            "NetworkManager: {}",
            backend::service_state("NetworkManager")
        ),
    );
    ui::field(
        "resolvconf",
        &backend::binary_version("resolvconf", "--version"),
    );
    ui::field(
        "resolvectl",
        &backend::binary_version("resolvectl", "--version"),
    );
    ui::field("nmcli", &backend::binary_version("nmcli", "--version"));
    ui::field("nm dns mode", &backend::nm_dns_mode());
    match backend::default_link() {
        Ok(link) => ui::field("default link", &link),
        Err(e) => ui::field("default link", &format!("none ({e})")),
    }

    ui::section("dns manager");
    match backend::detect() {
        Ok(backend) => {
            ui::field_strong("backend", backend.name());
            ui::field("scope", &backend.scope());
            ui::field("lasts", backend.persistence());
            if backend.name() == "openresolv"
                && backend::service_state("NetworkManager") == "active"
            {
                ui::warn(
                    "NetworkManager is active: if it is configured to write \
                     /etc/resolv.conf itself (dns=default), it can overwrite \
                     openresolv's result on reconnect. If dnsvia's change \
                     does not stick, that setting is the first place to look",
                );
            }
            ui::ok("a supported backend was detected");
        }
        Err(e) => {
            ui::warn(&e.to_string());
            ui::field(
                "next step",
                "install/enable openresolv or systemd-resolved, or add a \
                 backend for the manager shown above; dnsvia will not \
                 edit /etc/resolv.conf behind a manager's back",
            );
        }
    }

    // The complete on-disk footprint, so there are no surprises.
    ui::section("dnsvia files");
    ui::field(
        "binary",
        &std::env::current_exe()
            .map(|p| describe_path(&p))
            .unwrap_or_else(|_| "unknown".to_string()),
    );
    ui::field("profiles", &describe_path(store.path()));
    ui::field(
        "runtime",
        &format!(
            "{} (lock) and {} (state); both cleared on reboot",
            lock::LOCK_PATH,
            crate::state::STATE_PATH
        ),
    );
    match StateStore::production().load() {
        Ok(Some(state)) => ui::field("dnsvia", &describe_state(&state)),
        Ok(None) => ui::field("dnsvia", "not active"),
        Err(e) => ui::warn(&e.to_string()),
    }
    ui::field(
        "user config",
        "~/.config/dnsvia/config.toml (reserved for display preferences; not created yet, never read by root)",
    );
    Ok(())
}

fn describe_path(path: &Path) -> String {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => format!(
            "{} (uid {}, mode {:o}{})",
            path.display(),
            meta.uid(),
            meta.mode() & 0o777,
            if meta.file_type().is_symlink() {
                ", symlink"
            } else {
                ""
            }
        ),
        Err(_) => format!("{} (not created yet)", path.display()),
    }
}

// ---------------------------------------------------------------------
// Profile editing
// ---------------------------------------------------------------------

fn add(store: &ProfileStore, name: ProfileName, servers: DnsServers) -> Result<()> {
    for warning in servers.warnings() {
        ui::warn(&warning);
    }
    let mut profiles = store.load()?;
    match profiles.get(&name) {
        Some(old) if *old == servers => {
            ui::ok(&format!("profile '{name}' already saved: {servers}"));
            return Ok(());
        }
        Some(old) => ui::field("previous", &old.to_string()),
        None => {}
    }
    profiles.insert(name.clone(), servers.clone());
    store.save(&profiles)?;
    ui::ok(&format!("saved '{name}': {servers}"));
    ui::field("file", &store.path().display().to_string());
    ui::field("activate", &format!("sudo dnsvia on {name}"));
    Ok(())
}

fn remove(store: &ProfileStore, name: &ProfileName) -> Result<()> {
    if let Some(state) = StateStore::production().load()? {
        if state.profile.as_ref() == Some(name) {
            return Err(AppError::runtime(format!(
                "profile '{name}' is active; run 'sudo dnsvia off' first, then remove it"
            )));
        }
    }
    let mut profiles = store.load()?;
    let removed = profiles
        .remove(name)
        .ok_or_else(|| AppError::runtime(format!("no such profile: {name}")))?;
    let was_active =
        current_servers().is_some_and(|now| nameservers_match_ips(&now, removed.as_slice()));
    store.save(&profiles)?;
    ui::ok(&format!("removed '{name}': {removed}"));
    if was_active {
        ui::warn(
            "those servers are still in effect; run 'sudo dnsvia off' to return to system DNS",
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// A fake backend that records calls and can be told to fail.
    struct Fake {
        state: RefCell<Vec<Nameserver>>,
        fail_apply: bool,
        apply_sets: Option<Vec<Nameserver>>,
        resets: RefCell<u32>,
    }

    impl Fake {
        fn new() -> Self {
            Self {
                state: RefCell::new(vec![Nameserver::parse("9.9.9.9").unwrap()]),
                fail_apply: false,
                apply_sets: None,
                resets: RefCell::new(0),
            }
        }
    }

    impl Backend for Fake {
        fn name(&self) -> &'static str {
            "fake"
        }
        fn scope(&self) -> String {
            "test".to_string()
        }
        fn persistence(&self) -> &'static str {
            "test"
        }
        fn current(&self) -> Result<Vec<Nameserver>> {
            Ok(self.state.borrow().clone())
        }
        fn apply(&self, servers: &DnsServers) -> Result<()> {
            // Simulate a partial apply: state changes, then failure.
            *self.state.borrow_mut() = self
                .apply_sets
                .clone()
                .unwrap_or_else(|| servers.to_nameservers());
            if self.fail_apply {
                Err(AppError::runtime("boom"))
            } else {
                Ok(())
            }
        }
        fn reset(&self) -> Result<()> {
            *self.resets.borrow_mut() += 1;
            *self.state.borrow_mut() = vec![Nameserver::parse("9.9.9.9").unwrap()];
            Ok(())
        }
        fn plan_apply(&self, _servers: &DnsServers) -> Vec<String> {
            vec!["fake apply".to_string()]
        }
        fn plan_reset(&self) -> Vec<String> {
            vec!["fake reset".to_string()]
        }
    }

    fn temp_store(tag: &str) -> StateStore {
        let dir =
            std::env::temp_dir().join(format!("dnsvia-activate-test-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        StateStore::in_dir(dir)
    }

    fn servers() -> DnsServers {
        DnsServers::parse(&["1.1.1.1".to_string()]).unwrap()
    }

    #[test]
    fn on_without_name_picks_the_only_profile() {
        let mut profiles = Profiles::new();
        assert!(resolve_profile(&profiles, None).is_err());
        let home = ProfileName::parse("home").unwrap();
        profiles.insert(home.clone(), servers());
        let (name, _) = resolve_profile(&profiles, None).unwrap();
        assert_eq!(name, home);
        profiles.insert(ProfileName::parse("work").unwrap(), servers());
        let err = resolve_profile(&profiles, None).unwrap_err().to_string();
        assert!(err.contains("home") && err.contains("work"), "{err}");
        let (name, _) = resolve_profile(&profiles, Some(&home)).unwrap();
        assert_eq!(name, home);
    }

    #[test]
    fn successful_activation_is_verified() {
        let fake = Fake::new();
        activate(&fake, &temp_store("verified"), &servers(), None).unwrap();
        assert_eq!(*fake.resets.borrow(), 0);
    }

    #[test]
    fn activation_snapshots_scoped_system_servers() {
        // The real-machine case: before dnsvia, the system reports a
        // scoped link-local server. Activation must succeed and the
        // recorded snapshot must keep the zone for the `off` check.
        let fake = Fake::new();
        *fake.state.borrow_mut() = vec![
            Nameserver::parse("192.168.1.1").unwrap(),
            Nameserver::parse("fe80::1%enp12s0").unwrap(),
            Nameserver::parse("fe80::1%wlp0s20f3").unwrap(),
        ];
        let store = temp_store("scoped-snapshot");
        activate(&fake, &store, &servers(), None).unwrap();
        let state = store.load().unwrap().unwrap();
        assert_eq!(state.previous.len(), 3);
        assert_eq!(state.previous[1].to_string(), "fe80::1%enp12s0");
        assert_eq!(state.previous[2].to_string(), "fe80::1%wlp0s20f3");
    }

    #[test]
    fn partial_apply_failure_rolls_back() {
        let mut fake = Fake::new();
        fake.fail_apply = true;
        let err = activate(&fake, &temp_store("apply-fails"), &servers(), None).unwrap_err();
        assert!(err.to_string().contains("apply failed"));
        assert_eq!(*fake.resets.borrow(), 1);
    }

    #[test]
    fn verification_mismatch_rolls_back() {
        let mut fake = Fake::new();
        fake.apply_sets = Some(vec![Nameserver::parse("8.8.8.8").unwrap()]);
        let err = activate(&fake, &temp_store("verify-fails"), &servers(), None).unwrap_err();
        assert!(err.to_string().contains("verification failed"));
        assert_eq!(*fake.resets.borrow(), 1);
    }
}
