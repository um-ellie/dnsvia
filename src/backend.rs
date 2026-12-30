//! DNS backends: the only module that talks to the operating system.
//!
//! To support a new system, implement `Backend` and add it to
//! `detect`. A backend must declare its scope (global or per-link)
//! and how long a change lasts, because those differ a lot between
//! openresolv and systemd-resolved and the user deserves to know.
//!
//! Safety rules for every backend:
//! - never a shell, always an argument array;
//! - binaries only from fixed system directories, root-owned and
//!   not writable by anyone else (never through `$PATH`);
//! - the caller's environment is not passed to privileged tools;
//! - every external command has a timeout.

use crate::domain::{join_servers, DnsServers, Nameserver};
use crate::error::{AppError, Result};
use crate::ui;
use std::io::{Read, Write};
use std::net::IpAddr;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use std::{fs, thread};

const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);

pub trait Backend {
    fn name(&self) -> &'static str;
    /// Stable identity of what the change applies to, recorded in
    /// runtime state: "global" or a link name.
    fn target(&self) -> String {
        "global".to_string()
    }
    /// What the change applies to, e.g. "global (exclusive)" or
    /// "link eth0 only".
    fn scope(&self) -> String;
    /// How long the change lasts and what ends it.
    fn persistence(&self) -> &'static str;
    /// A warning worth showing before `reset`, if reset does more
    /// than undo dnsvia's own change.
    fn reset_warning(&self) -> Option<&'static str> {
        None
    }
    /// DNS servers in effect right now, in priority order.
    fn current(&self) -> Result<Vec<Nameserver>>;
    fn apply(&self, servers: &DnsServers) -> Result<()>;
    fn reset(&self) -> Result<()>;
    /// The exact commands `apply` would run, for `--dry-run`.
    fn plan_apply(&self, servers: &DnsServers) -> Vec<String>;
    fn plan_reset(&self) -> Vec<String>;
}

// ---------------------------------------------------------------------
// Running external commands
// ---------------------------------------------------------------------

/// Look up a binary in fixed system directories only, and only accept
/// a regular, executable, root-owned file that group/others cannot
/// write. We run these as root, so their integrity matters.
pub fn find_binary(bin: &str) -> Result<PathBuf> {
    for dir in ["/usr/sbin", "/usr/bin", "/sbin", "/bin"] {
        let path = Path::new(dir).join(bin);
        if let Ok(meta) = fs::metadata(&path) {
            if meta.is_file()
                && meta.uid() == 0
                && meta.mode() & 0o022 == 0
                && meta.mode() & 0o111 != 0
            {
                return Ok(path);
            }
        }
    }
    Err(AppError::runtime(format!(
        "trusted system command not found: {bin}"
    )))
}

struct Output {
    success: bool,
    status: String,
    stdout: String,
    stderr: String,
}

fn run_raw(args: &[String], input: Option<&str>, timeout: Duration) -> Result<Output> {
    let mut child = Command::new(&args[0])
        .args(&args[1..])
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| AppError::runtime(format!("cannot run {}: {e}", args[0])))?;

    if let (Some(text), Some(mut stdin)) = (input, child.stdin.take()) {
        // Input is a few nameserver lines; ignore a broken pipe here,
        // the exit status below tells the real story.
        let _ = stdin.write_all(text.as_bytes());
    }

    // Read both pipes on threads so a chatty tool cannot deadlock us
    // by filling a pipe buffer while we wait for it to exit.
    let mut out_pipe = child.stdout.take().expect("stdout is piped");
    let mut err_pipe = child.stderr.take().expect("stderr is piped");
    let out_thread = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = out_pipe.read_to_end(&mut buf);
        buf
    });
    let err_thread = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = err_pipe.read_to_end(&mut buf);
        buf
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(10));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(AppError::runtime(format!(
                    "{} did not finish within {}s and was stopped",
                    display_command(args),
                    timeout.as_secs()
                )));
            }
            Err(e) => {
                return Err(AppError::runtime(format!(
                    "cannot wait for {}: {e}",
                    args[0]
                )))
            }
        }
    };

    let stdout = out_thread.join().unwrap_or_default();
    let stderr = err_thread.join().unwrap_or_default();
    Ok(Output {
        success: status.success(),
        status: status.to_string(),
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    })
}

