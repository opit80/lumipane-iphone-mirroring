//! `open <url>`: a localhost address becomes this PC's network address
//! (the phone can't reach "localhost"), after checking that a server
//! listens there for the network and not only for this PC.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};

/// An http(s) address, split where the host has to change.
#[derive(Debug, PartialEq)]
pub struct WebAddress<'a> {
    /// Lowercase "http" or "https".
    scheme: String,
    /// "user:pass@" or empty.
    userinfo: &'a str,
    /// As written; an IPv6 literal keeps its brackets.
    host: &'a str,
    /// Only when the address gives one.
    port: Option<u16>,
    /// Path, query and fragment as written (may be empty).
    rest: &'a str,
}

impl<'a> WebAddress<'a> {
    pub fn parse(url: &'a str) -> Result<Self, String> {
        if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err("the address contains spaces or control characters".into());
        }
        let bad_scheme = || "only http and https addresses can be opened".to_string();
        let (scheme, after) = url.split_once("://").ok_or_else(bad_scheme)?;
        let scheme = scheme.to_ascii_lowercase();
        if scheme != "http" && scheme != "https" {
            return Err(bad_scheme());
        }
        let end = after.find(['/', '?', '#']).unwrap_or(after.len());
        let (authority, rest) = after.split_at(end);
        let (userinfo, hostport) = match authority.rfind('@') {
            Some(at) => authority.split_at(at + 1),
            None => ("", authority),
        };
        let bad_port = || "the address has a bad port".to_string();
        let (host, port) = if hostport.starts_with('[') {
            let close = hostport.find(']').ok_or("the address has a bad IPv6 host")?;
            let (host, tail) = hostport.split_at(close + 1);
            if host[1..host.len() - 1].parse::<std::net::Ipv6Addr>().is_err() {
                return Err("the address has a bad IPv6 host".into());
            }
            match tail {
                "" => (host, ""),
                t => (host, t.strip_prefix(':').ok_or_else(bad_port)?),
            }
        } else {
            match hostport.split_once(':') {
                Some((h, p)) if !p.contains(':') => (h, p),
                Some(_) => return Err("an IPv6 host needs brackets, like http://[::1]:3000/".into()),
                None => (hostport, ""),
            }
        };
        if host.is_empty() {
            return Err("the address has no host".into());
        }
        let port = match port {
            "" => None,
            p if p.bytes().all(|b| b.is_ascii_digit()) => Some(p.parse::<u16>().ok().filter(|&p| p != 0).ok_or_else(bad_port)?),
            _ => return Err(bad_port()),
        };
        Ok(Self { scheme, userinfo, host, port, rest })
    }

    /// Names this PC itself: the phone can't reach it as written.
    pub fn is_local(&self) -> bool {
        let host = self.host.to_ascii_lowercase();
        ["localhost", "127.0.0.1", "0.0.0.0", "[::1]", "[::]"].contains(&host.as_str())
    }

    /// The port a connection goes to.
    pub fn port(&self) -> u16 {
        self.port.unwrap_or(if self.scheme == "https" { 443 } else { 80 })
    }

    /// The same address on `ip` instead (with a path, at least "/").
    pub fn with_host(&self, ip: Ipv4Addr) -> String {
        let port = self.port.map(|p| format!(":{p}")).unwrap_or_default();
        let slash = if self.rest.starts_with('/') { "" } else { "/" };
        format!("{}://{}{ip}{port}{slash}{}", self.scheme, self.userinfo, self.rest)
    }
}

/// Who listens on the dev server's port, as the phone would see it.
#[derive(Debug, PartialEq)]
pub enum Listening {
    Nobody,
    /// Only on 127.0.0.1 / ::1: not reachable from the network.
    LoopbackOnly,
    /// On all addresses, or on one of this PC's network addresses.
    Reachable,
}

pub fn classify(addrs: &[IpAddr]) -> Listening {
    let loopback = |a: &IpAddr| match a {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback()),
    };
    if addrs.is_empty() {
        Listening::Nobody
    } else if addrs.iter().all(loopback) {
        Listening::LoopbackOnly
    } else {
        Listening::Reachable
    }
}

/// Why opening a dev server on `port` would fail, if it would.
pub fn listening_problem(listening: Listening, port: u16) -> Option<String> {
    match listening {
        Listening::Nobody => Some(format!("nothing listens on port {port} on this PC")),
        Listening::LoopbackOnly => Some(format!(
            "the server on port {port} listens only on localhost. Start it on all interfaces (e.g. --host 0.0.0.0)"
        )),
        Listening::Reachable => None,
    }
}

/// This PC's IPv4 address that reaches `peer` (the address the system
/// would send from: a UDP socket is connected, nothing is sent).
fn local_ipv4_toward(peer: SocketAddr) -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect(peer).ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_unspecified() && !ip.is_loopback() => Some(ip),
        _ => None,
    }
}

/// The address the phone can reach this PC on: toward the phone when its
/// Wi-Fi address is known, otherwise the default route's.
pub fn lan_ipv4(phone: Option<IpAddr>) -> Option<Ipv4Addr> {
    phone
        .and_then(|ip| local_ipv4_toward(SocketAddr::new(ip, 9)))
        .or_else(|| local_ipv4_toward(SocketAddr::from(([1, 1, 1, 1], 53))))
}

