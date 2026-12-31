//! One device connection: a str0m WebRTC peer with a data channel carrying
//! the tunnel (see `tunnel.rs`). Sans-IO: this loop owns the UDP sockets and
//! feeds str0m packets and timeouts.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use axum::Router;
use serde_json::Value;
use str0m::change::{SdpAnswer, SdpOffer};
use str0m::channel::ChannelId;
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

use super::tunnel::Tunnel;
use crate::extract::RemoteOrigin;

/// Stop sending once this much is waiting in the channel (flow control).
const HIGH_WATER: usize = 1024 * 1024;
/// Give up if the connection isn't up within this time.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// This machine's main LAN address (the route to the internet; nothing is sent).
fn primary_ip() -> Option<IpAddr> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.0.2.1:9").ok()?; // TEST-NET-1: any routable address works
    let ip = s.local_addr().ok()?.ip();
    (!ip.is_unspecified()).then_some(ip)
}

/// Accept an offer: returns the answer (JSON, like the browser's
/// `RTCSessionDescription`) and runs the connection in the background until
/// it ends. `on_end` runs when it does.
pub async fn accept(
    router: Router,
    origin: RemoteOrigin,
    mut offer: Value,
    stun: &[String],
    on_end: impl FnOnce() + Send + 'static,
) -> anyhow::Result<(Value, Option<SocketAddr>, tokio::task::AbortHandle)> {
    let local_ip = primary_ip();
    let (mut offer_candidates, mut mdns_hosts, mut mdns_resolved) = (0usize, 0usize, 0usize);
    if let Some(sdp) = offer.get("sdp").and_then(Value::as_str) {
        let (normalized, total, hosts, resolved) = prepare_offer_sdp(sdp, local_ip).await;
        offer_candidates = total;
        mdns_hosts = hosts;
        mdns_resolved = resolved;
        offer["sdp"] = Value::String(normalized);
    }
    let offer: SdpOffer = serde_json::from_value(offer)?;
    let mut sockets = Vec::new();
    if let Some(ip) = local_ip {
        sockets.push(UdpSocket::bind(SocketAddr::new(ip, 0)).await?);
    }
    // Loopback too: the same machine, and tests.
    sockets.push(UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).await?);
    let mut rtc = Rtc::builder().build(Instant::now());
    for s in &sockets {
        let addr = s.local_addr()?;
        if let Ok(c) = Candidate::host(addr, "udp") {
            rtc.add_local_candidate(c);
        }
    }
    let public = match sockets.first() {
        Some(s) if !s.local_addr()?.ip().is_loopback() => {
            let public = super::stun::public_address(s, stun).await;
            if let Some(p) = public
                && p != s.local_addr()?
                && let Ok(c) = Candidate::server_reflexive(p, s.local_addr()?, "udp")
            {
                rtc.add_local_candidate(c);
            }
            public
        }
        _ => None,
    };
    let answer: SdpAnswer = rtc.sdp_api().accept_offer(offer)?;
    let answer = serde_json::to_value(&answer)?;
    tracing::info!(
        public = ?public,
        offer_candidates,
        mdns_hosts,
        mdns_resolved,
        "remote session accepted"
    );
    // Runs on_end however the task ends (including being aborted).
    struct OnEnd<F: FnOnce()>(Option<F>);
    impl<F: FnOnce()> Drop for OnEnd<F> {
        fn drop(&mut self) {
            if let Some(f) = self.0.take() {
                f();
            }
        }
    }
    let guard = OnEnd(Some(on_end));
    let task = tokio::spawn(async move {
        let _guard = guard;
        if let Err(e) = run(rtc, sockets, router, origin).await {
            tracing::warn!(error = %e, "remote session ended with an error");
        }
    });
    Ok((answer, public, task.abort_handle()))
}

