//! The web UI (`ui/dist`, built with `npm run build`), embedded in release
//! builds and read from disk in debug builds. Unknown paths fall back to
//! `index.html` so client-side routes survive a reload.

use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};

#[derive(rust_embed::Embed)]
#[folder = "../../ui/dist"]
#[allow_missing = true]
struct Assets;

/// Strict policy: only our own scripts/styles/connections; no framing.
/// (`style-src 'unsafe-inline'` covers style attributes Svelte sets.)
const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; \
                   font-src 'self'; connect-src 'self' ipc: http://ipc.localhost; worker-src 'self'; manifest-src 'self'; frame-ancestors 'none'; \
                   base-uri 'none'; form-action 'self'; object-src 'none'";

fn security_headers(h: &mut HeaderMap) {
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
}

pub async fn serve(uri: Uri, req_headers: HeaderMap) -> Response {
    let path = uri.path().trim_start_matches('/');
    let requested = if path.is_empty() { "index.html" } else { path };
    let (name, file) = match Assets::get(requested) {
        Some(f) => (requested, f),
        // Missing hashed assets and anything that looks like a file are real 404s
        // (a missing /sw.js must not get HTML); other paths are client routes.
        None if requested.starts_with("assets/")
            || requested.contains("..")
            || requested
                .rsplit('/')
                .next()
                .is_some_and(|last| last.contains('.')) =>
        {
            return StatusCode::NOT_FOUND.into_response();
        }
        None => match Assets::get("index.html") {
            Some(f) => ("index.html", f),
            None => return not_built(),
        },
    };
    let etag = format!("\"{}\"", hex(&file.metadata.sha256_hash()[..16]));
    let mut headers = HeaderMap::new();
    security_headers(&mut headers);
    headers.insert(
        header::ETAG,
        HeaderValue::from_str(&etag).expect("hex is a valid header"),
    );
    let cache = if name.starts_with("assets/") {
        "public, max-age=31536000, immutable" // content-hashed file names
    } else {
        "no-cache" // index.html, sw.js, manifest: always revalidate
    };
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    if req_headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        == Some(etag.as_str())
    {
        return (StatusCode::NOT_MODIFIED, headers).into_response();
    }
    let mime = file.metadata.mimetype();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(mime).unwrap_or(HeaderValue::from_static("application/octet-stream")),
    );
    if name == "sw.js" {
        // Let the service worker control the whole origin.
        headers.insert("Service-Worker-Allowed", HeaderValue::from_static("/"));
    }
    (headers, file.data.into_owned()).into_response()
}

fn not_built() -> Response {
    let mut headers = HeaderMap::new();
    security_headers(&mut headers);
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    (
        StatusCode::OK,
        headers,
        "t-org server is running, but the web UI wasn't built into this binary.\n\
         Build it with `cd ui && npm ci && npm run build`, then rebuild the server.\n",
    )
        .into_response()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}
