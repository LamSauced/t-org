//! Remote access for t-org.
//!
//! - The protocol both sides share: Nostr events for finding each other
//!   ([`nostr`]), the encrypted signaling messages ([`signal`]), STUN
//!   ([`stun`]) and HTTP-over-data-channel frames ([`tunnel`]).
//! - The device side ([`client`]): pairing, connecting over WebRTC, and a local
//!   proxy that serves the web UI ([`ui`]) with `/api` going through the tunnel
//!   (used by the desktop and Android apps).
//! - [`dev_relay`]: a minimal relay for development and tests.
//!
//! The server side (answering devices, using the database) lives in
//! `torg-server`'s `remote` module.

pub mod client;
pub mod dev_relay;
pub mod nostr;
pub mod pairing;
pub mod proxy;
pub mod signal;
pub mod stun;
pub mod tunnel;
pub mod ui;

/// Set on requests that arrived over remote access (a paired device's tunnel).
/// Such requests may only act as the user the device was paired for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemoteOrigin {
    pub user_id: uuid::Uuid,
    pub device_id: uuid::Uuid,
}