async fn run(
    mut rtc: Rtc,
    sockets: Vec<UdpSocket>,
    router: Router,
    origin: RemoteOrigin,
) -> anyhow::Result<()> {
    let started = Instant::now();
    let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(64);
    let mut tunnel = Tunnel::new(router, origin, out_tx);
    let mut chan: Option<ChannelId> = None;
    let mut connected = false;
    let mut tx_packets = 0u64;
    let mut recv_packets = 0u64;
    let locals: Vec<SocketAddr> = sockets.iter().filter_map(|s| s.local_addr().ok()).collect();
    let (mut buf0, mut buf1) = ([0u8; 2048], [0u8; 2048]);
    loop {
        let timeout = loop {
            match rtc.poll_output()? {
                Output::Timeout(t) => break t,
                Output::Transmit(t) => {
                    let i = locals.iter().position(|a| *a == t.source).unwrap_or(0);
                    // Avoid EINVAL noise when the loopback host candidate pairs with a non-loopback peer.
                    if locals[i].ip().is_loopback() && !t.destination.ip().is_loopback() {
                        continue;
                    }
                    tx_packets += 1;
                    if let Err(e) = sockets[i].send_to(&t.contents, t.destination).await {
                        tracing::debug!(error = %e, dst = %t.destination, "remote session UDP send failed");
                    }
                }
                Output::Event(e) => match e {
                    Event::Connected => {
                        connected = true;
                        tracing::info!("remote session connected");
                    }
                    Event::IceConnectionStateChange(state) => {
                        tracing::debug!(?state, "remote session ICE state");
                        if state == IceConnectionState::Disconnected {
                            if !connected {
                                tracing::info!(
                                    tx_packets,
                                    recv_packets,
                                    "remote session disconnected before connecting"
                                );
                            }
                            return Ok(());
                        }
                    }
                    Event::ChannelOpen(id, _) => chan = Some(id),
                    Event::ChannelData(d) => tunnel.on_frame(&d.data),
                    Event::ChannelClose(_) => return Ok(()),
                    _ => {}
                },
            }
        };
        if !connected && started.elapsed() > CONNECT_TIMEOUT {
            anyhow::bail!("the device didn't connect in time (tx={tx_packets}, rx={recv_packets})");
        }
        let can_send = match chan {
            Some(id) => rtc
                .channel(id)
                .is_some_and(|mut c| c.buffered_amount() < HIGH_WATER),
            None => false,
        };
        let wait = timeout
            .saturating_duration_since(Instant::now())
            .min(Duration::from_secs(1));
        tokio::select! {
            r = sockets[0].recv_from(&mut buf0) => {
                if let Ok((n, source)) = r {
                    recv_packets += 1;
                    feed(&mut rtc, source, locals[0], &buf0[..n])?;
                }
            }
            r = async {
                match sockets.get(1) {
                    Some(s) => s.recv_from(&mut buf1).await,
                    None => std::future::pending().await,
                }
            } => {
                if let Ok((n, source)) = r {
                    recv_packets += 1;
                    feed(&mut rtc, source, locals[1], &buf1[..n])?;
                }
            }
            _ = tokio::time::sleep(wait) => {
                rtc.handle_input(Input::Timeout(Instant::now()))?;
            }
            f = out_rx.recv(), if can_send => {
                let Some(f) = f else { return Ok(()) };
                if let Some(mut c) = chan.and_then(|id| rtc.channel(id)) {
                    c.write(true, &f)?;
                }
            }
        }
    }
}

fn feed(
    rtc: &mut Rtc,
    source: SocketAddr,
    destination: SocketAddr,
    data: &[u8],
) -> anyhow::Result<()> {
    let Ok(contents) = data.try_into() else {
        return Ok(());
    };
    rtc.handle_input(Input::Receive(
        Instant::now(),
        Receive {
            proto: Protocol::Udp,
            source,
            destination,
            contents,
        },
    ))?;
    Ok(())
}

// ------------------------------------------------------------------ mDNS candidates

const MDNS_TIMEOUT: Duration = Duration::from_millis(1200);
const MDNS_RETRY_AFTER: Duration = Duration::from_millis(350);
const MDNS_ADDR: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(224, 0, 0, 251)), 5353);
const MAX_MDNS_HOSTS: usize = 4;

fn is_mdns_host(host: &str) -> bool {
    let trimmed = host.trim_end_matches('.');
    trimmed.len() > 6
        && trimmed
            .rsplit_once('.')
            .is_some_and(|(_, tld)| tld.eq_ignore_ascii_case("local"))
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
}

