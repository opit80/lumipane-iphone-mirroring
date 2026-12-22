//! Linux LAN discovery and scoped endpoints. No privileged SO_BINDTODEVICE:
//! mDNS selects multicast interfaces; IPv6 sin6_scope_id selects the link.

use std::{
    ffi::{CString, c_char, c_int, c_uint, c_void},
    fmt, io,
    net::{IpAddr, SocketAddr, SocketAddrV6},
    os::fd::AsRawFd,
    str::FromStr,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail};
use mdns_sd::{IfKind, IfPredicate, ScopedIp, ServiceDaemon, ServiceEvent};

use super::{Paired, PeerDevice, SERVICE_TYPE};

pub(super) const DISCOVERY_HELP: &str = "Wi-Fi discovery: allow mDNS/UDP 5353 in the active firewalld zone or ufw. Check same LAN, unlocked phone and Avahi disallow-other-stacks=no";
const CONNECT_LIMIT: Duration = Duration::from_secs(5);

unsafe extern "C" {
    fn if_nametoindex(ifname: *const c_char) -> c_uint;
    fn setsockopt(fd: c_int, level: c_int, name: c_int, value: *const c_void, len: c_uint)
    -> c_int;
}

pub(super) fn hostname() -> String {
    // HOSTNAME is often a shell variable, not exported by a desktop launcher.
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .or_else(|| std::env::var("HOSTNAME").ok())
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "linux".into())
}

fn interface_index(name: &str) -> Option<u32> {
    let name = CString::new(name).ok()?;
    // SAFETY: CString supplies a valid NUL-terminated name for the call.
    let index = unsafe { if_nametoindex(name.as_ptr()) };
    (index != 0).then_some(index)
}

fn scoped_socket(
    text: &str,
    port: u16,
    resolve: impl FnOnce(&str) -> Option<u32>,
) -> Result<SocketAddr> {
    let (ip, zone) = match text.split_once('%') {
        Some((ip, zone)) => (ip.parse::<IpAddr>()?, Some(zone)),
        None => (text.parse::<IpAddr>()?, None),
    };
    let scope = match zone {
        Some(zone) if !zone.is_empty() && !zone.contains('%') => {
            let index = if zone.bytes().all(|c| c.is_ascii_digit()) {
                zone.parse::<u32>().ok()
            } else {
                resolve(zone)
            };
            index
                .filter(|index| *index != 0)
                .context("unknown or invalid IPv6 scope")?
        }
        Some(_) => bail!("empty or invalid IPv6 scope"),
        None => 0,
    };
    match ip {
        IpAddr::V4(_) if zone.is_some() => bail!("IPv4 does not accept an IPv6 scope"),
        IpAddr::V4(_) => Ok(SocketAddr::new(ip, port)),
        IpAddr::V6(ip) => {
            if ip.is_unicast_link_local() && scope == 0 {
                bail!("IPv6 link-local address requires an interface scope");
            }
            Ok(SocketAddrV6::new(ip, port, 0, scope).into())
        }
    }
}

/// All authenticated discovery candidates. Port is supplied by RemotePairing;
/// IPv6 scope remains attached through media, service lanes and panel probes.
#[derive(Debug, Clone)]
pub struct Address(Vec<SocketAddr>);

impl FromStr for Address {
    type Err = anyhow::Error;
    fn from_str(text: &str) -> Result<Self> {
        Ok(Self(vec![scoped_socket(text, 0, interface_index)?]))
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, addr) in self.0.iter().enumerate() {
            if i != 0 {
                f.write_str(", ")?;
            }
            match addr {
                SocketAddr::V6(ip) if ip.scope_id() != 0 => {
                    write!(f, "{}%{}", ip.ip(), ip.scope_id())?
                }
                _ => write!(f, "{}", addr.ip())?,
            }
        }
        Ok(())
    }
}