/// Run a read-only command and return its stdout.
pub fn run(args: &[String]) -> Result<String> {
    let out = run_raw(args, None, COMMAND_TIMEOUT)?;
    if out.success {
        Ok(out.stdout)
    } else {
        Err(command_failed(args, &out))
    }
}

/// Run a command that changes the system, showing exactly what runs.
fn run_change(args: &[String], input: Option<&str>) -> Result<()> {
    ui::step(&format!("running: {}", display_command(args)));
    if let Some(text) = input {
        for line in text.lines() {
            ui::step(&format!("  stdin: {line}"));
        }
    }
    let out = run_raw(args, input, COMMAND_TIMEOUT)?;
    if out.success {
        Ok(())
    } else {
        Err(command_failed(args, &out))
    }
}

fn command_failed(args: &[String], out: &Output) -> AppError {
    let detail = ui::sanitize(out.stderr.trim());
    let detail: String = detail.chars().take(500).collect();
    if detail.is_empty() {
        AppError::runtime(format!("{} failed ({})", display_command(args), out.status))
    } else {
        AppError::runtime(format!(
            "{} failed ({}): {detail}",
            display_command(args),
            out.status
        ))
    }
}

/// Shell-style display of an argument array. Display only; execution
/// never goes through a shell.
pub fn display_command(args: &[String]) -> String {
    args.iter()
        .map(|a| shell_quote(a))
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn shell_quote(arg: &str) -> String {
    let safe = !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:=@%+".contains(c));
    if safe {
        arg.to_string()
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}

fn args(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|s| s.to_string()).collect()
}

// ---------------------------------------------------------------------
// /etc/resolv.conf inspection (read-only, used by status/doctor)
// ---------------------------------------------------------------------

#[derive(Debug)]
pub struct ResolvConf {
    /// "symlink -> /run/..." or "regular file".
    pub description: String,
    /// Human label for who probably manages it.
    pub manager: &'static str,
    pub servers: Result<Vec<Nameserver>>,
}

pub fn resolv_conf_info() -> ResolvConf {
    let path = Path::new("/etc/resolv.conf");
    let (description, manager) = match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            let target = fs::read_link(path).unwrap_or_default();
            let shown = target.display().to_string();
            let manager = manager_for_target(&target);
            (format!("symlink -> {shown}"), manager)
        }
        Ok(_) => (
            "regular file".to_string(),
            "unknown (regular file; NetworkManager, DHCP, or manual)",
        ),
        Err(_) => ("missing".to_string(), "none"),
    };
    let text = fs::read_to_string(path);
    let manager = if manager.starts_with("unknown") {
        text.as_deref().map_or(manager, manager_for_content)
    } else {
        manager
    };
    let servers = text
        .map_err(|e| AppError::runtime(format!("cannot read /etc/resolv.conf: {e}")))
        .and_then(|text| parse_resolv_conf(&text));
    ResolvConf {
        description,
        manager,
        servers,
    }
}

fn manager_for_target(target: &Path) -> &'static str {
    let t = target.to_string_lossy();
    if t.starts_with("/run/systemd/resolve") || t == "/usr/lib/systemd/resolv.conf" {
        "systemd-resolved"
    } else if t.contains("resolvconf") {
        "resolvconf / openresolv"
    } else if t.contains("NetworkManager") {
        "NetworkManager"
    } else {
        "unknown"
    }
}

/// The generator usually signs its work in a comment, e.g.
/// "# Generated by NetworkManager".
pub fn manager_for_content(text: &str) -> &'static str {
    for line in text.lines().take(5) {
        let line = line.trim().to_ascii_lowercase();
        if line.contains("generated by networkmanager") {
            return "NetworkManager";
        }
        if line.contains("generated by resolvconf") {
            return "resolvconf / openresolv";
        }
        if line.contains("systemd-resolved") {
            return "systemd-resolved";
        }
    }
    "unknown (regular file; NetworkManager, DHCP, or manual)"
}

