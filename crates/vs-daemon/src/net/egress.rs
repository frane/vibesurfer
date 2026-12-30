//! Egress policy for sessions opened over the network (`vs serve --http`).
//!
//! A remote session must not reach loopback, private networks or cloud
//! metadata, whatever URL, redirect or DNS answer it is given. Every
//! upstream connection the daemon makes for such a session goes through
//! [`connect`]: it resolves the name once, drops every address in the
//! deny set and connects to an address it checked. There is no second
//! lookup, so a DNS answer that changes between check and connect
//! (rebinding) has nothing to change.
//!
//! Addresses are normalised first: IPv4-mapped (`::ffff:a.b.c.d`),
//! IPv4-compatible (`::a.b.c.d`), NAT64 (`64:ff9b::/96`), 6to4
//! (`2002::/16`) and Teredo (`2001::/32`) forms are checked as the IPv4
//! address they carry.

use std::fmt;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, ToSocketAddrs};
use std::time::Duration;

/// An address range, `addr/prefix`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cidr {
    addr: IpAddr,
    prefix: u8,
}

impl Cidr {
    /// Parse `a.b.c.d/n`, `x::y/n`, or a bare address (a single host).
    pub fn parse(s: &str) -> Result<Self, String> {
        let (a, p) = match s.split_once('/') {
            Some((a, p)) => (a, Some(p)),
            None => (s, None),
        };
        let addr: IpAddr = a
            .trim()
            .parse()
            .map_err(|_| format!("bad address in {s:?}"))?;
        let max = if addr.is_ipv4() { 32 } else { 128 };
        let prefix = match p {
            Some(p) => p
                .trim()
                .parse::<u8>()
                .ok()
                .filter(|n| *n <= max)
                .ok_or_else(|| format!("bad prefix in {s:?}"))?,
            None => max,
        };
        Ok(Self { addr, prefix })
    }

    #[must_use]
    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, ip) {
            (IpAddr::V4(net), IpAddr::V4(ip)) => {
                let mask = u32::MAX
                    .checked_shl(32 - u32::from(self.prefix))
                    .unwrap_or(0);
                u32::from(net) & mask == u32::from(ip) & mask
            }
            (IpAddr::V6(net), IpAddr::V6(ip)) => {
                let mask = u128::MAX
                    .checked_shl(128 - u32::from(self.prefix))
                    .unwrap_or(0);
                u128::from(net) & mask == u128::from(ip) & mask
            }
            _ => false,
        }
    }
}

impl fmt::Display for Cidr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.addr, self.prefix)
    }
}

/// The ranges no remote session may reach, with the class reported
/// when one is hit.
const DENY: &[(&str, &str)] = &[
    ("0.0.0.0/8", "unspecified"),
    ("127.0.0.0/8", "loopback"),
    ("10.0.0.0/8", "private"),
    ("100.64.0.0/10", "cgnat"),
    ("169.254.0.0/16", "link-local"),
    ("172.16.0.0/12", "private"),
    ("192.0.0.0/24", "special"),
    ("192.168.0.0/16", "private"),
    ("198.18.0.0/15", "benchmark"),
    ("224.0.0.0/4", "multicast"),
    ("240.0.0.0/4", "reserved"),
    ("::/128", "unspecified"),
    ("::1/128", "loopback"),
    ("fc00::/7", "private"),
    ("fe80::/10", "link-local"),
    ("ff00::/8", "multicast"),
];

/// Cloud metadata endpoints, reported as `metadata` rather than by
/// their range so a refusal in the log says what was tried.
const METADATA: &[&str] = &["169.254.169.254", "100.100.100.200", "fd00:ec2::254"];

/// What a remote session may connect to.
#[derive(Debug, Clone)]
pub struct Policy {
    deny: Vec<(Cidr, String)>,
    allow: Vec<Cidr>,
    allow_hosts: Vec<String>,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            deny: DENY
                .iter()
                .map(|(c, class)| (Cidr::parse(c).expect("static cidr"), (*class).to_string()))
                .collect(),
            allow: Vec::new(),
            allow_hosts: Vec::new(),
        }
    }
}

/// A connection the policy refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blocked {
    pub host: String,
    pub addr: IpAddr,
    pub class: String,
}

impl fmt::Display for Blocked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "egress blocked: {} ({}, {})",
            self.host, self.addr, self.class
        )
    }
}

impl Policy {
    /// Add a range to refuse (`--egress-deny`).
    pub fn deny(&mut self, cidr: Cidr) {
        self.deny.push((cidr, "denied".into()));
    }

    /// Open a range despite the deny set (`--egress-allow <cidr>`).
    pub fn allow(&mut self, cidr: Cidr) {
        self.allow.push(cidr);
    }

    /// Open one host name despite the deny set (`--egress-allow <host>`).
    /// Matches the name the request used, case-insensitively.
    pub fn allow_host(&mut self, host: &str) {
        self.allow_hosts.push(host.trim().to_ascii_lowercase());
    }

