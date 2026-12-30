//! A local Nostr relay for trying remote access without public relays:
//! `cargo run -p torg-remote --example dev_relay -- 127.0.0.1:7745`, then
//! `t-org-server config remote --relays ws://127.0.0.1:7745`.

#[tokio::main]
async fn main() {
    let addr = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1:7745".into());
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .expect("binding the relay address");
    eprintln!("dev relay on ws://{addr}");
    torg_remote::dev_relay::serve(listener).await;
}
