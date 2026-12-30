//! One device connection: a str0m WebRTC peer with a data channel carrying
//! the tunnel (see `tunnel.rs`). Sans-IO: this loop owns the UDP sockets and
//! feeds str0m packets and timeouts.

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
    offer: Value,
    stun: &[String],
    on_end: impl FnOnce() + Send + 'static,
) -> anyhow::Result<(Value, Option<SocketAddr>, tokio::task::AbortHandle)> {
    let offer: SdpOffer = serde_json::from_value(offer)?;
    let mut sockets = Vec::new();
    if let Some(ip) = primary_ip() {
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
            tracing::debug!(error = %e, "remote session ended with an error");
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
                    Event::Connected => connected = true,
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