fn is_resolved_target(target: &Path) -> bool {
    let t = target.to_string_lossy();
    t.starts_with("/run/systemd/resolve/") || t == "/usr/lib/systemd/resolv.conf"
}

/// Parse `nameserver` lines. Invalid values are an error, not
/// silently skipped: a file we cannot understand is a file whose
/// effective DNS we cannot claim to know.
pub fn parse_resolv_conf(text: &str) -> Result<Vec<Nameserver>> {
    let mut servers = Vec::new();
    for line in text.lines() {
        let line = line.split(['#', ';']).next().unwrap_or("").trim();
        let mut words = line.split_whitespace();
        if words.next() == Some("nameserver") {
            let value = words.next().unwrap_or("");
            // Scoped IPv6 (fe80::1%enp12s0) is a normal thing for a
            // router to advertise; preserve address and zone exactly
            // so the pre-dnsvia snapshot compares equal after `off`.
            let server = Nameserver::parse(value).map_err(|_| {
                AppError::runtime(format!(
                    "/etc/resolv.conf has an unsupported nameserver value: {value:?}"
                ))
            })?;
            servers.push(server);
        }
    }
    Ok(servers)
}

// ---------------------------------------------------------------------
// openresolv
// ---------------------------------------------------------------------

struct Openresolv {
    bin: PathBuf,
}

impl Openresolv {
    fn conf(servers: &DnsServers) -> String {
        servers
            .as_slice()
            .iter()
            .map(|s| format!("nameserver {s}\n"))
            .collect()
    }
}

impl Backend for Openresolv {
    fn name(&self) -> &'static str {
        "openresolv"
    }

    fn scope(&self) -> String {
        "global, exclusive (DHCP/VPN servers are not mixed in)".to_string()
    }

    fn persistence(&self) -> &'static str {
        "runtime entry: stays until 'dnsvia off' or reboot; \
         search domains from DHCP are not kept while exclusive"
    }

    fn current(&self) -> Result<Vec<Nameserver>> {
        resolv_conf_info().servers
    }

    fn apply(&self, servers: &DnsServers) -> Result<()> {
        // -x: exclusive, so only dnsvia's servers are used.
        // -a dnsvia: register under our own key, so `off` removes
        // exactly our entry and the previous sources come back.
        run_change(
            &args(&[&self.bin.to_string_lossy(), "-x", "-a", "dnsvia"]),
            Some(&Self::conf(servers)),
        )
    }

    fn reset(&self) -> Result<()> {
        run_change(
            &args(&[&self.bin.to_string_lossy(), "-f", "-d", "dnsvia"]),
            None,
        )
    }

    fn plan_apply(&self, servers: &DnsServers) -> Vec<String> {
        let mut plan = vec![format!(
            "{} -x -a dnsvia   (exclusive entry)",
            self.bin.display()
        )];
        plan.extend(Self::conf(servers).lines().map(|l| format!("  stdin: {l}")));
        plan
    }

    fn plan_reset(&self) -> Vec<String> {
        vec![format!("{} -f -d dnsvia", self.bin.display())]
    }
}

// ---------------------------------------------------------------------
// systemd-resolved
// ---------------------------------------------------------------------

struct Resolved {
    resolvectl: PathBuf,
    link: String,
}

