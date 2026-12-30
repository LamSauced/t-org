//! One device connection: a str0m WebRTC peer with a data channel carrying
//! the tunnel (see `tunnel.rs`). Sans-IO: this loop owns the UDP sockets and
//! feeds str0m packets and timeouts.

use std::collections::HashMap;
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
    let mut mdns_resolved = 0usize;
    if let Some(sdp) = offer.get("sdp").and_then(Value::as_str) {
        let (rewritten, count) = resolve_mdns_candidates(sdp, local_ip).await;
        mdns_resolved = count;
        if count > 0 {
            offer["sdp"] = Value::String(rewritten);
        }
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
    tracing::info!(public = ?public, mdns_resolved, "remote session accepted");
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
    let locals: Vec<SocketAddr> = sockets.iter().filter_map(|s| s.local_addr().ok()).collect();
    let (mut buf0, mut buf1) = ([0u8; 2048], [0u8; 2048]);
    loop {
        let timeout = loop {
            match rtc.poll_output()? {
                Output::Timeout(t) => break t,
                Output::Transmit(t) => {
                    let i = locals.iter().position(|a| *a == t.source).unwrap_or(0);
                    let _ = sockets[i].send_to(&t.contents, t.destination).await;
                }
                Output::Event(e) => match e {
                    Event::Connected => {
                        connected = true;
                        tracing::info!("remote session connected");
                    }
                    Event::IceConnectionStateChange(IceConnectionState::Disconnected) => {
                        return Ok(());
                    }
                    Event::ChannelOpen(id, _) => chan = Some(id),
                    Event::ChannelData(d) => tunnel.on_frame(&d.data),
                    Event::ChannelClose(_) => return Ok(()),
                    _ => {}
                },
            }
        };
        if !connected && started.elapsed() > CONNECT_TIMEOUT {
            anyhow::bail!("the device didn't connect in time");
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

const MDNS_TIMEOUT: Duration = Duration::from_millis(700);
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
        let parts: Vec<&str> = line.split(' ').collect();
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

/// Rewrite UDP `.local` mDNS candidates in `sdp` using `resolved`, preserving line endings.
fn rewrite_mdns_sdp(sdp: &str, resolved: &HashMap<String, Ipv4Addr>) -> (String, usize) {
    let mut out = String::with_capacity(sdp.len());
    let mut count = 0usize;
    for chunk in sdp.split_inclusive('\n') {
        let (line, ending) = if let Some(l) = chunk.strip_suffix("\r\n") {
            (l, "\r\n")
        } else if let Some(l) = chunk.strip_suffix('\n') {
            (l, "\n")
        } else {
            (chunk, "")
        };
        if line.starts_with("a=candidate:") {
            let mut parts: Vec<&str> = line.split(' ').collect();
            if parts.len() >= 8 && parts[2].eq_ignore_ascii_case("udp") && is_mdns_host(parts[4]) {
                let key = parts[4].trim_end_matches('.').to_ascii_lowercase();
                if let Some(ip) = resolved.get(&key) {
                    let ip_str = ip.to_string();
                    parts[4] = &ip_str;
                    out.push_str(&parts.join(" "));
                    out.push_str(ending);
                    count += 1;
                    continue;
                }
            }
        }
        out.push_str(line);
        out.push_str(ending);
    }
    (out, count)
}

/// Resolve `.local` mDNS candidate hostnames in an incoming SDP offer (Safari/iOS
/// hides LAN IPs behind `<uuid>.local`, which `str0m` drops unless numeric).
async fn resolve_mdns_candidates(sdp: &str, local_ip: Option<IpAddr>) -> (String, usize) {
    let hosts = collect_mdns_hosts(sdp);
    if hosts.is_empty() {
        return (sdp.to_owned(), 0);
    }
    let mut set = tokio::task::JoinSet::new();
    for host in hosts {
        set.spawn(async move {
            let ip = resolve_mdns_host(&host, local_ip).await;
            (host, ip)
        });
    }
    let mut resolved = HashMap::new();
    while let Some(res) = set.join_next().await {
        if let Ok((host, Some(ip))) = res {
            tracing::debug!(host = %host, ip = %ip, "resolved mDNS candidate");
            resolved.insert(host, ip);
        }
    }
    if resolved.is_empty() {
        return (sdp.to_owned(), 0);
    }
    rewrite_mdns_sdp(sdp, &resolved)
}

async fn resolve_mdns_host(host: &str, local_ip: Option<IpAddr>) -> Option<Ipv4Addr> {
    if let Ok(Ok(addrs)) =
        tokio::time::timeout(MDNS_TIMEOUT, tokio::net::lookup_host((host, 0))).await
    {
        for a in addrs {
            if let IpAddr::V4(v4) = a.ip()
                && !v4.is_loopback()
                && !v4.is_unspecified()
            {
                return Some(v4);
            }
        }
    }
    mdns_query_a(host, local_ip).await
}

/// Minimal RFC 6762 mDNS A-record query with the QU (unicast response) bit set.
fn build_mdns_query(host: &str) -> Option<Vec<u8>> {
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
    buf.extend_from_slice(&0x8001u16.to_be_bytes()); // QCLASS = IN | QU (unicast reply)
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

/// Parse the first matching A record IPv4 address from an mDNS response.
fn parse_mdns_a_response(pkt: &[u8], target: &str) -> Option<Ipv4Addr> {
    if pkt.len() < 12 {
        return None;
    }
    let flags = u16::from_be_bytes([pkt[2], pkt[3]]);
    if flags & 0x8000 == 0 {
        return None; // not a response
    }
    let qdcount = u16::from_be_bytes([pkt[4], pkt[5]]) as usize;
    let ancount = u16::from_be_bytes([pkt[6], pkt[7]]) as usize;
    let mut off = 12;
    for _ in 0..qdcount {
        off = skip_dns_name(pkt, off)?;
        off = off.checked_add(4)?;
        if off > pkt.len() {
            return None;
        }
    }
    let want = target.trim_end_matches('.').to_ascii_lowercase();
    for _ in 0..ancount {
        let (name, next) = read_dns_name(pkt, off)?;
        off = next;
        if off + 10 > pkt.len() {
            return None;
        }
        let rtype = u16::from_be_bytes([pkt[off], pkt[off + 1]]);
        let rdlen = u16::from_be_bytes([pkt[off + 8], pkt[off + 9]]) as usize;
        off += 10;
        let rdata = pkt.get(off..off + rdlen)?;
        off += rdlen;
        if rtype == 1 && rdlen == 4 && name == want {
            let ip = Ipv4Addr::new(rdata[0], rdata[1], rdata[2], rdata[3]);
            if !ip.is_loopback() && !ip.is_unspecified() {
                return Some(ip);
            }
        }
    }
    None
}

async fn mdns_query_a(host: &str, local_ip: Option<IpAddr>) -> Option<Ipv4Addr> {
    let query = build_mdns_query(host)?;
    let bind_ip = match local_ip {
        Some(IpAddr::V4(v4)) => v4,
        _ => Ipv4Addr::UNSPECIFIED,
    };
    let sock = UdpSocket::bind(SocketAddr::new(IpAddr::V4(bind_ip), 0))
        .await
        .ok()?;
    sock.send_to(&query, MDNS_ADDR).await.ok()?;
    let deadline = tokio::time::Instant::now() + MDNS_TIMEOUT;
    let mut buf = [0u8; 1500];
    loop {
        let (n, _) = tokio::time::timeout_at(deadline, sock.recv_from(&mut buf))
            .await
            .ok()?
            .ok()?;
        if let Some(ip) = parse_mdns_a_response(&buf[..n], host) {
            return Some(ip);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_safari_mdns_candidate_for_str0m() {
        let sdp = [
            "v=0",
            "o=- 123456789 2 IN IP4 127.0.0.1",
            "s=-",
            "t=0 0",
            "a=group:BUNDLE 0",
            "a=msid-semantic: WMS",
            "m=application 9 UDP/DTLS/SCTP webrtc-datachannel",
            "c=IN IP4 0.0.0.0",
            "a=ice-ufrag:abcd",
            "a=ice-pwd:abcdefghijklmnopqrstuvwx",
            "a=ice-options:trickle",
            "a=fingerprint:sha-256 00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00",
            "a=setup:actpass",
            "a=mid:0",
            "a=sctp-port:5000",
            "a=candidate:1234 1 udp 2122260223 abcdef01-2345-6789-abcd-ef0123456789.local 54321 typ host",
            "",
        ]
        .join("\r\n");

        let hosts = collect_mdns_hosts(&sdp);
        assert_eq!(hosts, vec!["abcdef01-2345-6789-abcd-ef0123456789.local"]);
        let mut map = HashMap::new();
        map.insert(hosts[0].clone(), Ipv4Addr::new(192, 168, 1, 42));
        let (rewritten, count) = rewrite_mdns_sdp(&sdp, &map);
        assert_eq!(count, 1);
        assert!(rewritten.contains("\r\n"));
        assert!(rewritten.contains("192.168.1.42 54321 typ host"));
        let parsed = SdpOffer::from_sdp_string(&rewritten).expect("valid str0m offer");
        assert!(
            parsed
                .to_sdp_string()
                .contains("192.168.1.42 54321 typ host")
        );
    }

    #[test]
    fn builds_mdns_query_and_parses_a_response() {
        let host = "device-1.local";
        let q = build_mdns_query(host).unwrap();
        assert_eq!(&q[4..6], &[0, 1]); // QDCOUNT=1
        assert_eq!(&q[q.len() - 4..], &[0, 1, 0x80, 0x01]); // A, IN|QU

        // Response reusing query name via compression pointer 0xC00C.
        let mut resp = q.clone();
        resp[2] = 0x84; // QR=1, AA=1
        resp[6..8].copy_from_slice(&1u16.to_be_bytes()); // ANCOUNT=1
        resp.extend_from_slice(&[0xC0, 0x0C]); // name pointer to offset 12
        resp.extend_from_slice(&1u16.to_be_bytes()); // TYPE A
        resp.extend_from_slice(&1u16.to_be_bytes()); // CLASS IN
        resp.extend_from_slice(&120u32.to_be_bytes()); // TTL
        resp.extend_from_slice(&4u16.to_be_bytes()); // RDLENGTH
        resp.extend_from_slice(&[192, 168, 1, 99]); // RDATA
        assert_eq!(
            parse_mdns_a_response(&resp, host),
            Some(Ipv4Addr::new(192, 168, 1, 99))
        );
    }
}
