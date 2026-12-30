//! A STUN binding request (RFC 5389): this socket's address as seen from the
//! internet, offered to devices as a "server reflexive" candidate so they can
//! reach the server through its NAT.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use tokio::net::UdpSocket;

const COOKIE: u32 = 0x2112_A442;

/// Public STUN servers (also given to devices).
pub const DEFAULT_STUN: [&str; 2] = ["stun.l.google.com:19302", "stun.cloudflare.com:3478"];

/// STUN servers to use: `T_ORG_STUN_SERVERS` (comma-separated `host:port`;
/// empty = none) or the defaults.
pub fn servers() -> Vec<String> {
    match std::env::var("T_ORG_STUN_SERVERS") {
        Ok(v) => v
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect(),
        Err(_) => DEFAULT_STUN.iter().map(|s| s.to_string()).collect(),
    }
}

fn request(txid: &[u8; 12]) -> [u8; 20] {
    let mut m = [0u8; 20];
    m[0..2].copy_from_slice(&0x0001u16.to_be_bytes()); // Binding request
    m[4..8].copy_from_slice(&COOKIE.to_be_bytes());
    m[8..20].copy_from_slice(txid);
    m
}

/// The mapped address from a binding success response for `txid`.
pub fn parse_response(buf: &[u8], txid: &[u8; 12]) -> Option<SocketAddr> {
    if buf.len() < 20
        || u16::from_be_bytes([buf[0], buf[1]]) != 0x0101
        || buf[4..8] != COOKIE.to_be_bytes()
    {
        return None;
    }
    if &buf[8..20] != txid {
        return None;
    }
    let len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
    let body = buf.get(20..20 + len)?;
    let mut i = 0;
    let mut plain = None;
    while i + 4 <= body.len() {
        let typ = u16::from_be_bytes([body[i], body[i + 1]]);
        let alen = u16::from_be_bytes([body[i + 2], body[i + 3]]) as usize;
        let v = body.get(i + 4..i + 4 + alen)?;
        match typ {
            0x0020 if v.len() >= 8 => {
                let port = u16::from_be_bytes([v[2], v[3]]) ^ (COOKIE >> 16) as u16;
                let ip = match v[1] {
                    1 => {
                        let x = u32::from_be_bytes([v[4], v[5], v[6], v[7]]) ^ COOKIE;
                        IpAddr::V4(Ipv4Addr::from(x))
                    }
                    2 if v.len() >= 20 => {
                        let mut key = [0u8; 16];
                        key[..4].copy_from_slice(&COOKIE.to_be_bytes());
                        key[4..].copy_from_slice(txid);
                        let mut a = [0u8; 16];
                        for (j, b) in a.iter_mut().enumerate() {
                            *b = v[4 + j] ^ key[j];
                        }
                        IpAddr::V6(Ipv6Addr::from(a))
                    }
                    _ => return None,
                };
                return Some(SocketAddr::new(ip, port));
            }
            0x0001 if v.len() >= 8 && v[1] == 1 => {
                plain = Some(SocketAddr::new(
                    IpAddr::V4(Ipv4Addr::new(v[4], v[5], v[6], v[7])),
                    u16::from_be_bytes([v[2], v[3]]),
                ));
            }
            _ => {}
        }
        i += 4 + alen.div_ceil(4) * 4;
    }
    plain
}

/// Ask the STUN servers (in parallel, first answer wins) for `socket`'s public address.
pub async fn public_address(socket: &UdpSocket, servers: &[String]) -> Option<SocketAddr> {
    let mut txid = [0u8; 12];
    rand::fill(&mut txid);
    let req = request(&txid);
    let local_v4 = socket.local_addr().ok()?.is_ipv4();
    let mut sent = false;
    for s in servers {
        let Ok(addrs) =
            tokio::time::timeout(Duration::from_secs(2), tokio::net::lookup_host(s.as_str())).await
        else {
            continue;
        };
        let Ok(mut addrs) = addrs else { continue };
        if let Some(a) = addrs.find(|a| a.is_ipv4() == local_v4) {
            sent |= socket.send_to(&req, a).await.is_ok();
        }
    }
    if !sent {
        return None;
    }
    let mut buf = [0u8; 1500];
    let deadline = tokio::time::Instant::now() + Duration::from_millis(1500);
    loop {
        let r = tokio::time::timeout_at(deadline, socket.recv_from(&mut buf))
            .await
            .ok()?
            .ok()?;
        if let Some(a) = parse_response(&buf[..r.0], &txid) {
            return Some(a);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_xor_mapped_address() {
        let txid = [9u8; 12];
        // Response for 203.0.113.7:54321.
        let ip = u32::from(Ipv4Addr::new(203, 0, 113, 7)) ^ COOKIE;
        let port = 54321u16 ^ (COOKIE >> 16) as u16;
        let mut m = vec![0x01, 0x01, 0, 12];
        m.extend_from_slice(&COOKIE.to_be_bytes());
        m.extend_from_slice(&txid);
        m.extend_from_slice(&[0x00, 0x20, 0, 8, 0, 1]);
        m.extend_from_slice(&port.to_be_bytes());
        m.extend_from_slice(&ip.to_be_bytes());
        assert_eq!(
            parse_response(&m, &txid),
            Some("203.0.113.7:54321".parse().unwrap())
        );
        assert_eq!(parse_response(&m, &[1u8; 12]), None, "other transaction");
        assert_eq!(request(&txid)[..2], [0, 1]);
    }
}