impl Backend for Resolved {
    fn name(&self) -> &'static str {
        "systemd-resolved"
    }

    fn target(&self) -> String {
        self.link.clone()
    }

    fn scope(&self) -> String {
        format!(
            "link {} only, with routing domain ~. (other links keep their own DNS)",
            self.link
        )
    }

    fn persistence(&self) -> &'static str {
        "runtime per-link setting: stays until 'dnsvia off', the link \
         reconnects/resets, or reboot"
    }

    fn reset_warning(&self) -> Option<&'static str> {
        Some(
            "resolvectl revert resets ALL per-link DNS settings on this link \
             (dns, domains, DNSSEC, DoT, LLMNR, mDNS), not only dnsvia's; \
             the network manager may re-apply its settings on reconnect",
        )
    }

    fn current(&self) -> Result<Vec<Nameserver>> {
        let out = run(&args(&[
            &self.resolvectl.to_string_lossy(),
            "dns",
            &self.link,
        ]))?;
        parse_resolvectl_dns(&out)
    }

    fn apply(&self, servers: &DnsServers) -> Result<()> {
        let bin = self.resolvectl.to_string_lossy().into_owned();
        let mut dns_args = args(&[&bin, "dns", &self.link]);
        dns_args.extend(servers.as_slice().iter().map(IpAddr::to_string));
        run_change(&dns_args, None)?;
        // ~. makes this link the route for all domains. This replaces
        // the link's search domains while dnsvia is active.
        run_change(&args(&[&bin, "domain", &self.link, "~."]), None)
    }

    fn reset(&self) -> Result<()> {
        run_change(
            &args(&[&self.resolvectl.to_string_lossy(), "revert", &self.link]),
            None,
        )
    }

    fn plan_apply(&self, servers: &DnsServers) -> Vec<String> {
        vec![
            format!(
                "{} dns {} {}",
                self.resolvectl.display(),
                self.link,
                join_servers(servers.as_slice())
            ),
            format!("{} domain {} ~.", self.resolvectl.display(), self.link),
        ]
    }

    fn plan_reset(&self) -> Vec<String> {
        vec![format!(
            "{} revert {}",
            self.resolvectl.display(),
            self.link
        )]
    }
}

/// `resolvectl dns eth0` prints `Link 2 (eth0): 1.1.1.1 1.0.0.1`.
pub fn parse_resolvectl_dns(out: &str) -> Result<Vec<Nameserver>> {
    let Some((_, rest)) = out.split_once(':') else {
        return Err(AppError::runtime(format!(
            "unexpected resolvectl output: {}",
            ui::sanitize(out.trim())
        )));
    };
    let mut servers = Vec::new();
    for word in rest.split_whitespace() {
        let server = Nameserver::parse(word)
            .map_err(|_| AppError::runtime(format!("unexpected resolvectl dns value: {word:?}")))?;
        servers.push(server);
    }
    Ok(servers)
}

// ---------------------------------------------------------------------
// NetworkManager (runtime device override, profile untouched)
// ---------------------------------------------------------------------

struct NetworkManager {
    nmcli: PathBuf,
    link: String,
    connection: Option<String>,
}

impl NetworkManager {
    fn modify_args(&self, servers: &DnsServers) -> Vec<String> {
        nm_modify_args(&self.nmcli, &self.link, servers)
    }
}

/// One atomic runtime override. `device modify` changes the active
/// device configuration only; the saved connection profile on disk
/// is not preserved/changed, so reboot or reconnect restores it.
/// ignore-auto-dns stops DHCP/RA servers mixing in, and a negative
/// dns-priority makes this device's DNS exclusive over other
/// connections (VPN, second link).
pub fn nm_modify_args(nmcli: &Path, link: &str, servers: &DnsServers) -> Vec<String> {
    let v4: Vec<String> = servers
        .as_slice()
        .iter()
        .filter(|ip| ip.is_ipv4())
        .map(IpAddr::to_string)
        .collect();
    let v6: Vec<String> = servers
        .as_slice()
        .iter()
        .filter(|ip| ip.is_ipv6())
        .map(IpAddr::to_string)
        .collect();
    args(&[
        &nmcli.to_string_lossy(),
        "device",
        "modify",
        link,
        "ipv4.dns",
        &v4.join(" "),
        "ipv4.ignore-auto-dns",
        "yes",
        "ipv4.dns-priority",
        "-100",
        "ipv6.dns",
        &v6.join(" "),
        "ipv6.ignore-auto-dns",
        "yes",
        "ipv6.dns-priority",
        "-100",
    ])
}