/// Extract unique `.local` hostnames from UDP `a=candidate:` lines.
fn collect_mdns_hosts(sdp: &str) -> Vec<String> {
    let mut hosts = Vec::new();
    for raw in sdp.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if !line.starts_with("a=candidate:") {
            continue;
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 8 && parts[2].eq_ignore_ascii_case("udp") && is_mdns_host(parts[4]) {
            let key = parts[4].trim_end_matches('.').to_ascii_lowercase();
            if !hosts.iter().any(|h: &String| h == &key) {
                hosts.push(key);
                if hosts.len() >= MAX_MDNS_HOSTS {
                    break;
                }
            }
        }
    }
    hosts
}

/// Normalize `a=candidate:` lines for `str0m` (resolving `.local` mDNS hostnames and
/// reordering trailing extension attributes into the fixed order `str0m-0.26`'s parser
/// expects: `raddr/rport`, `tcptype`, `ufrag`, dropping `generation`/`network-id`/etc.).
///
/// Safari/iOS and mobile libwebrtc emit `ufrag` before `network-id`, which causes `str0m`
/// to fall back to `Unused` and silently drop every remote candidate.
fn normalize_offer_sdp(sdp: &str, resolved: &HashMap<String, Ipv4Addr>) -> (String, usize, usize) {
    let mut out = String::with_capacity(sdp.len());
    let mut mdns_rewritten = 0usize;
    let mut total_candidates = 0usize;
    for chunk in sdp.split_inclusive('\n') {
        let (line, ending) = if let Some(l) = chunk.strip_suffix("\r\n") {
            (l, "\r\n")
        } else if let Some(l) = chunk.strip_suffix('\n') {
            (l, "\n")
        } else {
            (chunk, "")
        };
        if line.starts_with("a=candidate:") {
            total_candidates += 1;
            let tokens: Vec<&str> = line.split_whitespace().collect();
            if tokens.len() >= 8 && tokens[6].eq_ignore_ascii_case("typ") {
                let addr_str;
                let addr = if tokens[2].eq_ignore_ascii_case("udp") && is_mdns_host(tokens[4]) {
                    let key = tokens[4].trim_end_matches('.').to_ascii_lowercase();
                    if let Some(ip) = resolved.get(&key) {
                        mdns_rewritten += 1;
                        addr_str = ip.to_string();
                        addr_str.as_str()
                    } else {
                        tokens[4]
                    }
                } else {
                    tokens[4]
                };
                let mut raddr = None;
                let mut rport = None;
                let mut tcptype = None;
                let mut ufrag = None;
                let mut i = 8;
                while i + 1 < tokens.len() {
                    let (k, v) = (tokens[i], tokens[i + 1]);
                    i += 2;
                    if k.eq_ignore_ascii_case("raddr") {
                        raddr = Some(v);
                    } else if k.eq_ignore_ascii_case("rport") {
                        rport = Some(v);
                    } else if k.eq_ignore_ascii_case("tcptype") {
                        tcptype = Some(v);
                    } else if k.eq_ignore_ascii_case("ufrag") {
                        ufrag = Some(v);
                    }
                }
                let mut rebuilt = format!(
                    "{} {} {} {} {} {} typ {}",
                    tokens[0],
                    tokens[1],
                    tokens[2],
                    tokens[3],
                    addr,
                    tokens[5],
                    tokens[7].to_ascii_lowercase()
                );
                if let (Some(ra), Some(rp)) = (raddr, rport)
                    && rp.parse::<u16>().is_ok()
                {
                    if ra.parse::<IpAddr>().is_ok() {
                        rebuilt.push_str(&format!(" raddr {ra} rport {rp}"));
                    } else if is_mdns_host(ra) {
                        let fallback = if addr.parse::<IpAddr>().is_ok_and(|ip| ip.is_ipv6()) {
                            "::"
                        } else {
                            "0.0.0.0"
                        };
                        rebuilt.push_str(&format!(" raddr {fallback} rport {rp}"));
                    }
                }
                if let Some(tt) = tcptype {
                    rebuilt.push_str(&format!(" tcptype {}", tt.to_ascii_lowercase()));
                }
                if let Some(uf) = ufrag {
                    rebuilt.push_str(&format!(" ufrag {uf}"));
                }
                out.push_str(&rebuilt);
                out.push_str(ending);
                continue;
            }
        }
        out.push_str(line);
        out.push_str(ending);
    }
    (out, mdns_rewritten, total_candidates)
}

