//! OAuth 2.0 authorization-code flow with PKCE (RFC 6749, RFC 7636), as used
//! for Google CalDAV. Endpoints are configurable so tests can use a mock server.

use std::sync::OnceLock;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jiff_free::now_unix;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Google's endpoints and the scopes needed for CalDAV access.
pub mod google {
    pub const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
    pub const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
    /// `openid email` returns an ID token naming the account; `calendar` grants CalDAV.
    pub const SCOPES: &str = "openid email https://www.googleapis.com/auth/calendar";
    /// `{email}` is replaced with the account's address.
    pub const CALDAV_PRINCIPAL: &str =
        "https://apidata.googleusercontent.com/caldav/v2/{email}/user";
    pub const CALDAV_PRIMARY: &str =
        "https://apidata.googleusercontent.com/caldav/v2/{email}/events/";

    /// Return a refresh token, and ask for consent so one is always issued.
    pub fn extra_params() -> Vec<(String, String)> {
        vec![
            ("access_type".into(), "offline".into()),
            ("prompt".into(), "consent".into()),
        ]
    }
}

/// Microsoft identity platform (v2) and Graph.
pub mod microsoft {
    /// `{tenant}`: "common" (personal + work accounts), "organizations", "consumers" or a tenant id.
    pub const AUTH_URL: &str = "https://login.microsoftonline.com/{tenant}/oauth2/v2.0/authorize";
    pub const TOKEN_URL: &str = "https://login.microsoftonline.com/{tenant}/oauth2/v2.0/token";
    /// `offline_access` returns a refresh token; Microsoft rotates it on every refresh.
    pub const SCOPES: &str =
        "openid email offline_access https://graph.microsoft.com/Calendars.ReadWrite";
    pub const GRAPH_URL: &str = "https://graph.microsoft.com/v1.0";
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The grant was revoked or expired: the user must sign in again.
    #[error("authorization expired or was revoked; sign in again")]
    InvalidGrant,
    #[error("could not reach the authorization server: {0}")]
    Connect(String),
    #[error("authorization server error: {0}")]
    Server(String),
    #[error("invalid OAuth configuration: {0}")]
    Config(String),
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone)]
pub struct Provider {
    pub auth_url: String,
    pub token_url: String,
    pub client_id: String,
    pub client_secret: Option<String>,
    pub scopes: String,
    /// Provider-specific authorize parameters (e.g. Google's `access_type=offline`).
    pub extra_params: Vec<(String, String)>,
}

/// Tokens as stored (encrypted) on a sync account.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
    /// Unix seconds.
    pub expires_at: i64,
    /// From the ID token, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
}

impl std::fmt::Debug for Tokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tokens")
            .field("expires_at", &self.expires_at)
            .field("email", &self.email)
            .finish_non_exhaustive()
    }
}

impl Tokens {
    /// True if the access token expires within `margin_secs`.
    pub fn expires_within(&self, margin_secs: i64) -> bool {
        self.expires_at - margin_secs <= now_unix()
    }
}

/// PKCE verifier + S256 challenge.
pub struct Pkce {
    pub verifier: String,
    pub challenge: String,
}

impl Pkce {
    pub fn new() -> Self {
        let mut bytes = [0u8; 32];
        rand::fill(&mut bytes);
        Self::from_verifier(URL_SAFE_NO_PAD.encode(bytes))
    }

    pub fn from_verifier(verifier: String) -> Self {
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        Self {
            verifier,
            challenge,
        }
    }
}

impl Default for Pkce {
    fn default() -> Self {
        Self::new()
    }
}

/// Random opaque value for the `state` parameter.
pub fn random_state() -> String {
    let mut bytes = [0u8; 32];
    rand::fill(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

fn http() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("HTTP client configuration is valid")
    })
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: Option<i64>,
    #[serde(default)]
    id_token: Option<String>,
}

#[derive(Deserialize)]
struct ErrorResponse {
    error: String,
    #[serde(default)]
    error_description: Option<String>,
}

impl Provider {
    /// URL to send the user's browser to.
    pub fn authorize_url(&self, redirect_uri: &str, state: &str, pkce: &Pkce) -> Result<String> {
        let mut url =
            Url::parse(&self.auth_url).map_err(|e| Error::Config(format!("auth_url: {e}")))?;
        url.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", &self.client_id)
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("scope", &self.scopes)
            .append_pair("state", state)
            .append_pair("code_challenge", &pkce.challenge)
            .append_pair("code_challenge_method", "S256");
        for (k, v) in &self.extra_params {
            url.query_pairs_mut().append_pair(k, v);
        }
        Ok(url.into())
    }

    pub async fn exchange_code(
        &self,
        code: &str,
        verifier: &str,
        redirect_uri: &str,
    ) -> Result<Tokens> {
        let mut form = vec![
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("client_id", &self.client_id),
            ("code_verifier", verifier),
        ];
        if let Some(s) = &self.client_secret {
            form.push(("client_secret", s));
        }
        self.token_request(&form, None).await
    }

    /// Get a new access token. Keeps `old.refresh_token` if the server doesn't rotate it.
    pub async fn refresh(&self, old: &Tokens) -> Result<Tokens> {
        let rt = old.refresh_token.as_deref().ok_or(Error::InvalidGrant)?;
        let mut form = vec![
            ("grant_type", "refresh_token"),
            ("refresh_token", rt),
            ("client_id", &self.client_id),
        ];
        if let Some(s) = &self.client_secret {
            form.push(("client_secret", s));
        }
        self.token_request(&form, Some(old)).await
    }

