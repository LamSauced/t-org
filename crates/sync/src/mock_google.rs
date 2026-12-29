//! Test helper (feature `test-support`): a mock of Google's OAuth token endpoint
//! and CalDAV API. CalDAV requests must carry a valid, unexpired bearer token
//! and are forwarded to a Radicale server as that token's user (Radicale users
//! are named by email address, password [`MockGoogle::RADICALE_PASSWORD`]).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Form, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::Url;
use sha2::{Digest, Sha256};

pub const CLIENT_ID: &str = "test-client";
pub const CLIENT_SECRET: &str = "test-secret";

#[derive(Default)]
struct MockState {
    radicale: String,
    /// code -> (challenge, redirect_uri, email)
    codes: HashMap<String, (String, String, String)>,
    /// refresh token -> email
    refresh: HashMap<String, String>,
    /// access token -> (email, expires)
    access: HashMap<String, (String, Instant)>,
    token_ttl: u64,
    issued_access_tokens: usize,
    caldav_requests: usize,
}

#[derive(Clone)]
pub struct MockGoogle {
    pub base: String,
    state: Arc<Mutex<MockState>>,
}

fn token() -> String {
    let mut b = [0u8; 16];
    rand::fill(&mut b);
    URL_SAFE_NO_PAD.encode(b)
}

impl MockGoogle {
    pub const RADICALE_PASSWORD: &'static str = "secret123";

    pub async fn start(radicale_url: &str) -> MockGoogle {
        let state = Arc::new(Mutex::new(MockState {
            radicale: radicale_url.trim_end_matches('/').to_owned(),
            token_ttl: 3600,
            ..Default::default()
        }));
        let app = Router::new()
            .route("/token", post(token_endpoint))
            .fallback(caldav_proxy)
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        MockGoogle {
            base: format!("http://{addr}"),
            state,
        }
    }

    pub fn auth_url(&self) -> String {
        format!("{}/authorize", self.base)
    }
    pub fn token_url(&self) -> String {
        format!("{}/token", self.base)
    }
    /// Principal template (`{email}` placeholder), like Google's `/caldav/v2/{email}/user`.
    pub fn principal_template(&self) -> String {
        format!("{}/{{email}}/", self.base)
    }
    /// Primary calendar template, like Google's `/caldav/v2/{email}/events/`.
    pub fn primary_template(&self) -> String {
        format!("{}/{{email}}/events/", self.base)
    }

    /// Simulate the user approving access at `authorize_url` as `email`.
    /// Returns `(redirect_uri, code, state)` to deliver to the callback.
    pub fn approve(&self, authorize_url: &str, email: &str) -> (String, String, String) {
        let u = Url::parse(authorize_url).expect("authorize url");
        let q: HashMap<String, String> = u.query_pairs().into_owned().collect();
        assert_eq!(
            q.get("client_id").map(String::as_str),
            Some(CLIENT_ID),
            "wrong client_id"
        );
        assert_eq!(
            q.get("code_challenge_method").map(String::as_str),
            Some("S256")
        );
        let code = token();
        self.state.lock().unwrap().codes.insert(
            code.clone(),
            (
                q["code_challenge"].clone(),
                q["redirect_uri"].clone(),
                email.to_owned(),
            ),
        );
        (q["redirect_uri"].clone(), code, q["state"].clone())
    }

    /// Revoke every refresh and access token (user removed the app's access).
    pub fn revoke_all(&self) {
        let mut s = self.state.lock().unwrap();
        s.refresh.clear();
        s.access.clear();
    }

    /// Lifetime of newly issued access tokens.
    pub fn set_token_ttl(&self, secs: u64) {
        self.state.lock().unwrap().token_ttl = secs;
    }

    pub fn issued_access_tokens(&self) -> usize {
        self.state.lock().unwrap().issued_access_tokens
    }

    pub fn caldav_requests(&self) -> usize {
        self.state.lock().unwrap().caldav_requests
    }
}

fn oauth_error(code: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        axum::Json(serde_json::json!({ "error": code })),
    )
        .into_response()
}