fn lan_interface(name: &str) -> bool {
    // Keep ordinary Ethernet/Wi-Fi, bonds and LAN bridges (e.g. br0). Reject
    // known container/VPN interfaces; unfamiliar names remain usable in VMs.
    !name.is_empty()
        && name != "lo"
        && !name.strip_prefix("br-").is_some_and(|suffix| {
            suffix.len() == 12 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
        && ![
            "docker",
            "virbr",
            "veth",
            "tailscale",
            "tun",
            "tap",
            "wg",
            "dummy",
            "sit",
            "ip6tnl",
            "gre",
            "ip6gre",
            "erspan",
            "ifb",
            "zt",
        ]
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

fn usable(ip: IpAddr) -> bool {
    !ip.is_unspecified()
        && !ip.is_loopback()
        && !ip.is_multicast()
        && !matches!(ip, IpAddr::V4(ip) if ip.is_broadcast())
}

fn preference(addr: &SocketAddr) -> u8 {
    match addr.ip() {
        IpAddr::V4(ip) if !ip.is_link_local() => 0,
        IpAddr::V6(ip) if !ip.is_unicast_link_local() => 1,
        IpAddr::V6(_) => 2,
        IpAddr::V4(_) => 3,
    }
}

fn mdns_v6(
    ip: std::net::Ipv6Addr,
    id: &mdns_sd::InterfaceId,
    resolve: impl FnOnce(&str) -> Option<u32>,
) -> Option<SocketAddr> {
    if !lan_interface(&id.name) {
        return None;
    }
    if ip.is_unicast_link_local() {
        // Resolve the Linux name against the current namespace; a cached or
        // Windows interface index is not a portable identifier for this link.
        scoped_socket(&format!("{ip}%{}", id.name), 0, resolve).ok()
    } else {
        Some(SocketAddr::new(IpAddr::V6(ip), 0))
    }
}

impl Address {
    fn extend(&mut self, addresses: impl IntoIterator<Item = SocketAddr>) {
        self.0
            .extend(addresses.into_iter().filter(|addr| usable(addr.ip())));
        self.0
            .sort_unstable_by_key(|addr| (preference(addr), *addr));
        // Same IPv4 seen on multiple links is one routable endpoint; the same
        // IPv6 link-local on two links must retain two distinct scope IDs.
        self.0.dedup();
    }

    fn from_mdns(service: &mdns_sd::ResolvedService) -> Self {
        let mut addresses = Self(Vec::new());
        addresses.extend(service.get_addresses().iter().filter_map(|ip| {
            match ip {
                ScopedIp::V4(ip) => ip
                    .interface_ids()
                    .iter()
                    .any(|id| lan_interface(&id.name))
                    .then(|| SocketAddr::new(IpAddr::V4(*ip.addr()), 0)),
                ScopedIp::V6(ip) => mdns_v6(*ip.addr(), ip.scope_id(), interface_index),
                _ => None,
            }
        }));
        addresses
    }
}

struct Browser(ServiceDaemon);

impl Browser {
    fn new() -> Result<Self> {
        let browser = Self(ServiceDaemon::new().context(DISCOVERY_HELP)?);
        // mdns-sd 0.21.5 already sets SO_REUSEADDR + SO_REUSEPORT on Linux,
        // with multicast loopback enabled for both families. Avahi can coexist
        // unless configured with disallow-other-stacks=yes.
        browser
            .0
            .disable_interface(IfKind::Predicate(IfPredicate::new(|interface| {
                !lan_interface(&interface.name) || interface.is_loopback() || interface.is_p2p
            })))
            .context(DISCOVERY_HELP)?;
        Ok(browser)
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        let _ = self.0.stop_browse(SERVICE_TYPE);
        let _ = self.0.shutdown();
    }
}

pub fn discover(paired: &[Paired], timeout: Duration) -> Result<Option<(Address, u16, usize)>> {
    let mdns = Browser::new()?;
    let monitor = mdns.0.monitor().context(DISCOVERY_HELP)?;
    let rx = mdns.0.browse(SERVICE_TYPE).context(DISCOVERY_HELP)?;
    let deadline = Instant::now() + timeout;
    let mut collect_until = deadline;
    let mut found: Option<(String, Address, u16, usize)> = None;
    loop {
        for event in monitor.try_iter() {
            if let mdns_sd::DaemonEvent::Error(error) = event {
                // One family/interface may fail while another works. Keep
                // browsing, but retain actionable diagnostics in the log.
                tracing::warn!(%error, "{DISCOVERY_HELP}");
            }
        }
        let left = collect_until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let ev = match rx.recv_timeout(left.min(Duration::from_millis(100))) {
            Ok(ev) => ev,
            Err(mdns_sd::RecvTimeoutError::Timeout) => continue,
            Err(error) => return Err(anyhow!(error).context(DISCOVERY_HELP)),
        };
        let ServiceEvent::ServiceResolved(service) = ev else {
            continue;
        };
        let (Some(identifier), Some(tag)) = (
            service.get_property_val_str("identifier"),
            service.get_property_val_str("authTag"),
        ) else {
            continue;
        };
        let Some(idx) = paired.iter().position(|p| {
            p.record
                .alt_irk()
                .is_some_and(|irk| PeerDevice::validate_auth_tag(irk, identifier, tag))
        }) else {
            continue;
        };
        let addresses = Address::from_mdns(&service);
        if addresses.0.is_empty() || service.get_port() == 0 {
            continue;
        }
        if let Some((name, current, port, chosen)) = &mut found {
            if *chosen == idx && *port == service.get_port() && name == service.get_fullname() {
                current.extend(addresses.0);
            }
        } else {
            // Allow answers from other links/families to join the candidate
            // list. Do not extend this deadline on duplicate responses.
            collect_until = deadline.min(Instant::now() + Duration::from_millis(250));
            found = Some((
                service.get_fullname().into(),
                addresses,
                service.get_port(),
                idx,
            ));
        }
    }
    Ok(found.map(|(_, addresses, port, idx)| (addresses, port, idx)))
}

pub(super) async fn tcp(addr: SocketAddr) -> Result<tokio::net::TcpStream> {
    let socket = if addr.is_ipv4() {
        tokio::net::TcpSocket::new_v4()?
    } else {
        tokio::net::TcpSocket::new_v6()?
    };
    socket.set_keepalive(true)?;
    // Linux defaults wait two hours before probing. Detect dead *idle* peers
    // in about 45 s: idle 30 s, three probes 5 s apart. Active retransmissions
    // still follow the kernel's TCP retry policy. No root capability needed.
    for (option, value) in [(4, 30 as c_int), (5, 5), (6, 3)] {
        // Linux UAPI: IPPROTO_TCP=6, TCP_KEEPIDLE/KEEPINTVL/KEEPCNT=4/5/6.
        // SAFETY: live socket fd and a valid c_int pointer of the stated size.
        let result = unsafe {
            setsockopt(
                socket.as_raw_fd(),
                6,
                option,
                (&value as *const c_int).cast(),
                std::mem::size_of::<c_int>() as c_uint,
            )
        };
        if result != 0 {
            return Err(io::Error::last_os_error()).context("Wi-Fi TCP keepalive");
        }
    }
    let stream = tokio::time::timeout(CONNECT_LIMIT, socket.connect(addr))
        .await
        .with_context(|| format!("timed out connecting to {addr}"))?
        .with_context(|| format!("connect to {addr}: check LAN route and firewall"))?;
    stream.set_nodelay(true)?;
    Ok(stream)
}

async fn race_candidates<T, F, Fut>(
    addresses: &Address,
    port: u16,
    connect: F,
) -> Result<(T, SocketAddr)>
where
    T: Send + 'static,
    F: Fn(SocketAddr) -> Fut + Clone + Send + 'static,
    Fut: std::future::Future<Output = Result<T>> + Send,
{
    let mut tasks = tokio::task::JoinSet::new();
    for (i, mut addr) in addresses.0.iter().copied().enumerate() {
        addr.set_port(port);
        let connect = connect.clone();
        tasks.spawn(async move {
            // Stagger rather than let a blackholed IPv4 route starve IPv6.
            tokio::time::sleep(Duration::from_millis(
                (i as u64).saturating_mul(200).min(1000),
            ))
            .await;
            connect(addr).await.map(|stream| (stream, addr))
        });
    }
    let result = tokio::time::timeout(CONNECT_LIMIT, async {
        let mut last = anyhow!("no usable Wi-Fi address");
        while let Some(result) = tasks.join_next().await {
            match result {
                Ok(Ok(connected)) => return Ok(connected),
                Ok(Err(error)) => last = error,
                Err(error) => last = error.into(),
            }
        }
        Err(last)
    })
    .await;
    // Dropping JoinSet cancels the losing TCP attempts, including on timeout.
    result.context("Wi-Fi TCP connect timed out (check LAN route/firewall)")?
}

pub(crate) async fn connect(
    addresses: &Address,
    port: u16,
) -> Result<(tokio::net::TcpStream, SocketAddr)> {
    race_candidates(addresses, port, tcp).await
}

pub(crate) fn linux_discovery_help() -> &'static str {
    DISCOVERY_HELP
}
pub(crate) async fn probe(ip: &Address, port: u16) -> Result<()> {
    connect(ip, port).await.map(|_| ())
}
pub(super) async fn pairing_stream(
    ip: &Address,
    port: u16,
) -> Result<(Box<dyn idevice::ReadWrite>, SocketAddr)> {
    let (stream, peer) = connect(ip, port).await?;
    Ok((Box::new(stream), peer))
}
pub(super) async fn listener_stream(
    mut peer: SocketAddr,
    listener: u16,
) -> Result<tokio::net::TcpStream> {
    // Keep the verified candidate and IPv6 scope for createListener's TLS lane.
    peer.set_port(listener);
    super::tcp(peer).await
}

use super::{media_tunnel, ms, open_transport};
use crate::conn::Tunnel;
use idevice::{
    ReadWrite,
    remote_pairing::{
        RemotePairingClient, RpPairingFile, RpPairingSocket, connect_tls_psk_tunnel_native,
    },
};

pub async fn open_tunnel(ip: Address, port: u16, record: &mut RpPairingFile) -> Result<Tunnel> {
    Ok(media_tunnel(open_service_tunnel(ip, port, record).await?))
}

pub(crate) async fn open_service_tunnel(
    ip: Address,
    port: u16,
    record: &mut RpPairingFile,
) -> Result<(Tunnel, crate::conn::TransportGuard)> {
    super::check_pairing(record)?;
    let who = super::expected_identity(record)?;
    let mut timings = Vec::new();
    let t = Instant::now();
    let (stream, peer) = pairing_stream(&ip, port).await?;
    let (socket, response) = super::Observed::new(RpPairingSocket::new(stream));
    let transcript = socket.transcript();
    let mut client = RemotePairingClient::new(socket, &super::hostname());
    client
        .attempt_pair_verify()
        .await
        .map_err(|error| super::pair_verify_error(record, *response.lock().unwrap(), error))?;
    client
        .validate_pairing(record)
        .await
        .map_err(|error| super::pair_verify_error(record, *response.lock().unwrap(), error))?;
    // `encryption_key()` is now the X25519 shared secret of this exchange.
    super::prove_identity(&transcript, client.encryption_key(), &who, &ip)?;
    super::accepted(record);
    timings.push(("pair-verify over Wi-Fi", ms(t)));

    let t = Instant::now();
    let listener = client
        .create_tcp_listener()
        .await
        .context("createListener")?;
    let key = client.encryption_key().to_vec();
    let tls = listener_stream(peer, listener).await?;
    let tunnel = connect_tls_psk_tunnel_native(tls, &key)
        .await
        .context("TLS-PSK tunnel")?;
    timings.push(("TLS-PSK CDTunnel handshake", ms(t)));

    let info = tunnel.info.clone();
    let our_ip: std::net::IpAddr = info.client_address.parse()?;
    let their_ip: std::net::IpAddr = info.server_address.parse()?;
    let mtu = info.mtu;
    let stream: Box<dyn ReadWrite> = Box::new(tunnel.into_inner());
    open_transport(stream, our_ip, their_ip, mtu, info.server_rsd_port, timings).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_names_numeric_ids_and_invalid_scopes() {
        let resolve = |name: &str| (name == "wlan0").then_some(3);
        let named = scoped_socket("fe80::1234%wlan0", 123, resolve).unwrap();
        let numeric = scoped_socket("fe80::1234%3", 123, |_| {
            panic!("numeric scope did name lookup")
        })
        .unwrap();
        assert_eq!(named, numeric);
        assert_eq!(named, "[fe80::1234%3]:123".parse::<SocketAddr>().unwrap());
        for invalid in [
            "fe80::1",
            "fe80::1%0",
            "fe80::1%",
            "fe80::1%missing",
            "fe80::1%3%4",
            "fe80::1%4294967296",
            "192.168.1.1%3",
        ] {
            assert!(scoped_socket(invalid, 123, resolve).is_err(), "{invalid}");
        }
        assert_eq!(
            scoped_socket("fd00::1", 123, resolve).unwrap().ip(),
            "fd00::1".parse::<IpAddr>().unwrap()
        );
        assert!(scoped_socket("fe80::1%bad\0name", 123, interface_index).is_err());
    }

    #[test]
    fn filters_container_vpn_and_loopback_interfaces_but_keeps_lan_bridges() {
        for name in [
            "",
            "lo",
            "docker0",
            "virbr0",
            "tailscale0",
            "vethabc",
            "br-012345abcdef",
            "br-012345ABCDEF",
            "tun0",
            "tap0",
            "wg0",
            "ztabc",
            "dummy0",
        ] {
            assert!(!lan_interface(name), "{name}");
        }
        for name in [
            "wlan0",
            "wlp2s0",
            "eth0",
            "enp3s0",
            "enxabcdef",
            "br0",
            "br-lan",
            "br-home",
            "br-deadbeef",
            "br-012345abcde",
            "br-012345abcdef0",
            "br-012345abcdeg",
            "bond0",
            "my-lan",
        ] {
            assert!(lan_interface(name), "{name}");
        }
    }

    #[test]
    fn address_order_is_stable_deduplicated_and_preserves_distinct_links() {
        let mut addresses = Address(Vec::new());
        let candidates = [
            "[fe80::1%4]:0",
            "169.254.1.1:0",
            "192.168.1.2:0",
            "[fd00::1]:0",
            "[fe80::1%3]:0",
            "192.168.1.2:0",
            "127.0.0.1:0",
            "0.0.0.0:0",
            "224.0.0.251:0",
            "[::1]:0",
            "[ff02::fb]:0",
            "255.255.255.255:0",
        ];
        addresses.extend(candidates.iter().map(|s| s.parse::<SocketAddr>().unwrap()));
        let expected = [
            "192.168.1.2:0",
            "[fd00::1]:0",
            "[fe80::1%3]:0",
            "[fe80::1%4]:0",
            "169.254.1.1:0",
        ];
        assert_eq!(
            addresses.0,
            expected.map(|s| s.parse::<SocketAddr>().unwrap())
        );
    }

    #[test]
    fn mdns_scope_uses_current_linux_interface_and_rejects_virtual_links() {
        let ip = "fe80::1234".parse().unwrap();
        let id = mdns_sd::InterfaceId {
            name: "wlan0".into(),
            index: 99,
        };
        let socket = mdns_v6(ip, &id, |name| (name == "wlan0").then_some(3)).unwrap();
        assert_eq!(socket, "[fe80::1234%3]:0".parse::<SocketAddr>().unwrap());
        assert!(
            mdns_v6(ip, &id, |_| None).is_none(),
            "removed interface must not reuse a cached index"
        );
        let id = mdns_sd::InterfaceId {
            name: "tailscale0".into(),
            index: 3,
        };
        assert!(mdns_v6(ip, &id, |_| panic!("filtered interface did a lookup")).is_none());
    }

    #[test]
    fn mdns_ipv4_keeps_physical_response_and_deduplicates_interfaces() {
        let mut service =
            mdns_sd::ServiceInfo::new(SERVICE_TYPE, "unit", "unit.local.", "", 123, None)
                .unwrap()
                .as_resolved_service();
        let scoped = |addr: &str, name: &str| {
            ScopedIp::V4(mdns_sd::ScopedIpV4::new(
                addr.parse().unwrap(),
                mdns_sd::InterfaceId {
                    name: name.into(),
                    index: 3,
                },
            ))
        };
        service.addresses = [
            scoped("192.168.1.2", "wlan0"),
            scoped("192.168.1.2", "enp1s0"),
            scoped("172.17.0.2", "docker0"),
        ]
        .into_iter()
        .collect();
        assert_eq!(
            Address::from_mdns(&service).0,
            vec!["192.168.1.2:0".parse::<SocketAddr>().unwrap()]
        );
    }

    #[tokio::test]
    async fn unreachable_ipv4_does_not_block_scoped_ipv6_fallback() {
        let addresses = Address(vec![
            "192.168.1.2:0".parse().unwrap(),
            "[fe80::1%3]:0".parse().unwrap(),
        ]);
        let ((), selected) = race_candidates(&addresses, 123, |addr| async move {
            if addr.is_ipv4() {
                std::future::pending::<()>().await;
            }
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(selected, "[fe80::1%3]:123".parse::<SocketAddr>().unwrap());
    }

    #[tokio::test]
    #[ignore = "needs permission to bind and connect Linux loopback TCP sockets; no phone required"]
    async fn linux_tcp_socket_options() {
        unsafe extern "C" {
            fn getsockopt(
                fd: c_int,
                level: c_int,
                name: c_int,
                value: *mut c_void,
                len: *mut c_uint,
            ) -> c_int;
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let stream = tcp(listener.local_addr().unwrap()).await.unwrap();
        assert!(stream.nodelay().unwrap());
        for (level, option, expected) in [(1, 9, 1), (6, 4, 30), (6, 5, 5), (6, 6, 3)] {
            let mut value: c_int = 0;
            let mut len = std::mem::size_of::<c_int>() as c_uint;
            // SAFETY: live socket fd, writable c_int buffer and length pointer.
            assert_eq!(
                unsafe {
                    getsockopt(
                        stream.as_raw_fd(),
                        level,
                        option,
                        (&mut value as *mut c_int).cast(),
                        &mut len,
                    )
                },
                0,
                "{}",
                io::Error::last_os_error()
            );
            assert_eq!(value, expected, "level={level}, option={option}");
        }
    }

    #[test]
    #[ignore = "needs real Linux interfaces and permission to bind multicast UDP 5353; no phone required"]
    fn mdns_scan_and_interface_inventory() {
        let mut count = 0;
        for entry in std::fs::read_dir("/sys/class/net").unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            let index = interface_index(&name).expect("if_nametoindex");
            println!(
                "interface {name}: index={index}, LAN={}",
                lan_interface(&name)
            );
            count += 1;
        }
        assert!(count > 0);
        let browser = Browser::new().unwrap();
        let rx = browser.0.browse(SERVICE_TYPE).unwrap();
        let deadline = Instant::now() + Duration::from_secs(4);
        while Instant::now() < deadline {
            if let Ok(event) = rx.recv_timeout(Duration::from_millis(100)) {
                match event {
                    ServiceEvent::ServiceResolved(service) => println!(
                        "RemotePairing {}: {}:{}",
                        service.get_fullname(),
                        Address::from_mdns(&service),
                        service.get_port()
                    ),
                    ServiceEvent::SearchStarted(_) => println!("mDNS scan started"),
                    _ => {}
                }
            }
        }
        // Empty discovery is expected with no phone, not a firewall diagnosis.
    }

    #[test]
    #[ignore = "needs multicast LAN and UDP 5353 sharing (run with avahi-daemon active); no phone required"]
    fn mdns_shared_port_and_multicast_loopback() {
        const SERVICE: &str = "_lumipane-q3._tcp.local.";
        let browser = Browser::new().unwrap();
        let publisher = Browser::new().unwrap();
        let rx = browser.0.browse(SERVICE).unwrap();
        let instance = format!("lumipane-q3-{}", std::process::id());
        let host = format!("{instance}.local.");
        let info = mdns_sd::ServiceInfo::new(SERVICE, &instance, &host, "", 43210, None)
            .unwrap()
            .enable_addr_auto();
        let fullname = info.get_fullname().to_string();
        publisher.0.register(info).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut resolved = false;
        while Instant::now() < deadline {
            if let Ok(ServiceEvent::ServiceResolved(service)) =
                rx.recv_timeout(Duration::from_millis(100))
                && service.get_fullname() == fullname
            {
                assert!(!Address::from_mdns(&service).0.is_empty());
                println!("shared UDP 5353 + multicast loopback resolved {fullname}");
                resolved = true;
                break;
            }
        }
        publisher.0.unregister(&fullname).unwrap();
        browser.0.stop_browse(SERVICE).unwrap();
        assert!(
            resolved,
            "local mDNS response missing: check multicast/firewall/Avahi disallow-other-stacks"
        );
    }
}