/// Resolve any `.local` mDNS candidate hostnames and normalize all `a=candidate:` lines
/// in an incoming SDP offer for `str0m`.
async fn prepare_offer_sdp(sdp: &str, local_ip: Option<IpAddr>) -> (String, usize, usize, usize) {
    let hosts = collect_mdns_hosts(sdp);
    let mdns_hosts = hosts.len();
    let mut resolved = HashMap::new();
    if !hosts.is_empty() {
        let deadline = tokio::time::Instant::now() + MDNS_TIMEOUT;
        let (tx, mut rx) = mpsc::channel::<(String, Ipv4Addr)>(hosts.len() * 2 + 2);
        let mut tasks = tokio::task::JoinSet::new();
        tasks.spawn(mdns_query_hosts(
            hosts.clone(),
            local_ip,
            deadline,
            tx.clone(),
        ));
        for host in hosts {
            let tx = tx.clone();
            tasks.spawn(async move {
                let v4 = match tokio::time::timeout_at(
                    deadline,
                    tokio::net::lookup_host((host.as_str(), 0)),
                )
                .await
                {
                    Ok(Ok(addrs)) => addrs.map(|a| a.ip()).find_map(|ip| match ip {
                        IpAddr::V4(v4) if !v4.is_loopback() && !v4.is_unspecified() => Some(v4),
                        _ => None,
                    }),
                    _ => None,
                };
                if let Some(v4) = v4 {
                    let _ = tx.send((host, v4)).await;
                }
            });
        }
        drop(tx);
        while resolved.len() < mdns_hosts {
            match tokio::time::timeout_at(deadline, rx.recv()).await {
                Ok(Some((host, ip))) => {
                    if let std::collections::hash_map::Entry::Vacant(e) = resolved.entry(host) {
                        tracing::debug!(host = %e.key(), ip = %ip, "resolved mDNS candidate");
                        e.insert(ip);
                    }
                }
                _ => break,
            }
        }
        tasks.abort_all();
    }
    let (normalized, mdns_resolved, total_candidates) = normalize_offer_sdp(sdp, &resolved);
    (normalized, total_candidates, mdns_hosts, mdns_resolved)
}