/// Parse `nmcli -g IP4.DNS,IP6.DNS device show <link>` output:
/// one line per family, servers separated by `|`.
pub fn parse_nm_device_dns(out: &str) -> Result<Vec<Nameserver>> {
    let mut servers = Vec::new();
    for word in out.split(['|', '\n', ' ', '\t']) {
        let word = word.trim();
        if word.is_empty() || word == "--" {
            continue;
        }
        let server = Nameserver::parse(word)
            .map_err(|_| AppError::runtime(format!("unexpected nmcli DNS value: {word:?}")))?;
        servers.push(server);
    }
    Ok(servers)
}

/// Parse `nmcli -t -f DEVICE,STATE,CONNECTION device status`.
/// Terse mode escapes `:` and `\\` inside values with a backslash.
/// Returns the connection name if `link` is connected.
pub fn parse_nm_device_status(out: &str, link: &str) -> Option<Option<String>> {
    for line in out.lines() {
        let fields = split_terse(line);
        if fields.len() >= 2 && fields[0] == link {
            if fields[1].starts_with("connected") {
                let connection = fields
                    .get(2)
                    .filter(|c| !c.is_empty() && *c != "--")
                    .cloned();
                return Some(connection);
            }
            return None;
        }
    }
    None
}

fn split_terse(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            ':' => {
                fields.push(std::mem::take(&mut current));
            }
            _ => current.push(c),
        }
    }
    fields.push(current);
    fields
}

/// Effective NetworkManager DNS mode from `--print-config`, e.g.
/// `dns=default, rc-manager=auto`. Commented lines are defaults
/// that are not in effect and are ignored.
pub fn parse_nm_config(out: &str) -> (Option<String>, Option<String>) {
    let mut dns = None;
    let mut rc_manager = None;
    for line in out.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        if let Some(value) = line.strip_prefix("dns=") {
            dns = Some(value.trim().to_string());
        }
        if let Some(value) = line.strip_prefix("rc-manager=") {
            rc_manager = Some(value.trim().to_string());
        }
    }
    (dns, rc_manager)
}

pub fn nm_dns_mode() -> String {
    let Ok(bin) = find_binary("NetworkManager") else {
        return "unknown (no NetworkManager binary)".to_string();
    };
    match run(&args(&[&bin.to_string_lossy(), "--print-config"])) {
        Ok(out) => {
            let (dns, rc) = parse_nm_config(&out);
            format!(
                "dns={}, rc-manager={}",
                dns.as_deref().unwrap_or("default (unset)"),
                rc.as_deref().unwrap_or("auto (unset)")
            )
        }
        Err(_) => "unknown".to_string(),
    }
}

impl Backend for NetworkManager {
    fn name(&self) -> &'static str {
        "NetworkManager"
    }

    fn target(&self) -> String {
        self.link.clone()
    }

    fn scope(&self) -> String {
        match &self.connection {
            Some(connection) => format!(
                "device {} (connection '{}'), runtime override, exclusive priority; \
                 saved connection profile unchanged",
                self.link, connection
            ),
            None => format!(
                "device {}, runtime override, exclusive priority; \
                 saved connection profile unchanged",
                self.link
            ),
        }
    }

    fn persistence(&self) -> &'static str {
        "runtime only: until 'dnsvia off', reconnect, NetworkManager \
         restart, or reboot; nothing is written to the connection profile"
    }

    fn reset_warning(&self) -> Option<&'static str> {
        Some(
            "off reapplies the saved connection profile to the device, \
             discarding runtime device changes (including any made \
             outside dnsvia); the profile itself is unchanged",
        )
    }

    fn current(&self) -> Result<Vec<Nameserver>> {
        let out = run(&args(&[
            &self.nmcli.to_string_lossy(),
            "-g",
            "IP4.DNS,IP6.DNS",
            "device",
            "show",
            &self.link,
        ]))?;
        parse_nm_device_dns(&out)
    }

    fn apply(&self, servers: &DnsServers) -> Result<()> {
        run_change(&self.modify_args(servers), None)
    }

    fn reset(&self) -> Result<()> {
        run_change(
            &args(&[
                &self.nmcli.to_string_lossy(),
                "device",
                "reapply",
                &self.link,
            ]),
            None,
        )
    }

    fn plan_apply(&self, servers: &DnsServers) -> Vec<String> {
        vec![display_command(&self.modify_args(servers))]
    }

    fn plan_reset(&self) -> Vec<String> {
        vec![format!(
            "{} device reapply {}",
            self.nmcli.display(),
            self.link
        )]
    }
}

