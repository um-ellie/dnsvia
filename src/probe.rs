//! DNS preflight probe: ask a candidate server one real question
//! over UDP/53 before activating it, so a dead profile is caught
//! while the current DNS still works.
//!
//! Hand-rolled, zero dependencies: build a minimal A query, check
//! the response id/flags/rcode, count answers, measure latency.
//! Read-only and unprivileged; it changes nothing on the system.

use crate::domain::Nameserver;
use std::io;
use std::net::{IpAddr, SocketAddr, SocketAddrV6, UdpSocket};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub struct ProbeResult {
    pub latency: Duration,
    pub answers: u16,
    pub rcode: u16,
}

impl ProbeResult {
    pub fn is_healthy(&self) -> bool {
        self.rcode == 0 && self.answers > 0
    }

    pub fn describe(&self) -> String {
        format!(
            "{} answer(s), {} ms",
            self.answers,
            self.latency.as_millis()
        )
    }
}

fn query_id() -> u16 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    (nanos ^ u128::from(std::process::id()) << 8) as u16
}

/// Build a standard recursive A query for `name`.
pub fn build_query(id: u16, name: &str) -> Vec<u8> {
    let mut packet = Vec::with_capacity(64);
    packet.extend_from_slice(&id.to_be_bytes());
    packet.extend_from_slice(&0x0100u16.to_be_bytes()); // RD
    packet.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT
    packet.extend_from_slice(&[0, 0, 0, 0, 0, 0]); // AN/NS/AR
    for label in name.trim_end_matches('.').split('.') {
        packet.push(label.len() as u8);
        packet.extend_from_slice(label.as_bytes());
    }
    packet.push(0);
    packet.extend_from_slice(&1u16.to_be_bytes()); // QTYPE A
    packet.extend_from_slice(&1u16.to_be_bytes()); // QCLASS IN
    packet
}

/// Validate a response header: matching id, QR set, return
/// (rcode, answer count).
pub fn parse_response(packet: &[u8], expected_id: u16) -> Result<(u16, u16), String> {
    if packet.len() < 12 {
        return Err(format!("short response ({} bytes)", packet.len()));
    }
    let id = u16::from_be_bytes([packet[0], packet[1]]);
    if id != expected_id {
        return Err("response id does not match the query".to_string());
    }
    let flags = u16::from_be_bytes([packet[2], packet[3]]);
    if flags & 0x8000 == 0 {
        return Err("packet is not a response".to_string());
    }
    let rcode = flags & 0x000f;
    let answers = u16::from_be_bytes([packet[6], packet[7]]);
    Ok((rcode, answers))
}

pub fn rcode_name(rcode: u16) -> &'static str {
    match rcode {
        0 => "NOERROR",
        1 => "FORMERR",
        2 => "SERVFAIL",
        3 => "NXDOMAIN",
        4 => "NOTIMP",
        5 => "REFUSED",
        _ => "unknown rcode",
    }
}

/// Resolve a zone (`enp12s0`, or a numeric scope id) to the scope
/// id a socket needs. Interface indexes are public in sysfs, so no
/// unsafe libc call is needed.
fn scope_id(zone: &str) -> Result<u32, String> {
    if let Ok(id) = zone.parse::<u32>() {
        return Ok(id);
    }
    // Nameserver::parse already restricted the zone to a safe
    // interface-name shape, so this path cannot escape sysfs.
    let path = format!("/sys/class/net/{zone}/ifindex");
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("cannot find interface {zone} ({path}): {e}"))?;
    text.trim()
        .parse::<u32>()
        .map_err(|_| format!("unexpected interface index for {zone}: {text:?}"))
}

/// Query `server` for `name`, waiting at most `timeout`. A scoped
/// IPv6 server (`fe80::1%enp12s0`) is queried on its interface.
pub fn query(server: &Nameserver, name: &str, timeout: Duration) -> Result<ProbeResult, String> {
    let ip = server.ip();
    let bind: SocketAddr = if ip.is_ipv6() {
        "[::]:0".parse().unwrap()
    } else {
        "0.0.0.0:0".parse().unwrap()
    };
    let socket = UdpSocket::bind(bind).map_err(|e| format!("cannot open UDP socket: {e}"))?;
    socket
        .set_read_timeout(Some(timeout))
        .map_err(|e| e.to_string())?;
    let target = match (ip, server.zone()) {
        (IpAddr::V6(v6), Some(zone)) => {
            SocketAddr::V6(SocketAddrV6::new(v6, 53, 0, scope_id(zone)?))
        }
        _ => SocketAddr::new(ip, 53),
    };
    socket
        .connect(target)
        .map_err(|e| format!("cannot reach {server}: {e}"))?;

    let id = query_id();
    let packet = build_query(id, name);
    let started = Instant::now();
    socket
        .send(&packet)
        .map_err(|e| format!("cannot send query to {server}: {e}"))?;
    let mut buf = [0u8; 2048];
    let received = socket.recv(&mut buf).map_err(|e| {
        if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::TimedOut {
            format!("no answer within {} ms", timeout.as_millis())
        } else {
            format!("no answer: {e}")
        }
    })?;
    let latency = started.elapsed();
    let (rcode, answers) = parse_response(&buf[..received], id)?;
    Ok(ProbeResult {
        latency,
        answers,
        rcode,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn builds_and_parses() {
        let query = build_query(0x1234, "example.com");
        assert_eq!(&query[0..2], &[0x12, 0x34]);
        assert!(query.windows(7).any(|w| w == b"example"));

        let mut response = vec![0x12, 0x34, 0x81, 0x80, 0, 1, 0, 2, 0, 0, 0, 0];
        response.extend_from_slice(&[0; 16]);
        assert_eq!(parse_response(&response, 0x1234).unwrap(), (0, 2));
        assert!(parse_response(&response, 0x9999).is_err());
        assert!(parse_response(&[0; 4], 0x1234).is_err());
    }

    #[test]
    fn queries_a_local_fake_server() {
        let server = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            let mut buf = [0u8; 512];
            let Ok((n, from)) = server.recv_from(&mut buf) else {
                return;
            };
            let mut response = buf[..n].to_vec();
            response[2] = 0x81;
            response[3] = 0x80;
            response[6] = 0;
            response[7] = 1; // one answer
            let _ = server.send_to(&response, from);
        });
        // query() targets port 53; exercise the packet path against
        // the fake server by hand instead of binding a privileged port.
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        socket.connect(("127.0.0.1", port)).unwrap();
        if socket.send(&build_query(42, "example.com")).is_err() {
            // Sandboxed CI may forbid UDP entirely; packet tests above
            // still cover the protocol logic.
            return;
        }
        let mut buf = [0u8; 512];
        let Ok(n) = socket.recv(&mut buf) else {
            return; // UDP restricted in this environment
        };
        assert_eq!(parse_response(&buf[..n], 42).unwrap(), (0, 1));
        handle.join().unwrap();
    }
}