/// Minimal RFC 6762 mDNS A-record query (`QM` multicast reply or `QU` unicast reply).
fn build_mdns_query(host: &str, unicast_response: bool) -> Option<Vec<u8>> {
    let host = host.trim_end_matches('.');
    let mut buf = Vec::with_capacity(64);
    // Header: ID=0, flags=0, QDCOUNT=1, AN/NS/AR=0.
    buf.extend_from_slice(&[0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    for label in host.split('.') {
        if label.is_empty() || label.len() > 63 {
            return None;
        }
        buf.push(label.len() as u8);
        buf.extend_from_slice(label.as_bytes());
    }
    buf.push(0); // root label
    buf.extend_from_slice(&1u16.to_be_bytes()); // QTYPE = A
    let qclass = if unicast_response {
        0x8001u16
    } else {
        0x0001u16
    };
    buf.extend_from_slice(&qclass.to_be_bytes()); // QCLASS = IN (| QU when unicast)
    Some(buf)
}

/// Skip a DNS name (handling compression pointers) and return the next offset.
fn skip_dns_name(pkt: &[u8], mut off: usize) -> Option<usize> {
    for _ in 0..128 {
        let len = *pkt.get(off)?;
        if len == 0 {
            return Some(off + 1);
        }
        if len & 0xC0 == 0xC0 {
            return if off + 2 <= pkt.len() {
                Some(off + 2)
            } else {
                None
            };
        }
        off = off.checked_add(1 + len as usize)?;
        if off > pkt.len() {
            return None;
        }
    }
    None
}

/// Read a DNS name (lowercased, handling compression pointers) and return `(name, next_off)`.
fn read_dns_name(pkt: &[u8], start: usize) -> Option<(String, usize)> {
    let mut labels = Vec::new();
    let mut off = start;
    let mut jumped = false;
    let mut end_off = start;
    for _ in 0..128 {
        let len = *pkt.get(off)?;
        if len == 0 {
            if !jumped {
                end_off = off + 1;
            }
            return Some((labels.join(".").to_ascii_lowercase(), end_off));
        }
        if len & 0xC0 == 0xC0 {
            let b2 = *pkt.get(off + 1)?;
            if !jumped {
                end_off = off + 2;
                jumped = true;
            }
            off = (((len & 0x3F) as usize) << 8) | b2 as usize;
            continue;
        }
        let s = off + 1;
        let e = s.checked_add(len as usize)?;
        let label = std::str::from_utf8(pkt.get(s..e)?).ok()?;
        labels.push(label.to_owned());
        off = e;
    }
    None
}

/// Parse matching A-record IPv4 addresses from an mDNS response (Answer, Authority, and
/// Additional sections).
fn parse_mdns_a_records(pkt: &[u8], targets: &[String]) -> Vec<(String, Ipv4Addr)> {
    let mut out = Vec::new();
    if pkt.len() < 12 {
        return out;
    }
    let flags = u16::from_be_bytes([pkt[2], pkt[3]]);
    if flags & 0x8000 == 0 {
        return out; // not a response
    }
    let qdcount = u16::from_be_bytes([pkt[4], pkt[5]]) as usize;
    let ancount = u16::from_be_bytes([pkt[6], pkt[7]]) as usize;
    let nscount = u16::from_be_bytes([pkt[8], pkt[9]]) as usize;
    let arcount = u16::from_be_bytes([pkt[10], pkt[11]]) as usize;
    let mut off = 12;
    for _ in 0..qdcount {
        let Some(next) = skip_dns_name(pkt, off) else {
            return out;
        };
        let Some(next) = next.checked_add(4) else {
            return out;
        };
        if next > pkt.len() {
            return out;
        }
        off = next;
    }
    for _ in 0..(ancount + nscount + arcount) {
        let Some((name, next)) = read_dns_name(pkt, off) else {
            return out;
        };
        off = next;
        if off + 10 > pkt.len() {
            return out;
        }
        let rtype = u16::from_be_bytes([pkt[off], pkt[off + 1]]);
        let rdlen = u16::from_be_bytes([pkt[off + 8], pkt[off + 9]]) as usize;
        off += 10;
        let Some(rdata) = pkt.get(off..off + rdlen) else {
            return out;
        };
        off += rdlen;
        if rtype == 1 && rdlen == 4 {
            let ip = Ipv4Addr::new(rdata[0], rdata[1], rdata[2], rdata[3]);
            if !ip.is_loopback() && !ip.is_unspecified() && targets.iter().any(|t| t == &name) {
                out.push((name, ip));
            }
        }
    }
    out
}

fn bind_mdns_multicast(iface: Ipv4Addr) -> std::io::Result<UdpSocket> {
    let sock = socket2::Socket::new(
        socket2::Domain::IPV4,
        socket2::Type::DGRAM,
        Some(socket2::Protocol::UDP),
    )?;
    sock.set_reuse_address(true)?;
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd"
    ))]
    let _ = sock.set_reuse_port(true);
    sock.set_nonblocking(true)?;
    sock.bind(&SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 5353).into())?;
    sock.join_multicast_v4(&Ipv4Addr::new(224, 0, 0, 251), &iface)?;
    sock.set_multicast_if_v4(&iface)?;
    sock.set_multicast_ttl_v4(255)?;
    sock.set_multicast_loop_v4(true)?;
    UdpSocket::from_std(sock.into())
}

