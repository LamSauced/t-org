//! Outbound network policy for URLs that users type in (personal model
//! providers, CalDAV servers, MCP servers, HTTP tools).
//!
//! A *restricted* client only connects to public internet addresses: loopback,
//! private (RFC 1918 / ULA), link-local (incl. cloud metadata at
//! 169.254.169.254), CGNAT, multicast and similar ranges are refused. The check
//! happens where it can't be bypassed:
//!
//! - at DNS resolution, for every connection (so a name that later resolves to
//!   a private address — DNS rebinding — is still refused), and
//! - for IP-literal hosts, which never reach the resolver, on the initial URL
//!   and on every redirect.
//!
//! Proxies from the environment are ignored by restricted clients: a proxy
//! would do the resolving and connecting itself.

use std::error::Error as StdError;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::{ClientBuilder, Url};

/// Who a request is made for: decides whether private addresses are allowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// Any address (admins, the operator, or when the admin allowed it).
    Any,
    /// Public internet addresses only.
    PublicOnly,
}

#[derive(Debug)]
pub struct Blocked(pub String);

impl std::fmt::Display for Blocked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} is on a private or local network; addresses like this are blocked for \
             non-admin users (an admin can allow them in Admin → Server)",
            self.0
        )
    }
}

impl StdError for Blocked {}

/// Is this address on the public internet?
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_public_v4(v4);
            }
            is_public_v6(v6)
        }
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_multicast()
        || a == 0                               // "this network"
        || (a == 100 && (64..128).contains(&b)) // CGNAT 100.64/10
        || (a == 192 && b == 0 && c == 0)       // IETF protocol assignments
        || (a == 198 && (b == 18 || b == 19))   // benchmarking
        || a >= 240) // reserved
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    !(ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_multicast()
        || (s[0] & 0xfe00) == 0xfc00       // unique local fc00::/7
        || (s[0] & 0xffc0) == 0xfe80       // link-local fe80::/10
        || (s[0] & 0xffc0) == 0xfec0       // site-local (deprecated)
        || (s[0] == 0x2001 && s[1] == 0x0db8) // documentation
        || (s[0] == 0x0064 && s[1] == 0xff9b) // NAT64 (embeds IPv4)
        || s[0] == 0x2002                   // 6to4 (embeds IPv4)
        || (s[0] == 0 && s[1] == 0 && s[2] == 0 && s[3] == 0 && s[4] == 0 && s[5] == 0)) // IPv4-compatible
}

/// Check a URL's host when it is an IP literal or a local-only name (other
/// names are checked at resolution). Clients built with [`configure`] must call
/// this for every request URL they did not get from a redirect: IP literals
/// never reach the resolver.
pub fn check_url(url: &Url, access: Access) -> Result<(), Blocked> {
    if access == Access::Any {
        return Ok(());
    }
    match url.host() {
        Some(url::Host::Ipv4(ip)) if !is_public_v4(ip) => Err(Blocked(ip.to_string())),
        Some(url::Host::Ipv6(ip)) if !is_public(IpAddr::V6(ip)) => Err(Blocked(ip.to_string())),
        Some(url::Host::Domain(d)) if is_local_name(d) => Err(Blocked(d.to_owned())),
        _ => Ok(()),
    }
}

/// Names that never resolve to public addresses; refused before any lookup.
fn is_local_name(host: &str) -> bool {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    h == "localhost"
        || h.ends_with(".localhost")
        || h.ends_with(".local")
        || h.ends_with(".internal")
}

/// DNS resolver that drops non-public addresses and fails if none remain.
#[derive(Debug, Default, Clone)]
pub struct PublicResolver;

impl Resolve for PublicResolver {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let host = name.as_str().to_owned();
            if is_local_name(&host) {
                return Err(Box::new(Blocked(host)) as Box<dyn StdError + Send + Sync>);
            }
            let all: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            let public: Vec<SocketAddr> =
                all.iter().copied().filter(|a| is_public(a.ip())).collect();
            if public.is_empty() {
                let shown = all
                    .first()
                    .map(|a| format!("{host} ({})", a.ip()))
                    .unwrap_or(host);
                return Err(Box::new(Blocked(shown)) as Box<dyn StdError + Send + Sync>);
            }
            Ok(Box::new(public.into_iter()) as Addrs)
        })
    }
}

/// Apply the policy to a client builder. For [`Access::PublicOnly`] this sets
/// the public-only resolver, disables environment proxies and wraps the
/// redirect policy so IP-literal redirect targets are checked too.
///
/// `max_redirects` = 0 disables redirects.
pub fn configure(builder: ClientBuilder, access: Access, max_redirects: usize) -> ClientBuilder {
    match access {
        Access::Any => builder.redirect(if max_redirects == 0 {
            reqwest::redirect::Policy::none()
        } else {
            reqwest::redirect::Policy::limited(max_redirects)
        }),
        Access::PublicOnly => builder
            .no_proxy()
            .dns_resolver(Arc::new(PublicResolver))
            .redirect(reqwest::redirect::Policy::custom(move |attempt| {
                if attempt.previous().len() >= max_redirects {
                    return attempt.stop();
                }
                match check_url(attempt.url(), Access::PublicOnly) {
                    Ok(()) => attempt.follow(),
                    Err(e) => attempt.error(e),
                }
            })),
    }
}

