//! Server-wide settings managed by admins: the public URL and the OAuth client
//! used for Google sync.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use torg_sync::oauth::{self, Provider, google};

use crate::auth::AdminCtx;
use crate::{Core, Error, Result};

const KEY_PUBLIC_URL: &str = "server.public_url";
const KEY_GOOGLE: &str = "oauth.google";
const KEY_MICROSOFT: &str = "oauth.microsoft";
const MS_SECRET_CONTEXT: &str = "settings:oauth.microsoft:client_secret";
const SECRET_CONTEXT: &str = "settings:oauth.google:client_secret";

/// Path of the OAuth redirect endpoint, relative to the public URL.
pub const OAUTH_CALLBACK_PATH: &str = "/api/sync/oauth/callback";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct StoredGoogle {
    client_id: Option<String>,
    /// Base64 of the encrypted secret.
    client_secret_enc: Option<String>,
    auth_url: Option<String>,
    token_url: Option<String>,
    caldav_principal: Option<String>,
    caldav_primary: Option<String>,
}

/// What admins see (the secret itself is never returned).
#[derive(Debug, Clone, Serialize)]
pub struct GoogleOAuthSettings {
    pub configured: bool,
    pub client_id: Option<String>,
    pub has_client_secret: bool,
    pub auth_url: String,
    pub token_url: String,
    /// `{email}` is replaced by the account's address.
    pub caldav_principal: String,
    pub caldav_primary: String,
    /// The redirect URI to register with Google (requires a public URL).
    pub redirect_uri: Option<String>,
}

/// Update; omitted fields are unchanged, `""` clears (endpoints reset to Google's).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct GoogleOAuthInput {
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub auth_url: Option<String>,
    pub token_url: Option<String>,
    pub caldav_principal: Option<String>,
    pub caldav_primary: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerSettings {
    /// Externally reachable base URL, e.g. `https://org.example.com` (used for OAuth redirects).
    pub public_url: Option<String>,
}

/// Resolved Google configuration for the sync engine.
pub(crate) struct GoogleConfig {
    pub provider: Provider,
    pub caldav_principal: String,
    pub caldav_primary: String,
}

impl GoogleConfig {
    pub fn principal_url(&self, email: &str) -> String {
        self.caldav_principal.replace("{email}", email)
    }
    pub fn primary_url(&self, email: &str) -> String {
        self.caldav_primary.replace("{email}", email)
    }
}

pub(crate) fn get(conn: &Connection, key: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
            r.get(0)
        })
        .optional()?)
}

pub(crate) fn put(conn: &Connection, key: &str, value: Option<&str>) -> Result<()> {
    match value {
        Some(v) => conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = ?2",
            params![key, v],
        )?,
        None => conn.execute("DELETE FROM settings WHERE key = ?1", [key])?,
    };
    Ok(())
}

fn load_google(conn: &Connection) -> Result<StoredGoogle> {
    Ok(get(conn, KEY_GOOGLE)?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default())
}

fn load_public_url(conn: &Connection) -> Result<Option<String>> {
    Ok(get(conn, KEY_PUBLIC_URL)?.and_then(|v| serde_json::from_str(&v).ok()))
}

fn check_url(v: &str, field: &str) -> Result<String> {
    let v = v.trim();
    reqwest_url(v).ok_or_else(|| Error::invalid(format!("{field} must be an http(s) URL")))?;
    Ok(v.trim_end_matches('/').to_owned())
}

fn reqwest_url(v: &str) -> Option<()> {
    let (scheme, rest) = v.split_once("://")?;
    (matches!(scheme, "http" | "https") && !rest.is_empty() && !rest.starts_with('/')).then_some(())
}

fn check_template(v: &str, field: &str) -> Result<String> {
    if !v.contains("{email}") {
        return Err(Error::invalid(format!("{field} must contain {{email}}")));
    }
    reqwest_url(v).ok_or_else(|| Error::invalid(format!("{field} must be an http(s) URL")))?;
    Ok(v.trim().to_owned())
}

