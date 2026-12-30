//! Validated domain types.
//!
//! A `ProfileName` or `DnsServers` value can only exist if it passed
//! validation, so the rest of the program never re-checks strings or
//! raw IP lists. This is the "parse, don't validate" pattern.

use crate::error::{AppError, Result};
use std::fmt;
use std::net::IpAddr;
use std::str::FromStr;

/// glibc's resolver only reads the first three nameservers.
pub const MAX_SERVERS: usize = 3;

const RESERVED: &[&str] = &[
    "add",
    "completions",
    "doctor",
    "help",
    "install",
    "list",
    "man",
    "off",
    "on",
    "remove",
    "set",
    "show",
    "status",
    "test",
    "uninstall",
    "version",
];

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProfileName(String);

impl ProfileName {
    pub fn parse(raw: &str) -> Result<Self> {
        let mut chars = raw.chars();
        let valid = raw.len() <= 32
            && chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
            && chars.all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if !valid {
            return Err(AppError::usage(
                "profile name must start with a letter or digit and use only \
                 a-z, A-Z, 0-9, '-' or '_' (max 32 characters)",
            ));
        }
        if RESERVED.contains(&raw.to_ascii_lowercase().as_str()) {
            return Err(AppError::usage(format!(
                "'{raw}' is a dnsvia command name; choose another profile name"
            )));
        }
        Ok(Self(raw.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ProfileName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A DNS server as reported by the operating system.
///
/// Unlike a saved profile (plain IP addresses), the system can
/// report a scoped IPv6 address such as `fe80::1%enp12s0`: a
/// link-local router address plus the interface it belongs to.
/// dnsvia must understand and preserve that form when it snapshots
/// the pre-existing DNS, even though profiles themselves stay
/// plain IPs for now.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Nameserver {
    ip: IpAddr,
    zone: Option<String>,
}

impl Nameserver {
    pub fn parse(raw: &str) -> Result<Self> {
        let (ip_text, zone) = match raw.split_once('%') {
            Some((ip, zone)) => (ip, Some(zone)),
            None => (raw, None),
        };
        let ip: IpAddr = ip_text
            .parse()
            .map_err(|_| AppError::usage(format!("invalid nameserver: {raw}")))?;
        let zone = match zone {
            None => None,
            Some(zone) => {
                // A zone is an interface name (enp12s0, wlp0s20f3)
                // or a numeric scope id. Keep it strict: this value
                // is stored in runtime state and shown back to the
                // user, and a real interface name is at most 15
                // bytes on Linux.
                let valid = ip.is_ipv6()
                    && !zone.is_empty()
                    && zone.len() <= 15
                    && zone
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
                if !valid {
                    return Err(AppError::usage(format!("invalid scoped nameserver: {raw}")));
                }
                Some(zone.to_string())
            }
        };
        Ok(Self { ip, zone })
    }

    pub fn ip(&self) -> IpAddr {
        self.ip
    }

    pub fn zone(&self) -> Option<&str> {
        self.zone.as_deref()
    }
}

impl From<IpAddr> for Nameserver {
    fn from(ip: IpAddr) -> Self {
        Self { ip, zone: None }
    }
}

impl FromStr for Nameserver {
    type Err = AppError;

    fn from_str(raw: &str) -> Result<Self> {
        Self::parse(raw)
    }
}

impl fmt::Display for Nameserver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.zone {
            Some(zone) => write!(f, "{}%{}", self.ip, zone),
            None => write!(f, "{}", self.ip),
        }
    }
}

/// A non-empty, duplicate-free list of at most three DNS servers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsServers(Vec<IpAddr>);

impl DnsServers {
    pub fn parse(args: &[String]) -> Result<Self> {
        let mut servers = Vec::with_capacity(args.len());
        for arg in args {
            let ip: IpAddr = arg
                .parse()
                .map_err(|_| AppError::usage(format!("invalid IP address: {arg}")))?;
            servers.push(ip);
        }
        Self::new(servers)
    }