    /// Add `--egress-allow` / `--egress-deny` style entries: a CIDR or
    /// bare address goes to the ranges, anything else is a host name.
    pub fn allow_entry(&mut self, entry: &str) {
        match Cidr::parse(entry) {
            Ok(c) => self.allow(c),
            Err(_) => self.allow_host(entry),
        }
    }

    /// The class `ip` is refused under, or `None` when it may be reached.
    #[must_use]
    pub fn check(&self, host: &str, ip: IpAddr) -> Option<String> {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        if self.allow_hosts.contains(&host) {
            return None;
        }
        let ip = normalise(ip);
        if self.allow.iter().any(|c| c.contains(ip)) {
            return None;
        }
        if METADATA
            .iter()
            .any(|m| m.parse::<IpAddr>().ok() == Some(ip))
        {
            return Some("metadata".into());
        }
        self.deny
            .iter()
            .find(|(c, _)| c.contains(ip))
            .map(|(_, class)| class.clone())
    }

    /// Resolve `host` and keep the addresses the policy allows. An
    /// error names the first refused address when every one was refused.
    pub fn resolve(&self, host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
        let bare = host.trim_start_matches('[').trim_end_matches(']');
        let addrs: Vec<SocketAddr> = match bare.parse::<IpAddr>() {
            Ok(ip) => vec![SocketAddr::new(ip, port)],
            Err(_) => (bare, port).to_socket_addrs()?.collect(),
        };
        let mut blocked = None;
        let mut ok = Vec::new();
        for a in addrs {
            match self.check(bare, a.ip()) {
                None => ok.push(a),
                Some(class) => {
                    blocked.get_or_insert(Blocked {
                        host: bare.to_string(),
                        addr: a.ip(),
                        class,
                    });
                }
            }
        }
        if ok.is_empty() {
            return Err(match blocked {
                Some(b) => blocked_error(&b),
                None => io::Error::new(io::ErrorKind::NotFound, format!("cannot resolve {host}")),
            });
        }
        Ok(ok)
    }
}

/// `io::Error` carrying a [`Blocked`]; [`blocked_of`] gets it back.
fn blocked_error(b: &Blocked) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, BlockedError(b.clone()))
}

#[derive(Debug)]
struct BlockedError(Blocked);

impl fmt::Display for BlockedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for BlockedError {}

/// The refusal behind `e`, if the policy caused it.
#[must_use]
pub fn blocked_of(e: &io::Error) -> Option<&Blocked> {
    e.get_ref()
        .and_then(|inner| inner.downcast_ref::<BlockedError>())
        .map(|b| &b.0)
}

/// Resolve and connect. With a policy, only to addresses it allows;
/// without one (local sessions), to whatever the name resolves to.
pub fn connect(
    host: &str,
    port: u16,
    policy: Option<&Policy>,
    timeout: Duration,
) -> io::Result<TcpStream> {
    let addrs: Vec<SocketAddr> = if let Some(p) = policy {
        p.resolve(host, port)?
    } else {
        let lower = host.to_ascii_lowercase();
        // WebKit on macOS only proxies loopback servers under a
        // `*.localhost` name, which system resolvers do not always map.
        // Remote sessions never get here (loopback is denied).
        let host = if lower == "localhost" || lower.ends_with(".localhost") {
            "127.0.0.1"
        } else {
            host.trim_start_matches('[').trim_end_matches(']')
        };
        (host, port).to_socket_addrs()?.collect()
    };
    let mut last = io::Error::new(io::ErrorKind::NotFound, format!("cannot resolve {host}"));
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(s) => return Ok(s),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// The address `ip` stands for: the IPv4 address inside the IPv6 forms
/// that carry one, `ip` itself otherwise.
#[must_use]
pub fn normalise(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(_) => ip,
        IpAddr::V6(v6) => embedded_v4(v6).map_or(ip, IpAddr::V4),
    }
}