/// `open`'s other kind of target: an app's bundle id
/// (`com.apple.mobilesafari`): dot-separated words of letters, digits, '-'.
pub fn is_bundle_id(s: &str) -> bool {
    let parts: Vec<&str> = s.split('.').collect();
    parts.len() >= 2
        && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv6Addr;

    const LAN: Ipv4Addr = Ipv4Addr::new(192, 168, 1, 20);

    fn rewrite(url: &str) -> Result<Option<String>, String> {
        let a = WebAddress::parse(url)?;
        Ok(a.is_local().then(|| a.with_host(LAN)))
    }

    #[test]
    fn local_hosts_become_the_lan_address() {
        for host in ["localhost", "LocalHost", "127.0.0.1", "[::1]", "0.0.0.0", "[::]"] {
            assert_eq!(rewrite(&format!("http://{host}:3000/")).unwrap().as_deref(), Some("http://192.168.1.20:3000/"), "{host}");
        }
    }

    #[test]
    fn ports_paths_and_queries_are_kept() {
        assert_eq!(rewrite("http://localhost:5173/app/x?y=1&z=%20#top").unwrap().unwrap(), "http://192.168.1.20:5173/app/x?y=1&z=%20#top");
        assert_eq!(rewrite("http://localhost").unwrap().unwrap(), "http://192.168.1.20/");
        assert_eq!(rewrite("http://localhost:8080?q=1").unwrap().unwrap(), "http://192.168.1.20:8080/?q=1");
        assert_eq!(rewrite("http://localhost#frag").unwrap().unwrap(), "http://192.168.1.20/#frag");
        assert_eq!(rewrite("http://user:pw@localhost:3000/a").unwrap().unwrap(), "http://user:pw@192.168.1.20:3000/a");
        assert_eq!(rewrite("HTTPS://[::1]:8443/").unwrap().unwrap(), "https://192.168.1.20:8443/");
    }

    #[test]
    fn default_ports_follow_the_scheme() {
        assert_eq!(WebAddress::parse("http://localhost/").unwrap().port(), 80);
        assert_eq!(WebAddress::parse("https://localhost/").unwrap().port(), 443);
        assert_eq!(WebAddress::parse("https://localhost:3000/").unwrap().port(), 3000);
        assert_eq!(WebAddress::parse("http://localhost:/").unwrap().port(), 80);
    }

    #[test]
    fn other_hosts_are_left_alone() {
        for url in ["https://example.com/", "http://192.168.1.5:3000/x", "http://[fe80::1]:80/", "http://my-pc.local:3000", "http://127.0.0.2/"] {
            assert_eq!(rewrite(url).unwrap(), None, "{url}");
        }
    }

    #[test]
    fn bad_addresses_are_refused() {
        for url in [
            "ftp://localhost/", "file:///C:/x", "javascript:alert(1)", "localhost:3000", "", "http://",
            "http:///path", "http://localhost:abc/", "http://localhost:70000/", "http://localhost:0/",
            "http://::1:3000/", "http://[::1/", "http://[zz]/", "http://local host/", "http://localhost/\nx",
        ] {
            assert!(WebAddress::parse(url).is_err(), "{url:?}");
        }
    }

    #[test]
    fn listeners_are_classified() {
        let v4 = |a, b, c, d| IpAddr::V4(Ipv4Addr::new(a, b, c, d));
        assert_eq!(classify(&[]), Listening::Nobody);
        assert_eq!(classify(&[v4(127, 0, 0, 1)]), Listening::LoopbackOnly);
        assert_eq!(classify(&[v4(127, 0, 0, 1), IpAddr::V6(Ipv6Addr::LOCALHOST)]), Listening::LoopbackOnly);
        assert_eq!(classify(&[IpAddr::V6(Ipv4Addr::LOCALHOST.to_ipv6_mapped())]), Listening::LoopbackOnly);
        assert_eq!(classify(&[v4(0, 0, 0, 0)]), Listening::Reachable);
        assert_eq!(classify(&[IpAddr::V6(Ipv6Addr::UNSPECIFIED)]), Listening::Reachable);
        assert_eq!(classify(&[v4(127, 0, 0, 1), v4(192, 168, 1, 20)]), Listening::Reachable);
        assert_eq!(listening_problem(Listening::Nobody, 3000).unwrap(), "nothing listens on port 3000 on this PC");
        assert_eq!(
            listening_problem(Listening::LoopbackOnly, 3000).unwrap(),
            "the server on port 3000 listens only on localhost. Start it on all interfaces (e.g. --host 0.0.0.0)"
        );
        assert_eq!(listening_problem(Listening::Reachable, 3000), None);
    }

    #[test]
    fn bundle_ids_are_told_from_addresses() {
        for id in ["com.apple.mobilesafari", "com.example.my-app", "a.b"] {
            assert!(is_bundle_id(id), "{id}");
        }
        for not in ["Safari", "localhost:3000", "http://x.y/", "com..apple", ".com.apple", "com.apple.", "com.äpple.x", ""] {
            assert!(!is_bundle_id(not), "{not}");
        }
    }

    #[test]
    fn a_lan_address_is_never_loopback() {
        if let Some(ip) = lan_ipv4(None) {
            assert!(!ip.is_loopback() && !ip.is_unspecified());
        }
        // Toward loopback there is no network address: the default route's
        // is used instead.
        assert_eq!(lan_ipv4(Some(IpAddr::V4(Ipv4Addr::LOCALHOST))), lan_ipv4(None));
    }
}