fn view(s: &StoredGoogle, public_url: Option<&str>) -> GoogleOAuthSettings {
    GoogleOAuthSettings {
        configured: s.client_id.is_some(),
        client_id: s.client_id.clone(),
        has_client_secret: s.client_secret_enc.is_some(),
        auth_url: s
            .auth_url
            .clone()
            .unwrap_or_else(|| google::AUTH_URL.into()),
        token_url: s
            .token_url
            .clone()
            .unwrap_or_else(|| google::TOKEN_URL.into()),
        caldav_principal: s
            .caldav_principal
            .clone()
            .unwrap_or_else(|| google::CALDAV_PRINCIPAL.into()),
        caldav_primary: s
            .caldav_primary
            .clone()
            .unwrap_or_else(|| google::CALDAV_PRIMARY.into()),
        redirect_uri: public_url.map(|u| format!("{u}{OAUTH_CALLBACK_PATH}")),
    }
}

impl Core {
    pub async fn server_settings(&self, _admin: &AdminCtx) -> Result<ServerSettings> {
        self.db()
            .read(|c| {
                Ok(ServerSettings {
                    public_url: load_public_url(c)?,
                })
            })
            .await
    }

    pub async fn set_server_settings(
        &self,
        _admin: &AdminCtx,
        s: ServerSettings,
    ) -> Result<ServerSettings> {
        let url = s
            .public_url
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .map(|u| check_url(u, "public_url"))
            .transpose()?;
        self.db()
            .write(move |c| {
                let json = url
                    .as_ref()
                    .map(|u| serde_json::to_string(u).expect("string serializes"));
                put(c, KEY_PUBLIC_URL, json.as_deref())?;
                Ok(ServerSettings { public_url: url })
            })
            .await
    }

    pub async fn google_oauth_settings(&self, _admin: &AdminCtx) -> Result<GoogleOAuthSettings> {
        self.db()
            .read(|c| Ok(view(&load_google(c)?, load_public_url(c)?.as_deref())))
            .await
    }

    pub async fn set_google_oauth_settings(
        &self,
        _admin: &AdminCtx,
        input: GoogleOAuthInput,
    ) -> Result<GoogleOAuthSettings> {
        fn opt<F: Fn(&str) -> Result<String>>(
            v: Option<String>,
            f: F,
        ) -> Result<Option<Option<String>>> {
            v.map(|s| {
                if s.trim().is_empty() {
                    Ok(None)
                } else {
                    f(&s).map(Some)
                }
            })
            .transpose()
        }
        let client_id = opt(input.client_id, |v| Ok(v.trim().to_owned()))?;
        let secret = match input.client_secret {
            Some(s) if s.trim().is_empty() => Some(None),
            Some(s) => Some(Some(
                STANDARD.encode(self.secrets().encrypt_str(SECRET_CONTEXT, s.trim())?),
            )),
            None => None,
        };
        let auth_url = opt(input.auth_url, |v| check_url(v, "auth_url"))?;
        let token_url = opt(input.token_url, |v| check_url(v, "token_url"))?;
        let principal = opt(input.caldav_principal, |v| {
            check_template(v, "caldav_principal")
        })?;
        let primary = opt(input.caldav_primary, |v| {
            check_template(v, "caldav_primary")
        })?;
        self.db()
            .write(move |c| {
                let mut s = load_google(c)?;
                if let Some(v) = client_id {
                    s.client_id = v;
                }
                if let Some(v) = secret {
                    s.client_secret_enc = v;
                }
                if let Some(v) = auth_url {
                    s.auth_url = v;
                }
                if let Some(v) = token_url {
                    s.token_url = v;
                }
                if let Some(v) = principal {
                    s.caldav_principal = v;
                }
                if let Some(v) = primary {
                    s.caldav_primary = v;
                }
                put(
                    c,
                    KEY_GOOGLE,
                    Some(&serde_json::to_string(&s).map_err(|e| Error::Internal(e.into()))?),
                )?;
                Ok(view(&s, load_public_url(c)?.as_deref()))
            })
            .await
    }