fn issue(s: &mut MockState, email: &str, with_refresh: bool) -> serde_json::Value {
    let at = token();
    s.access.insert(
        at.clone(),
        (
            email.to_owned(),
            Instant::now() + Duration::from_secs(s.token_ttl),
        ),
    );
    s.issued_access_tokens += 1;
    let claims =
        URL_SAFE_NO_PAD.encode(serde_json::json!({ "email": email, "sub": "123" }).to_string());
    let mut v = serde_json::json!({
        "access_token": at,
        "expires_in": s.token_ttl,
        "token_type": "Bearer",
        "id_token": format!("eyJhbGciOiJub25lIn0.{claims}.sig"),
    });
    if with_refresh {
        let rt = token();
        s.refresh.insert(rt.clone(), email.to_owned());
        v["refresh_token"] = serde_json::json!(rt);
    }
    v
}

async fn token_endpoint(
    State(st): State<Arc<Mutex<MockState>>>,
    Form(f): Form<HashMap<String, String>>,
) -> Response {
    let mut s = st.lock().unwrap();
    if f.get("client_id").map(String::as_str) != Some(CLIENT_ID)
        || f.get("client_secret").map(String::as_str) != Some(CLIENT_SECRET)
    {
        return (
            StatusCode::UNAUTHORIZED,
            axum::Json(serde_json::json!({ "error": "invalid_client" })),
        )
            .into_response();
    }
    match f.get("grant_type").map(String::as_str) {
        Some("authorization_code") => {
            let Some((challenge, redirect, email)) = f.get("code").and_then(|c| s.codes.remove(c))
            else {
                return oauth_error("invalid_grant");
            };
            let verifier = f.get("code_verifier").cloned().unwrap_or_default();
            if URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())) != challenge
                || f.get("redirect_uri") != Some(&redirect)
            {
                return oauth_error("invalid_grant");
            }
            axum::Json(issue(&mut s, &email, true)).into_response()
        }
        Some("refresh_token") => {
            let Some(email) = f
                .get("refresh_token")
                .and_then(|r| s.refresh.get(r))
                .cloned()
            else {
                return oauth_error("invalid_grant");
            };
            axum::Json(issue(&mut s, &email, false)).into_response()
        }
        _ => oauth_error("unsupported_grant_type"),
    }
}

async fn caldav_proxy(State(st): State<Arc<Mutex<MockState>>>, req: Request) -> Response {
    let bearer = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::to_owned);
    let (email, radicale) = {
        let mut s = st.lock().unwrap();
        s.caldav_requests += 1;
        let valid = bearer
            .and_then(|b| s.access.get(&b).cloned())
            .filter(|(_, exp)| *exp > Instant::now());
        match valid {
            Some((email, _)) => (email, s.radicale.clone()),
            None => return (StatusCode::UNAUTHORIZED, "invalid or expired token").into_response(),
        }
    };
    let (parts, body) = req.into_parts();
    let path = parts
        .uri
        .path_and_query()
        .map(|p| p.as_str())
        .unwrap_or("/");
    let body = to_bytes(body, 64 * 1024 * 1024).await.unwrap_or_default();
    let mut out = reqwest::Client::new()
        .request(
            reqwest::Method::from_bytes(parts.method.as_str().as_bytes()).unwrap(),
            format!("{radicale}{path}"),
        )
        .basic_auth(&email, Some(MockGoogle::RADICALE_PASSWORD))
        .body(body.to_vec());
    for h in ["depth", "content-type", "if-match", "if-none-match"] {
        if let Some(v) = parts.headers.get(h) {
            out = out.header(h, v.as_bytes());
        }
    }
    let resp = match out.send().await {
        Ok(r) => r,
        Err(e) => return (StatusCode::BAD_GATEWAY, e.to_string()).into_response(),
    };
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap();
    let mut headers = HeaderMap::new();
    for h in ["etag", "content-type"] {
        if let Some(v) = resp.headers().get(h) {
            headers.insert(h, HeaderValue::from_bytes(v.as_bytes()).unwrap());
        }
    }
    let bytes = resp.bytes().await.unwrap_or_default();
    (status, headers, Body::from(bytes)).into_response()
}