// ---------------------------------------------------------------------
// Detection
// ---------------------------------------------------------------------

/// The interface carrying the default route, lowest metric first.
/// Tries IPv4, then IPv6. Read-only.
pub fn default_link() -> Result<String> {
    let ip = find_binary("ip")?;
    let bin = ip.to_string_lossy().into_owned();
    for family in ["-4", "-6"] {
        let out = run(&args(&[&bin, family, "route", "show", "default"]))?;
        if let Some(link) = parse_default_route(&out) {
            return validate_link(&link);
        }
    }
    Err(AppError::runtime(
        "no default network route found; connect to a network first",
    ))
}

pub fn parse_default_route(out: &str) -> Option<String> {
    let mut best: Option<(u32, String)> = None;
    let mut pending_metric: u32 = 0;
    for line in out.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        let metric = words
            .windows(2)
            .find(|w| w[0] == "metric")
            .and_then(|w| w[1].parse().ok());
        if words.first() == Some(&"default") {
            pending_metric = metric.unwrap_or(0);
        }
        // `nexthop` lines belong to a multipath default route and
        // inherit the metric from the `default` line above them.
        if matches!(words.first(), Some(&"default") | Some(&"nexthop")) {
            if let Some(dev) = words.windows(2).find(|w| w[0] == "dev") {
                let candidate = (metric.unwrap_or(pending_metric), dev[1].to_string());
                if best.as_ref().map_or(true, |(m, _)| candidate.0 < *m) {
                    best = Some(candidate);
                }
            }
        }
    }
    best.map(|(_, link)| link)
}

fn validate_link(link: &str) -> Result<String> {
    // Linux interface names are at most 15 bytes (IFNAMSIZ - 1).
    let valid = !link.is_empty()
        && link.len() <= 15
        && !link.starts_with('-')
        && link
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    if valid {
        Ok(link.to_string())
    } else {
        Err(AppError::runtime(format!(
            "refusing to use unexpected interface name: {link:?}"
        )))
    }
}

/// Decide which backend owns DNS on this machine. Conservative: if
/// the owner is unclear, change nothing and say so. Writing to
/// /etc/resolv.conf directly is never a fallback, because on a
/// managed system that edit is silently overwritten.
pub fn detect() -> Result<Box<dyn Backend>> {
    let resolv_conf = Path::new("/etc/resolv.conf");
    if let Ok(target) = fs::read_link(resolv_conf) {
        if is_resolved_target(&target) {
            return Ok(Box::new(Resolved {
                resolvectl: find_binary("resolvectl")?,
                link: default_link()?,
            }));
        }
    }
    if let Ok(bin) = find_binary("resolvconf") {
        if let Ok(version) = run(&args(&[&bin.to_string_lossy(), "--version"])) {
            if version.contains("openresolv") {
                return Ok(Box::new(Openresolv { bin }));
            }
        }
    }
    if service_state("NetworkManager") == "active" {
        if let Ok(nmcli) = find_binary("nmcli") {
            // Refuse modes where NetworkManager deliberately does not
            // manage resolv.conf: changing device DNS then would not
            // change what the system resolver uses.
            if let Ok(bin) = find_binary("NetworkManager") {
                if let Ok(out) = run(&args(&[&bin.to_string_lossy(), "--print-config"])) {
                    let (dns, rc_manager) = parse_nm_config(&out);
                    if dns.as_deref() == Some("none") || rc_manager.as_deref() == Some("unmanaged")
                    {
                        return Err(AppError::runtime(
                            "NetworkManager is active but configured to not manage \
                             DNS (dns=none or rc-manager=unmanaged); dnsvia will \
                             not fight that setting (nothing was changed)",
                        ));
                    }
                }
            }
            let link = default_link()?;
            let status = run(&args(&[
                &nmcli.to_string_lossy(),
                "-t",
                "-f",
                "DEVICE,STATE,CONNECTION",
                "device",
                "status",
            ]))?;
            match parse_nm_device_status(&status, &link) {
                Some(connection) => {
                    return Ok(Box::new(NetworkManager {
                        nmcli,
                        link,
                        connection,
                    }));
                }
                None => {
                    return Err(AppError::runtime(format!(
                        "NetworkManager is active but default-route device {link} \
                         is not a connected NetworkManager device (nothing was changed)"
                    )));
                }
            }
        }
    }
    Err(AppError::runtime(
        "unsupported DNS setup: need openresolv, systemd-resolved, or \
         NetworkManager (nothing was changed). Run 'dnsvia doctor' to \
         see what manages DNS here",
    ))
}