async fn mdns_query_hosts(
    hosts: Vec<String>,
    local_ip: Option<IpAddr>,
    deadline: tokio::time::Instant,
    tx: mpsc::Sender<(String, Ipv4Addr)>,
) {
    let iface = match local_ip {
        Some(IpAddr::V4(v4)) => v4,
        _ => Ipv4Addr::UNSPECIFIED,
    };
    let (sock, unicast) = match bind_mdns_multicast(iface) {
        Ok(s) => (s, false),
        Err(e) => {
            tracing::debug!(error = %e, "mDNS multicast bind on :5353 failed; falling back to unicast query");
            let Ok(s) = UdpSocket::bind(SocketAddr::new(IpAddr::V4(iface), 0)).await else {
                return;
            };
            let _ = s.set_multicast_loop_v4(true);
            (s, true)
        }
    };
    let queries: Vec<(String, Vec<u8>)> = hosts
        .iter()
        .filter_map(|h| build_mdns_query(h, unicast).map(|q| (h.clone(), q)))
        .collect();
    if queries.is_empty() {
        return;
    }
    for (_, q) in &queries {
        let _ = sock.send_to(q, MDNS_ADDR).await;
    }
    let mut found = HashSet::new();
    let mut retry_at = Some(tokio::time::Instant::now() + MDNS_RETRY_AFTER);
    let mut buf = [0u8; 1500];
    while found.len() < hosts.len() {
        tokio::select! {
            r = sock.recv_from(&mut buf) => {
                if let Ok((n, _)) = r {
                    for (h, ip) in parse_mdns_a_records(&buf[..n], &hosts) {
                        if found.insert(h.clone()) {
                            let _ = tx.send((h, ip)).await;
                        }
                    }
                }
            }
            _ = async {
                match retry_at {
                    Some(t) if t < deadline => tokio::time::sleep_until(t).await,
                    _ => std::future::pending().await,
                }
            } => {
                retry_at = None;
                for (h, q) in &queries {
                    if !found.contains(h) {
                        let _ = sock.send_to(q, MDNS_ADDR).await;
                    }
                }
            }
            _ = tokio::time::sleep_until(deadline) => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect_transmit_destinations(offer_sdp: &str, steps: usize) -> Vec<SocketAddr> {
        let mut now = Instant::now();
        let mut rtc = Rtc::builder().build(now);
        let local: SocketAddr = "192.168.1.188:50000".parse().unwrap();
        rtc.add_local_candidate(Candidate::host(local, "udp").unwrap());
        let offer = SdpOffer::from_sdp_string(offer_sdp).expect("valid str0m offer");
        let _answer = rtc.sdp_api().accept_offer(offer).expect("accept offer");
        let mut dsts = Vec::new();
        for _ in 0..steps {
            let mut next = None;
            while let Ok(out) = rtc.poll_output() {
                match out {
                    Output::Transmit(t) => dsts.push(t.destination),
                    Output::Timeout(t) => {
                        next = Some(t);
                        break;
                    }
                    Output::Event(_) => {}
                }
            }
            now = next
                .unwrap_or(now + Duration::from_millis(50))
                .max(now + Duration::from_millis(50));
            let _ = rtc.handle_input(Input::Timeout(now));
        }
        dsts
    }

    #[test]
    fn normalizes_safari_candidates_so_str0m_transmits_to_all() {
        let mdns_host = "abcdef01-2345-6789-abcd-ef0123456789.local";
        let base_lines = [
            "v=0",
            "o=- 123456789 2 IN IP4 127.0.0.1",
            "s=-",
            "t=0 0",
            "a=group:BUNDLE 0",
            "a=msid-semantic: WMS",
            "m=application 9 UDP/DTLS/SCTP webrtc-datachannel",
            "c=IN IP4 0.0.0.0",
            "a=ice-ufrag:Q8fF",
            "a=ice-pwd:abcdefghijklmnopqrstuvwx",
            "a=ice-options:trickle",
            "a=fingerprint:sha-256 00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00",
            "a=setup:actpass",
            "a=mid:0",
            "a=sctp-port:5000",
        ];
        let raw_offer = [
            base_lines.join("\r\n"),
            format!("a=candidate:1 1 udp 2122260223 {mdns_host} 62245 typ host generation 0 ufrag Q8fF network-id 1 network-cost 10"),
            "a=candidate:2 1 udp 1686052607 198.51.100.20 51234 typ srflx raddr 0.0.0.0 rport 0 generation 0 ufrag Q8fF network-id 1 network-cost 50".to_owned(),
            "a=candidate:3 1 udp 41885439 203.0.113.5 40000 typ relay raddr 0.0.0.0 rport 0 generation 0 ufrag Q8fF network-id 2 network-cost 900".to_owned(),
            String::new(),
        ]
        .join("\r\n");

        // 1. Even with a literal IP, str0m-0.26 silently drops Safari candidates when `ufrag`
        // precedes `network-id`.
        let unnormalized_literal = raw_offer.replace(mdns_host, "192.168.1.42");
        let raw_dsts = collect_transmit_destinations(&unnormalized_literal, 2);
        assert!(
            raw_dsts.is_empty(),
            "expected str0m to drop unnormalized Safari candidates, got {raw_dsts:?}"
        );

        // 2. After normalization, str0m parses and checks all three candidate types.
        let hosts = collect_mdns_hosts(&raw_offer);
        assert_eq!(hosts, vec![mdns_host]);
        let mut map = HashMap::new();
        map.insert(hosts[0].clone(), Ipv4Addr::new(192, 168, 1, 42));
        let (normalized, mdns_rewritten, total_candidates) = normalize_offer_sdp(&raw_offer, &map);
        assert_eq!(mdns_rewritten, 1);
        assert_eq!(total_candidates, 3);
        assert!(normalized.contains("\r\n"));

        let dsts = collect_transmit_destinations(&normalized, 20);
        for expected in [
            "192.168.1.42:62245",
            "198.51.100.20:51234",
            "203.0.113.5:40000",
        ] {
            let addr: SocketAddr = expected.parse().unwrap();
            assert!(
                dsts.contains(&addr),
                "expected str0m to transmit to {addr}, got {dsts:?}"
            );
        }
    }

    #[test]
    fn builds_mdns_query_and_parses_a_response() {
        let host = "device-1.local";
        let qm = build_mdns_query(host, false).unwrap();
        assert_eq!(&qm[4..6], &[0, 1]); // QDCOUNT=1
        assert_eq!(&qm[qm.len() - 4..], &[0, 1, 0x00, 0x01]); // A, IN|QM

        let qu = build_mdns_query(host, true).unwrap();
        assert_eq!(&qu[4..6], &[0, 1]); // QDCOUNT=1
        assert_eq!(&qu[qu.len() - 4..], &[0, 1, 0x80, 0x01]); // A, IN|QU

        // Response with A record in Answer section reusing query name via compression pointer 0xC00C.
        let mut resp = qm.clone();
        resp[2] = 0x84; // QR=1, AA=1
        resp[6..8].copy_from_slice(&1u16.to_be_bytes()); // ANCOUNT=1
        resp.extend_from_slice(&[0xC0, 0x0C]); // name pointer to offset 12
        resp.extend_from_slice(&1u16.to_be_bytes()); // TYPE A
        resp.extend_from_slice(&1u16.to_be_bytes()); // CLASS IN
        resp.extend_from_slice(&120u32.to_be_bytes()); // TTL
        resp.extend_from_slice(&4u16.to_be_bytes()); // RDLENGTH
        resp.extend_from_slice(&[192, 168, 1, 99]); // RDATA
        assert_eq!(
            parse_mdns_a_records(&resp, &[host.to_owned()]),
            vec![(host.to_owned(), Ipv4Addr::new(192, 168, 1, 99))]
        );

        // Response with A record in Additional section (ANCOUNT=0, ARCOUNT=1).
        let mut add_resp = qm;
        add_resp[2] = 0x84;
        add_resp[6..8].copy_from_slice(&0u16.to_be_bytes()); // ANCOUNT=0
        add_resp[10..12].copy_from_slice(&1u16.to_be_bytes()); // ARCOUNT=1
        add_resp.extend_from_slice(&[0xC0, 0x0C]); // name pointer to offset 12
        add_resp.extend_from_slice(&1u16.to_be_bytes()); // TYPE A
        add_resp.extend_from_slice(&1u16.to_be_bytes()); // CLASS IN
        add_resp.extend_from_slice(&120u32.to_be_bytes()); // TTL
        add_resp.extend_from_slice(&4u16.to_be_bytes()); // RDLENGTH
        add_resp.extend_from_slice(&[192, 168, 1, 100]); // RDATA
        assert_eq!(
            parse_mdns_a_records(&add_resp, &[host.to_owned()]),
            vec![(host.to_owned(), Ipv4Addr::new(192, 168, 1, 100))]
        );
    }
}