/// Same as [`configure`], but also rejects any cross-origin redirect so
/// custom secret headers (e.g. `X-Api-Key`) are never forwarded to another host.
pub fn configure_same_origin(
    builder: ClientBuilder,
    access: Access,
    max_redirects: usize,
) -> ClientBuilder {
    let builder = match access {
        Access::Any => builder,
        Access::PublicOnly => builder.no_proxy().dns_resolver(Arc::new(PublicResolver)),
    };
    builder.redirect(reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= max_redirects {
            return attempt.stop();
        }
        if let Some(first) = attempt.previous().first()
            && attempt.url().origin() != first.origin()
        {
            let target = attempt.url().origin().ascii_serialization();
            return attempt.error(Blocked(format!("cross-origin redirect to {target}")));
        }
        match check_url(attempt.url(), access) {
            Ok(()) => attempt.follow(),
            Err(e) => attempt.error(e),
        }
    }))
}

/// Find a [`Blocked`] anywhere in an error's source chain (reqwest wraps it).
pub fn find_blocked<'a>(err: &'a (dyn StdError + 'static)) -> Option<&'a Blocked> {
    let mut cur: Option<&'a (dyn StdError + 'static)> = Some(err);
    while let Some(e) = cur {
        if let Some(b) = e.downcast_ref::<Blocked>() {
            return Some(b);
        }
        cur = e.source();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_addresses() {
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "255.255.255.255",
            "224.0.0.1",
            "::1",
            "::",
            "fd00::1",
            "fe80::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "64:ff9b::a00:1",
            "2002:a00:1::",
            "::7f00:1",
        ] {
            assert!(!is_public(ip.parse().unwrap()), "{ip} should be blocked");
        }
        for ip in [
            "1.1.1.1",
            "8.8.8.8",
            "93.184.216.34",
            "2606:4700:4700::1111",
            "::ffff:8.8.8.8",
        ] {
            assert!(is_public(ip.parse().unwrap()), "{ip} should be allowed");
        }
    }

    #[test]
    fn literal_and_local_hosts_are_checked_in_urls() {
        let blocked = |u: &str| check_url(&Url::parse(u).unwrap(), Access::PublicOnly).is_err();
        assert!(blocked("http://127.0.0.1:8080/"));
        assert!(blocked("http://[::1]/"));
        assert!(blocked("http://[::ffff:192.168.0.1]/"));
        assert!(blocked("http://localhost/"));
        assert!(blocked("http://printer.local/"));
        assert!(blocked("http://2130706433/")); // decimal 127.0.0.1, normalized by the URL parser
        assert!(blocked("http://0x7f.1/"));
        assert!(!blocked("https://example.com/"));
        assert!(!blocked("https://1.1.1.1/"));
        assert!(check_url(&Url::parse("http://127.0.0.1/").unwrap(), Access::Any).is_ok());
    }

    #[tokio::test]
    async fn restricted_client_refuses_names_resolving_privately() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let client = configure(reqwest::Client::builder(), Access::PublicOnly, 5)
            .build()
            .unwrap();
        // `localhost.` (trailing dot) dodges nothing: local names are refused before lookup.
        for host in ["localhost", "localhost.", "foo.localhost"] {
            let err = client
                .get(format!("http://{host}:{port}/"))
                .send()
                .await
                .unwrap_err();
            assert!(find_blocked(&err).is_some(), "{host}: {err:?}");
        }
        // The unrestricted client connects.
        let open = configure(reqwest::Client::builder(), Access::Any, 5)
            .build()
            .unwrap();
        let accept = tokio::spawn(async move { listener.accept().await.is_ok() });
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            open.get(format!("http://localhost:{port}/")).send(),
        )
        .await;
        assert!(accept.await.unwrap());
    }

    #[tokio::test]
    async fn same_origin_policy_blocks_cross_origin_redirects() {
        let listener_a = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr_a = listener_a.local_addr().unwrap();
        let listener_b = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr_b = listener_b.local_addr().unwrap();
        let server_a = tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener_a.accept().await else {
                    return;
                };
                tokio::spawn(async move {
                    use tokio::io::{AsyncReadExt, AsyncWriteExt};
                    let mut buf = [0u8; 1024];
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let resp = if req.starts_with("GET /same ") {
                        "HTTP/1.1 302 Found\r\nLocation: /ok\r\nContent-Length: 0\r\n\r\n"
                            .to_owned()
                    } else if req.starts_with("GET /cross ") {
                        format!(
                            "HTTP/1.1 302 Found\r\nLocation: http://{addr_b}/steal\r\nContent-Length: 0\r\n\r\n"
                        )
                    } else {
                        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok".to_owned()
                    };
                    let _ = s.write_all(resp.as_bytes()).await;
                });
            }
        });
        let client = configure_same_origin(reqwest::Client::builder(), Access::Any, 5)
            .build()
            .unwrap();
        let ok = client
            .get(format!("http://{addr_a}/same"))
            .send()
            .await
            .unwrap();
        assert_eq!(ok.status(), 200);
        let err = client
            .get(format!("http://{addr_a}/cross"))
            .send()
            .await
            .unwrap_err();
        assert!(find_blocked(&err).is_some(), "expected blocked: {err:?}");
        server_a.abort();
        drop(listener_b);
    }
}