    async fn token_request(&self, form: &[(&str, &str)], old: Option<&Tokens>) -> Result<Tokens> {
        let resp = http()
            .post(&self.token_url)
            .header(reqwest::header::ACCEPT, "application/json")
            .form(form)
            .send()
            .await
            .map_err(|e| Error::Connect(e.to_string()))?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| Error::Connect(e.to_string()))?;
        if !status.is_success() {
            if let Ok(e) = serde_json::from_str::<ErrorResponse>(&text) {
                if e.error == "invalid_grant" {
                    return Err(Error::InvalidGrant);
                }
                return Err(Error::Server(format!(
                    "{}: {}",
                    e.error,
                    e.error_description.unwrap_or_default()
                )));
            }
            return Err(Error::Server(format!("HTTP {status}")));
        }
        let t: TokenResponse = serde_json::from_str(&text)
            .map_err(|e| Error::Server(format!("bad token response: {e}")))?;
        Ok(Tokens {
            access_token: t.access_token,
            refresh_token: t
                .refresh_token
                .or_else(|| old.and_then(|o| o.refresh_token.clone())),
            expires_at: now_unix() + t.expires_in.unwrap_or(3600).clamp(0, 86_400 * 30),
            email: t
                .id_token
                .as_deref()
                .and_then(id_token_email)
                .or_else(|| old.and_then(|o| o.email.clone())),
        })
    }
}

/// The `email` claim of an ID token. The token came straight from the token
/// endpoint over TLS, so (per OpenID Connect Core §3.1.3.7) its signature need
/// not be checked; only the claim is read, never trusted for anything else.
fn id_token_email(jwt: &str) -> Option<String> {
    let payload = jwt.split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?;
    let v: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    // Microsoft often omits `email`; `preferred_username` is the sign-in address.
    let email = v
        .get("email")
        .or_else(|| v.get("preferred_username"))?
        .as_str()?;
    let ok =
        email.len() <= 254 && email.contains('@') && !email.contains(['/', '\\', '?', '#', ' ']);
    ok.then(|| email.to_owned())
}

/// Accept only redirect URIs we can safely hand an authorization code to:
/// the server's own callback, or a loopback address (desktop app, RFC 8252).
pub fn is_loopback_redirect(uri: &str) -> bool {
    let Ok(u) = Url::parse(uri) else { return false };
    u.scheme() == "http"
        && matches!(
            u.host_str(),
            Some("127.0.0.1") | Some("[::1]") | Some("localhost")
        )
        && u.username().is_empty()
        && u.password().is_none()
        && u.fragment().is_none()
}

mod jiff_free {
    pub fn now_unix() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_matches_rfc7636_example() {
        let p = Pkce::from_verifier("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk".into());
        assert_eq!(p.challenge, "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
        assert_ne!(Pkce::new().verifier, Pkce::new().verifier);
    }

    #[test]
    fn authorize_url_has_required_parameters() {
        let p = Provider {
            auth_url: google::AUTH_URL.into(),
            token_url: google::TOKEN_URL.into(),
            client_id: "cid".into(),
            client_secret: None,
            scopes: google::SCOPES.into(),
            extra_params: google::extra_params(),
        };
        let pkce = Pkce::new();
        let u = Url::parse(
            &p.authorize_url("http://127.0.0.1:9/cb", "st&ate", &pkce)
                .unwrap(),
        )
        .unwrap();
        let q: std::collections::HashMap<_, _> = u.query_pairs().into_owned().collect();
        assert_eq!(q["state"], "st&ate");
        assert_eq!(q["code_challenge"], pkce.challenge);
        assert_eq!(q["code_challenge_method"], "S256");
        assert_eq!(q["access_type"], "offline");
        assert_eq!(q["redirect_uri"], "http://127.0.0.1:9/cb");
    }

    #[test]
    fn id_token_email_claim() {
        let payload = URL_SAFE_NO_PAD.encode(br#"{"email":"lam@example.com","sub":"1"}"#);
        assert_eq!(
            id_token_email(&format!("h.{payload}.s")).as_deref(),
            Some("lam@example.com")
        );
        let ms = URL_SAFE_NO_PAD.encode(br#"{"preferred_username":"lam@contoso.com"}"#);
        assert_eq!(
            id_token_email(&format!("h.{ms}.s")).as_deref(),
            Some("lam@contoso.com")
        );
        let evil = URL_SAFE_NO_PAD.encode(br#"{"email":"x@y/../../admin"}"#);
        assert_eq!(id_token_email(&format!("h.{evil}.s")), None);
        assert_eq!(id_token_email("garbage"), None);
    }

    #[test]
    fn redirect_uri_allowlist() {
        assert!(is_loopback_redirect("http://127.0.0.1:53682/cb"));
        assert!(is_loopback_redirect("http://localhost:8000/"));
        assert!(!is_loopback_redirect("https://evil.example/cb"));
        assert!(!is_loopback_redirect("http://127.0.0.1.evil.example/cb"));
        assert!(!is_loopback_redirect("http://user@127.0.0.1/cb"));
        assert!(!is_loopback_redirect("javascript:alert(1)"));
    }
}