    /// The Google configuration, or a helpful error if the admin hasn't set it up.
    pub(crate) async fn google_config(&self) -> Result<GoogleConfig> {
        let (s, _) = self.db().read(|c| Ok((load_google(c)?, ()))).await?;
        let client_id = s.client_id.clone().ok_or_else(|| {
            Error::invalid("Google sync isn't set up on this server yet; an admin needs to add a Google OAuth client")
        })?;
        let client_secret = match &s.client_secret_enc {
            Some(enc) => {
                let bytes = STANDARD
                    .decode(enc)
                    .map_err(|e| Error::Internal(e.into()))?;
                Some(
                    self.secrets()
                        .decrypt_str(SECRET_CONTEXT, &bytes)?
                        .to_string(),
                )
            }
            None => None,
        };
        let v = view(&s, None);
        Ok(GoogleConfig {
            provider: Provider {
                auth_url: v.auth_url,
                token_url: v.token_url,
                client_id,
                client_secret,
                scopes: oauth::google::SCOPES.into(),
                extra_params: oauth::google::extra_params(),
            },
            caldav_principal: v.caldav_principal,
            caldav_primary: v.caldav_primary,
        })
    }

    pub(crate) async fn public_callback_url(&self) -> Result<Option<String>> {
        Ok(self
            .db()
            .read(load_public_url)
            .await?
            .map(|u| format!("{u}{OAUTH_CALLBACK_PATH}")))
    }
}

// ---------------------------------------------------------------- Microsoft

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct StoredMicrosoft {
    client_id: Option<String>,
    client_secret_enc: Option<String>,
    tenant: Option<String>,
    auth_url: Option<String>,
    token_url: Option<String>,
    graph_url: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MicrosoftOAuthSettings {
    pub configured: bool,
    pub client_id: Option<String>,
    pub has_client_secret: bool,
    /// "common" (any Microsoft account), "organizations", "consumers" or a tenant id.
    pub tenant: String,
    pub auth_url: String,
    pub token_url: String,
    pub graph_url: String,
    pub redirect_uri: Option<String>,
}

/// Update; omitted fields are unchanged, `""` clears (endpoints reset to Microsoft's).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct MicrosoftOAuthInput {
    pub client_id: Option<String>,
    /// Required for "Web" app registrations; omit for public (desktop) clients.
    pub client_secret: Option<String>,
    pub tenant: Option<String>,
    pub auth_url: Option<String>,
    pub token_url: Option<String>,
    pub graph_url: Option<String>,
}

pub(crate) struct MicrosoftConfig {
    pub provider: Provider,
    pub graph_url: String,
}

fn load_microsoft(conn: &Connection) -> Result<StoredMicrosoft> {
    Ok(get(conn, KEY_MICROSOFT)?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default())
}

fn ms_view(s: &StoredMicrosoft, public_url: Option<&str>) -> MicrosoftOAuthSettings {
    let tenant = s.tenant.clone().unwrap_or_else(|| "common".into());
    MicrosoftOAuthSettings {
        configured: s.client_id.is_some(),
        client_id: s.client_id.clone(),
        has_client_secret: s.client_secret_enc.is_some(),
        auth_url: s
            .auth_url
            .clone()
            .unwrap_or_else(|| oauth::microsoft::AUTH_URL.replace("{tenant}", &tenant)),
        token_url: s
            .token_url
            .clone()
            .unwrap_or_else(|| oauth::microsoft::TOKEN_URL.replace("{tenant}", &tenant)),
        graph_url: s
            .graph_url
            .clone()
            .unwrap_or_else(|| oauth::microsoft::GRAPH_URL.into()),
        tenant,
        redirect_uri: public_url.map(|u| format!("{u}{OAUTH_CALLBACK_PATH}")),
    }
}