fn embedded_v4(v6: Ipv6Addr) -> Option<Ipv4Addr> {
    let s = v6.segments();
    let low = || Ipv4Addr::new((s[6] >> 8) as u8, s[6] as u8, (s[7] >> 8) as u8, s[7] as u8);
    // ::ffff:a.b.c.d (mapped) and ::a.b.c.d (compatible, deprecated).
    if s[..5] == [0; 5] && (s[5] == 0xffff || (s[5] == 0 && (s[6] != 0 || s[7] > 1))) {
        return Some(low());
    }
    // NAT64 well-known prefix 64:ff9b::/96, and the local-use 64:ff9b:1::/48.
    if s[0] == 0x64 && s[1] == 0xff9b && (s[2..6] == [0; 4] || s[2] == 1) {
        return Some(low());
    }
    // 6to4: 2002:AABB:CCDD::/48 carries AA.BB.CC.DD.
    if s[0] == 0x2002 {
        return Some(Ipv4Addr::new(
            (s[1] >> 8) as u8,
            s[1] as u8,
            (s[2] >> 8) as u8,
            s[2] as u8,
        ));
    }
    // Teredo: 2001:0::/32, client address is the last 32 bits inverted.
    if s[0] == 0x2001 && s[1] == 0 {
        let x = !((u32::from(s[6]) << 16) | u32::from(s[7]));
        return Some(Ipv4Addr::from(x));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn class(ip: &str) -> Option<String> {
        Policy::default().check("h", ip.parse().unwrap())
    }

    #[test]
    fn public_addresses_pass() {
        for ip in [
            "1.1.1.1",
            "93.184.216.34",
            "2606:4700:4700::1111",
            "8.8.8.8",
        ] {
            assert_eq!(class(ip), None, "{ip}");
        }
    }

    #[test]
    fn private_and_special_ranges_are_refused() {
        for (ip, want) in [
            ("127.0.0.1", "loopback"),
            ("127.255.0.9", "loopback"),
            ("0.0.0.0", "unspecified"),
            ("10.1.2.3", "private"),
            ("172.16.0.1", "private"),
            ("172.31.255.255", "private"),
            ("192.168.1.1", "private"),
            ("100.64.0.1", "cgnat"),
            ("169.254.1.1", "link-local"),
            ("224.0.0.1", "multicast"),
            ("255.255.255.255", "reserved"),
            ("::1", "loopback"),
            ("::", "unspecified"),
            ("fd12::1", "private"),
            ("fe80::1", "link-local"),
            ("ff02::1", "multicast"),
        ] {
            assert_eq!(class(ip).as_deref(), Some(want), "{ip}");
        }
        assert_eq!(class("172.32.0.1"), None);
        assert_eq!(class("100.128.0.1"), None);
    }

    #[test]
    fn metadata_is_named() {
        for ip in [
            "169.254.169.254",
            "100.100.100.200",
            "fd00:ec2::254",
            "::ffff:169.254.169.254",
            "::ffff:a9fe:a9fe",
        ] {
            assert_eq!(class(ip).as_deref(), Some("metadata"), "{ip}");
        }
    }

    #[test]
    fn embedded_ipv4_forms_are_checked_as_ipv4() {
        for ip in [
            "::ffff:127.0.0.1",
            "::127.0.0.1",
            "64:ff9b::7f00:1",
            "64:ff9b:1::a00:1",
            "2002:7f00:1::",
            "2002:a9fe:a9fe::1",
        ] {
            assert!(class(ip).is_some(), "{ip} passed");
        }
        // Teredo client 10.0.0.1 is stored inverted: !0x0a000001.
        let teredo = format!("2001:0:4136:e378:8000:63bf:{:x}:{:x}", 0xf5ff, 0xfffe);
        assert_eq!(class(&teredo).as_deref(), Some("private"));
        // A mapped public address stays public.
        assert_eq!(class("::ffff:1.1.1.1"), None);
    }

    #[test]
    fn allow_and_deny_entries() {
        let mut p = Policy::default();
        p.allow_entry("10.9.0.0/16");
        p.allow_entry("Internal.Example");
        p.deny(Cidr::parse("203.0.113.0/24").unwrap());
        assert_eq!(p.check("x", "10.9.1.1".parse().unwrap()), None);
        assert!(p.check("x", "10.8.1.1".parse().unwrap()).is_some());
        assert_eq!(
            p.check("internal.example.", "10.1.1.1".parse().unwrap()),
            None
        );
        assert_eq!(
            p.check("x", "203.0.113.5".parse().unwrap()).as_deref(),
            Some("denied")
        );
    }

    #[test]
    fn cidr_parsing() {
        assert!(Cidr::parse("10.0.0.0/33").is_err());
        assert!(Cidr::parse("nope/8").is_err());
        assert!(Cidr::parse("::/0")
            .unwrap()
            .contains("2001:db8::1".parse().unwrap()));
        assert!(Cidr::parse("0.0.0.0/0")
            .unwrap()
            .contains("8.8.8.8".parse().unwrap()));
        assert!(!Cidr::parse("0.0.0.0/0")
            .unwrap()
            .contains("::1".parse().unwrap()));
    }

    #[test]
    fn resolve_refuses_literals_and_names_the_class() {
        let p = Policy::default();
        let e = p.resolve("169.254.169.254", 80).unwrap_err();
        let b = blocked_of(&e).expect("blocked");
        assert_eq!(b.class, "metadata");
        let e = p.resolve("[::1]", 80).unwrap_err();
        assert_eq!(blocked_of(&e).unwrap().class, "loopback");
        let e = p.resolve("localhost", 80).unwrap_err();
        assert_eq!(blocked_of(&e).unwrap().class, "loopback");
    }

    #[test]
    fn connect_with_policy_never_reaches_loopback() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let p = Policy::default();
        let e = connect("127.0.0.1", port, Some(&p), Duration::from_secs(1)).unwrap_err();
        assert!(blocked_of(&e).is_some());
        // Without a policy (local sessions) it connects as before.
        connect("127.0.0.1", port, None, Duration::from_secs(1)).unwrap();
    }
}
