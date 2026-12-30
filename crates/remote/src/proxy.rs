//! A local HTTP address for a paired server: serves the web UI and forwards
//! `/api/` requests through the remote connection. The desktop and Android
//! apps point their window at it, so the UI works exactly as it does when the
//! server is reachable directly.
//!
//! Listens on 127.0.0.1 only, and refuses requests whose Host isn't that
//! address (so web pages can't reach it through DNS rebinding).

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use tokio::net::TcpListener;

use crate::client::RemoteClient;

const MAX_BODY: usize = 24 * 1024 * 1024;
/// Fixed port range for desktop/Android paired mode so the WebView origin
/// (and therefore localStorage holding the auth token) stays stable across launches.
const FIXED_PORTS: std::ops::RangeInclusive<u16> = 7800..=7809;

pub struct Proxy {
    pub addr: SocketAddr,
    task: tokio::task::JoinHandle<()>,
}

impl Proxy {
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Clone)]
struct St {
    client: Arc<RemoteClient>,
    host: String,
}

/// Start the proxy on a free ephemeral local port (useful for tests).
pub async fn start(client: Arc<RemoteClient>) -> anyhow::Result<Proxy> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    start_listener(listener, client).await
}

/// Start the proxy on a stable local port so WebView origin / localStorage persist
/// across app restarts, falling back to an ephemeral port if all are occupied.
pub async fn start_fixed(client: Arc<RemoteClient>) -> anyhow::Result<Proxy> {
    for port in FIXED_PORTS {
        if let Ok(listener) = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], port))).await {
            return start_listener(listener, client).await;
        }
    }
    start(client).await
}

async fn start_listener(listener: TcpListener, client: Arc<RemoteClient>) -> anyhow::Result<Proxy> {
    let addr = listener.local_addr()?;
    let st = St {
        client,
        host: addr.to_string(),
    };
    let app = Router::new()
        .route("/api/{*rest}", any(forward))
        .fallback(crate::ui::serve)
        .layer(axum::middleware::from_fn_with_state(st.clone(), only_local))
        .with_state(st);
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok(Proxy { addr, task })
}

async fn only_local(State(st): State<St>, req: Request, next: axum::middleware::Next) -> Response {
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .unwrap_or("");
    let port = st.host.rsplit(':').next().unwrap_or("");
    if host == st.host || host == format!("localhost:{port}") {
        next.run(req).await
    } else {
        StatusCode::MISDIRECTED_REQUEST.into_response()
    }
}

fn unreachable(name: &str, e: &anyhow::Error) -> Response {
    let body = serde_json::json!({ "error": "unreachable", "message": format!("Can't reach {name}: {e}") });
    (StatusCode::SERVICE_UNAVAILABLE, axum::Json(body)).into_response()
}

async fn forward(State(st): State<St>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let path = parts
        .uri
        .path_and_query()
        .map(|p| p.as_str().to_owned())
        .unwrap_or_default();
    let headers: Vec<(String, String)> = parts
        .headers
        .iter()
        .filter(|(k, _)| {
            !matches!(
                k.as_str(),
                "host" | "connection" | "content-length" | "transfer-encoding" | "accept-encoding"
            )
        })
        .filter_map(|(k, v)| Some((k.as_str().to_owned(), v.to_str().ok()?.to_owned())))
        .collect();
    let Ok(body) = axum::body::to_bytes(body, MAX_BODY).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let res = match st
        .client
        .request(parts.method.as_str(), &path, headers, body.to_vec())
        .await
    {
        Ok(r) => r,
        Err(e) => return unreachable(st.client.name(), &e),
    };
    let mut b = Response::builder().status(res.status);
    for (k, v) in &res.headers {
        if !matches!(
            k.as_str(),
            "content-length" | "transfer-encoding" | "connection"
        ) && let Ok(v) = HeaderValue::from_str(v)
        {
            b = b.header(k.as_str(), v);
        }
    }
    // Stream the body; dropping early cancels the request, finishing clears cancel.
    let stream = futures::stream::unfold(res, |mut res| async move {
        match res.body.recv().await {
            Some(Ok(chunk)) => Some((Ok::<_, std::io::Error>(axum::body::Bytes::from(chunk)), res)),
            Some(Err(e)) => Some((Err(std::io::Error::other(e)), res)),
            None => {
                res.finished();
                None
            }
        }
    });
    b.body(Body::from_stream(stream))
        .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response())
}