fn check_tenant(v: &str) -> Result<String> {
    let v = v.trim();
    if v.is_empty()
        || v.len() > 64
        || !v
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
    {
        return Err(Error::invalid(
            "tenant must be \"common\", \"organizations\", \"consumers\", a tenant id or a domain",
        ));
    }
    Ok(v.to_owned())
}

impl Core {
    pub async fn microsoft_oauth_settings(
        &self,
        _admin: &AdminCtx,
    ) -> Result<MicrosoftOAuthSettings> {
        self.db()
            .read(|c| Ok(ms_view(&load_microsoft(c)?, load_public_url(c)?.as_deref())))
            .await
    }

    pub async fn set_microsoft_oauth_settings(
        &self,
        _admin: &AdminCtx,
        input: MicrosoftOAuthInput,
    ) -> Result<MicrosoftOAuthSettings> {
        fn opt<F: Fn(&str) -> Result<String>>(
            v: Option<String>,
            f: F,
        ) -> Result<Option<Option<String>>> {
            v.map(|s| {
                if s.trim().is_empty() {
                    Ok(None)
                } else {
                    f(&s).map(Some)
                }
            })
            .transpose()
        }
        let client_id = opt(input.client_id, |v| Ok(v.trim().to_owned()))?;
        let secret = match input.client_secret {
            Some(s) if s.trim().is_empty() => Some(None),
            Some(s) => Some(Some(
                STANDARD.encode(self.secrets().encrypt_str(MS_SECRET_CONTEXT, s.trim())?),
            )),
            None => None,
        };
        let tenant = opt(input.tenant, check_tenant)?;
        let auth_url = opt(input.auth_url, |v| check_url(v, "auth_url"))?;
        let token_url = opt(input.token_url, |v| check_url(v, "token_url"))?;
        let graph_url = opt(input.graph_url, |v| check_url(v, "graph_url"))?;
        self.db()
            .write(move |c| {
                let mut s = load_microsoft(c)?;
                if let Some(v) = client_id {
                    s.client_id = v;
                }
                if let Some(v) = secret {
                    s.client_secret_enc = v;
                }
                if let Some(v) = tenant {
                    s.tenant = v;
                }
                if let Some(v) = auth_url {
                    s.auth_url = v;
                }
                if let Some(v) = token_url {
                    s.token_url = v;
                }
                if let Some(v) = graph_url {
                    s.graph_url = v;
                }
                put(
                    c,
                    KEY_MICROSOFT,
                    Some(&serde_json::to_string(&s).map_err(|e| Error::Internal(e.into()))?),
                )?;
                Ok(ms_view(&s, load_public_url(c)?.as_deref()))
            })
            .await
    }

    pub(crate) async fn microsoft_config(&self) -> Result<MicrosoftConfig> {
        let s = self.db().read(load_microsoft).await?;
        let client_id = s.client_id.clone().ok_or_else(|| {
            Error::invalid("Microsoft sync isn't set up on this server yet; an admin needs to add a Microsoft app registration")
        })?;
        let client_secret = match &s.client_secret_enc {
            Some(enc) => {
                let bytes = STANDARD
                    .decode(enc)
                    .map_err(|e| Error::Internal(e.into()))?;
                Some(
                    self.secrets()
                        .decrypt_str(MS_SECRET_CONTEXT, &bytes)?
                        .to_string(),
                )
            }
            None => None,
        };
        let v = ms_view(&s, None);
        Ok(MicrosoftConfig {
            provider: Provider {
                auth_url: v.auth_url,
                token_url: v.token_url,
                client_id,
                client_secret,
                scopes: oauth::microsoft::SCOPES.into(),
                extra_params: Vec::new(),
            },
            graph_url: v.graph_url,
        })
    }
}