    pub fn new(servers: Vec<IpAddr>) -> Result<Self> {
        if servers.is_empty() || servers.len() > MAX_SERVERS {
            return Err(AppError::usage(format!(
                "expected 1 to {MAX_SERVERS} IP addresses"
            )));
        }
        for (i, ip) in servers.iter().enumerate() {
            if ip.is_unspecified() || ip.is_multicast() {
                return Err(AppError::usage(format!(
                    "{ip} cannot be a DNS server (unspecified or multicast address)"
                )));
            }
            if *ip == IpAddr::from([255, 255, 255, 255]) {
                return Err(AppError::usage(
                    "255.255.255.255 cannot be a DNS server (broadcast address)",
                ));
            }
            if servers[..i].contains(ip) {
                return Err(AppError::usage(format!("duplicate DNS server: {ip}")));
            }
        }
        Ok(Self(servers))
    }

    pub fn as_slice(&self) -> &[IpAddr] {
        &self.0
    }

    pub fn to_nameservers(&self) -> Vec<Nameserver> {
        self.0.iter().copied().map(Nameserver::from).collect()
    }

    /// Human warnings for addresses that are legal but easy to misuse.
    /// Private addresses are fine (Pi-hole, a home server); loopback
    /// and link-local deserve a note.
    pub fn warnings(&self) -> Vec<String> {
        let mut warnings = Vec::new();
        for ip in &self.0 {
            if ip.is_loopback() {
                warnings.push(format!(
                    "{ip} is loopback: it only works if a resolver is listening on this machine"
                ));
            }
            if let IpAddr::V6(v6) = ip {
                // fe80::/10 link-local needs a zone/interface to route.
                if (v6.segments()[0] & 0xffc0) == 0xfe80 {
                    warnings.push(format!(
                        "{ip} is IPv6 link-local without an interface zone; it may not be reachable"
                    ));
                }
            }
        }
        warnings
    }
}

impl fmt::Display for DnsServers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&join_servers(&self.0))
    }
}

/// Space-separated list, as stored in the profiles file.
pub fn join_servers(servers: &[IpAddr]) -> String {
    servers
        .iter()
        .map(IpAddr::to_string)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Space-separated observed nameservers, zones included.
pub fn join_nameservers(servers: &[Nameserver]) -> String {
    servers
        .iter()
        .map(Nameserver::to_string)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Like `join_nameservers`, but readable when the list is empty.
pub fn format_nameservers(servers: &[Nameserver]) -> String {
    if servers.is_empty() {
        "none".to_string()
    } else {
        join_nameservers(servers)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(line: &str) -> Result<DnsServers> {
        DnsServers::parse(
            &line
                .split_whitespace()
                .map(String::from)
                .collect::<Vec<_>>(),
        )
    }

    #[test]
    fn accepts_ipv4_and_ipv6() {
        let s = parse("1.1.1.1 2606:4700:4700::1111").unwrap();
        assert_eq!(s.as_slice().len(), 2);
    }

    #[test]
    fn rejects_duplicates_and_non_servers() {
        assert!(parse("1.1.1.1 1.1.1.1").is_err());
        assert!(parse("0.0.0.0").is_err());
        assert!(parse("::").is_err());
        assert!(parse("224.0.0.1").is_err());
        assert!(parse("255.255.255.255").is_err());
        assert!(parse("1.1.1.1 1.0.0.1 9.9.9.9 8.8.8.8").is_err());
        assert!(parse("").is_err());
    }

    #[test]
    fn parses_scoped_ipv6_nameservers() {
        let scoped = Nameserver::parse("fe80::1%enp12s0").unwrap();
        assert_eq!(scoped.ip().to_string(), "fe80::1");
        assert_eq!(scoped.zone(), Some("enp12s0"));
        assert_eq!(scoped.to_string(), "fe80::1%enp12s0");
        // Same address on another interface is a different server.
        assert_ne!(scoped, Nameserver::parse("fe80::1%wlp0s20f3").unwrap());
        assert_ne!(scoped, Nameserver::parse("fe80::1").unwrap());
        assert!(Nameserver::parse("1.1.1.1%eth0").is_err());
        assert!(Nameserver::parse("fe80::1%").is_err());
        assert!(Nameserver::parse("fe80::1%eth0;rm").is_err());
        assert!(Nameserver::parse("fe80::1%../etc").is_err());
    }

    #[test]
    fn profile_names_are_strict() {
        assert!(ProfileName::parse("home-1").is_ok());
        assert!(ProfileName::parse("-home").is_err());
        assert!(ProfileName::parse("../etc").is_err());
        assert!(ProfileName::parse("off").is_err());
        assert!(ProfileName::parse("").is_err());
    }
}
