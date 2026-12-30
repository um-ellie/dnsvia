//! Minimal JSON writing for `--json` output. Hand-rolled to keep
//! zero dependencies; only string escaping needs care.

use crate::domain::Nameserver;
use std::net::IpAddr;

pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

pub fn string(text: &str) -> String {
    format!("\"{}\"", escape(text))
}

pub fn opt_string(text: Option<&str>) -> String {
    text.map_or_else(|| "null".to_string(), string)
}

pub fn servers(servers: &[Nameserver]) -> String {
    let items: Vec<String> = servers
        .iter()
        .map(|server| string(&server.to_string()))
        .collect();
    format!("[{}]", items.join(", "))
}

pub fn ip_servers(servers: &[IpAddr]) -> String {
    let items: Vec<String> = servers.iter().map(|ip| string(&ip.to_string())).collect();
    format!("[{}]", items.join(", "))
}

pub fn strings(items: &[String]) -> String {
    let items: Vec<String> = items.iter().map(|s| string(s)).collect();
    format!("[{}]", items.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_strings() {
        assert_eq!(string("a\"b\\c\nd"), "\"a\\\"b\\\\c\\nd\"");
        assert_eq!(opt_string(None), "null");
        assert_eq!(
            servers(&[Nameserver::parse("fe80::1%eth0").unwrap()]),
            "[\"fe80::1%eth0\"]"
        );
        assert_eq!(ip_servers(&["1.1.1.1".parse().unwrap()]), "[\"1.1.1.1\"]");
    }
}