/// Best-effort service state for `doctor`; never fails the command.
pub fn service_state(unit: &str) -> String {
    let Ok(systemctl) = find_binary("systemctl") else {
        return "unknown (no systemctl)".to_string();
    };
    let bin = systemctl.to_string_lossy().into_owned();
    match run_raw(
        &args(&[&bin, "is-active", unit]),
        None,
        Duration::from_secs(5),
    ) {
        Ok(out) => {
            let state = out.stdout.trim();
            if state.is_empty() {
                "unknown".to_string()
            } else {
                ui::sanitize(state)
            }
        }
        Err(_) => "unknown".to_string(),
    }
}

pub fn binary_version(bin: &str, flag: &str) -> String {
    match find_binary(bin) {
        Ok(path) => {
            let shown = path.display().to_string();
            match run(&args(&[&path.to_string_lossy(), flag])) {
                Ok(out) => {
                    let first = out.lines().next().unwrap_or("").trim();
                    format!("{shown} ({})", ui::sanitize(first))
                }
                Err(_) => shown,
            }
        }
        Err(_) => "not found".to_string(),
    }
}

pub fn os_name() -> String {
    if let Ok(text) = fs::read_to_string("/etc/os-release") {
        for line in text.lines() {
            if let Some(value) = line.strip_prefix("PRETTY_NAME=") {
                return ui::sanitize(value.trim_matches('"'));
            }
        }
    }
    "unknown".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_resolv_conf() {
        let text = "# generated\nnameserver 1.1.1.1\n  nameserver 2606:4700:4700::1111 # v6\nsearch home.lan\noptions edns0\n";
        let servers = parse_resolv_conf(text).unwrap();
        assert_eq!(servers.len(), 2);
        assert!(parse_resolv_conf("nameserver nope\n").is_err());
        assert!(parse_resolv_conf("nameserver fe80::1%\n").is_err());
    }

    #[test]
    fn parses_scoped_ipv6_from_a_real_resolv_conf() {
        // Shape seen on a real Debian 13 machine: openresolv mixing
        // manual, DHCP and link-local router servers, two of them
        // scoped to different interfaces.
        let text = "# Generated by resolvconf\n\
                    nameserver 1.1.1.1\n\
                    nameserver 8.8.8.8\n\
                    nameserver 1.0.0.1\n\
                    nameserver 8.8.4.4\n\
                    nameserver 192.168.1.1\n\
                    nameserver fe80::1%enp12s0\n\
                    nameserver fe80::1%wlp0s20f3\n";
        let servers = parse_resolv_conf(text).unwrap();
        assert_eq!(servers.len(), 7);
        assert_eq!(servers[5].to_string(), "fe80::1%enp12s0");
        assert_eq!(servers[6].to_string(), "fe80::1%wlp0s20f3");
    }

    #[test]
    fn parses_resolvectl_dns() {
        let servers =
            parse_resolvectl_dns("Link 2 (eth0): 1.1.1.1 2606:4700:4700::1111\n").unwrap();
        assert_eq!(servers.len(), 2);
        assert!(parse_resolvectl_dns("Link 2 (eth0):\n").unwrap().is_empty());
    }

    #[test]
    fn picks_lowest_metric_default_route() {
        let out = "default via 192.168.1.1 dev wlan0 proto dhcp metric 600\n\
                   default via 10.0.0.1 dev eth0 proto dhcp metric 100\n";
        assert_eq!(parse_default_route(out).as_deref(), Some("eth0"));
        let multipath = "default proto static metric 100\n\
                         \tnexthop via 10.0.0.1 dev eth0 weight 1\n";
        assert_eq!(parse_default_route(multipath).as_deref(), Some("eth0"));
        assert_eq!(parse_default_route(""), None);
    }

    #[test]
    fn link_names_are_validated() {
        assert!(validate_link("eth0").is_ok());
        assert!(validate_link("enp0s31f6").is_ok());
        assert!(validate_link("-oProxyCommand").is_err());
        assert!(validate_link("eth0;rm").is_err());
        assert!(validate_link("a-very-long-interface-name").is_err());
    }

    #[test]
    fn parses_nm_device_dns() {
        let servers = parse_nm_device_dns("1.1.1.1 | 1.0.0.1\n2606:4700:4700::1111\n").unwrap();
        assert_eq!(servers.len(), 3);
        assert!(parse_nm_device_dns("--\n").unwrap().is_empty());
        assert!(parse_nm_device_dns("nope\n").is_err());
    }

    #[test]
    fn parses_nm_device_status() {
        let out = "enp1s0:connected:Wired connection 1\nlo:connected (externally):lo\nwlan0:disconnected:--\n";
        assert_eq!(
            parse_nm_device_status(out, "enp1s0"),
            Some(Some("Wired connection 1".to_string()))
        );
        assert_eq!(parse_nm_device_status(out, "wlan0"), None);
        assert_eq!(parse_nm_device_status(out, "eth9"), None);
        let escaped = "enp1s0:connected:Office\\: East\n";
        assert_eq!(
            parse_nm_device_status(escaped, "enp1s0"),
            Some(Some("Office: East".to_string()))
        );
    }

    #[test]
    fn parses_nm_config() {
        let out = "[main]\n# dns=default\ndns=none\nrc-manager=unmanaged\n";
        assert_eq!(
            parse_nm_config(out),
            (Some("none".to_string()), Some("unmanaged".to_string()))
        );
        assert_eq!(parse_nm_config("# dns=default\n"), (None, None));
    }

    #[test]
    fn nm_modify_args_split_families_and_exclude_auto() {
        let servers =
            DnsServers::parse(&["1.1.1.1".into(), "2606:4700:4700::1111".into()]).unwrap();
        let argv = nm_modify_args(Path::new("/usr/bin/nmcli"), "enp1s0", &servers);
        let joined = argv.join(" ");
        assert!(joined.contains("device modify enp1s0"));
        assert!(joined.contains("ipv4.dns 1.1.1.1"));
        assert!(joined.contains("ipv6.dns 2606:4700:4700::1111"));
        assert_eq!(joined.matches("ignore-auto-dns yes").count(), 2);
        assert_eq!(joined.matches("dns-priority -100").count(), 2);
    }

    #[test]
    fn manager_from_generated_comment() {
        assert_eq!(
            manager_for_content("# Generated by NetworkManager\nnameserver 1.1.1.1\n"),
            "NetworkManager"
        );
        assert!(manager_for_content("nameserver 1.1.1.1\n").starts_with("unknown"));
    }

    #[test]
    fn shell_quoting_is_display_safe() {
        assert_eq!(shell_quote("eth0"), "eth0");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("a'b"), "'a'\\''b'");
    }
}
