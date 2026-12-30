//! Model provider profiles: connection settings for a model server.
//!
//! *Shared* profiles (no owner) are managed by admins and usable by every user.
//! *Personal* profiles belong to one user and are invisible to everyone else.
//! API keys are encrypted at rest and never returned by the API.

use std::sync::Arc;

use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use torg_providers::{ChatProvider, ModelInfo, OpenAiCompat, normalize_base_url};
use uuid::Uuid;

use crate::auth::{AdminCtx, UserCtx};
use crate::db::{ms_to_dt, now_ms, opt_uuid_at, uuid_at};
use crate::{Core, Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    /// Any OpenAI-compatible `/v1/chat/completions` server.
    #[default]
    OpenaiCompat,
}

impl ProviderKind {
    fn as_str(self) -> &'static str {
        match self {
            ProviderKind::OpenaiCompat => "openai_compat",
        }
    }
    fn parse(s: &str) -> rusqlite::Result<Self> {
        match s {
            "openai_compat" => Ok(ProviderKind::OpenaiCompat),
            other => Err(rusqlite::Error::FromSqlConversionFailure(
                0,
                rusqlite::types::Type::Text,
                format!("unknown provider kind {other:?}").into(),
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    Shared,
    Personal,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProviderProfile {
    pub id: Uuid,
    pub name: String,
    pub kind: ProviderKind,
    pub base_url: String,
    pub default_model: Option<String>,
    pub has_api_key: bool,
    /// The model accepts images.
    pub vision: bool,
    pub scope: Scope,
    /// Whether the requesting user may edit or delete this profile.
    pub can_edit: bool,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    #[serde(skip)]
    pub(crate) owner_id: Option<Uuid>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NewProvider {
    pub name: String,
    #[serde(default)]
    pub kind: ProviderKind,
    pub base_url: String,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub default_model: Option<String>,
    #[serde(default)]
    pub vision: bool,
    /// Create a shared profile (admins only).
    #[serde(default)]
    pub shared: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ProviderPatch {
    pub name: Option<String>,
    pub base_url: Option<String>,
    /// New API key; an empty string removes the key.
    pub api_key: Option<String>,
    /// New default model; an empty string clears it.
    pub default_model: Option<String>,
    pub vision: Option<bool>,
}

const COLS: &str = "id, owner_id, name, kind, base_url, api_key_enc IS NOT NULL, default_model, created_at, updated_at, vision";

fn from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ProviderProfile> {
    let owner_id = opt_uuid_at(r, 1)?;
    Ok(ProviderProfile {
        id: uuid_at(r, 0)?,
        name: r.get(2)?,
        kind: ProviderKind::parse(&r.get::<_, String>(3)?)?,
        base_url: r.get(4)?,
        has_api_key: r.get(5)?,
        default_model: r.get(6)?,
        vision: r.get(9)?,
        scope: if owner_id.is_some() {
            Scope::Personal
        } else {
            Scope::Shared
        },
        can_edit: false,
        created_at: ms_to_dt(r.get(7)?),
        updated_at: ms_to_dt(r.get(8)?),
        owner_id,
    })
}

fn with_permissions(mut p: ProviderProfile, ctx: Option<&UserCtx>) -> ProviderProfile {
    p.can_edit = match (p.owner_id, ctx) {
        (_, None) => true, // local operator
        (Some(owner), Some(c)) => owner == c.user_id(),
        (None, Some(c)) => c.is_admin(),
    };
    p
}

/// Load a profile the user is allowed to *use* (shared, or their own).
/// Other users' personal profiles are reported as `NotFound`.
pub(crate) fn get_usable(conn: &Connection, ctx: &UserCtx, id: Uuid) -> Result<ProviderProfile> {
    let p = conn
        .query_row(
            &format!("SELECT {COLS} FROM providers WHERE id = ?1"),
            [id.to_string()],
            from_row,
        )
        .optional()?
        .ok_or(Error::NotFound)?;
    match p.owner_id {
        Some(owner) if owner != ctx.user_id() => Err(Error::NotFound),
        _ => Ok(with_permissions(p, Some(ctx))),
    }
}

/// The first shared profile that has a default model: used when a user hasn't
/// picked a model, so a server with one admin-configured model works out of the box.
pub(crate) fn fallback_shared(conn: &Connection) -> Result<Option<ProviderProfile>> {
    Ok(conn
        .query_row(
            &format!(
                "SELECT {COLS} FROM providers WHERE owner_id IS NULL AND default_model IS NOT NULL
                 ORDER BY created_at LIMIT 1"
            ),
            [],
            from_row,
        )
        .optional()?)
}

fn clean_name(name: &str) -> Result<String> {
    let n = name.trim();
    if n.is_empty() || n.chars().count() > 64 {
        return Err(Error::invalid("provider name must be 1-64 characters"));
    }
    Ok(n.to_owned())
}

fn clean_model(model: Option<&str>) -> Result<Option<String>> {
    match model.map(str::trim) {
        None | Some("") => Ok(None),
        Some(m) if m.len() > 200 => Err(Error::invalid("model name is too long")),
        Some(m) => Ok(Some(m.to_owned())),
    }
}

fn clean_url(url: &str) -> Result<String> {
    normalize_base_url(url).map_err(|e| Error::invalid(e.to_string()))
}

/// Refuse URLs the owner may not reach (caught again at connect time).
fn check_access(url: &str, access: torg_net::Access) -> Result<()> {
    let u = reqwest::Url::parse(url).map_err(|e| Error::invalid(e.to_string()))?;
    torg_net::check_url(&u, access).map_err(|e| Error::invalid(e.to_string()))
}

fn key_context(id: Uuid) -> String {
    format!("provider:{id}:api_key")
}

impl Core {
    fn encrypt_key(&self, id: Uuid, key: Option<&str>) -> Result<Option<Vec<u8>>> {
        match key.map(str::trim).filter(|k| !k.is_empty()) {
            Some(k) => Ok(Some(self.secrets().encrypt_str(&key_context(id), k)?)),
            None => Ok(None),
        }
    }

    async fn insert_provider(
        &self,
        owner: Option<Uuid>,
        new: NewProvider,
    ) -> Result<ProviderProfile> {
        let name = clean_name(&new.name)?;
        let base_url = clean_url(&new.base_url)?;
        let model = clean_model(new.default_model.as_deref())?;
        let id = Uuid::now_v7();
        let key = self.encrypt_key(id, new.api_key.as_deref())?;
        let kind = new.kind;
        let vision = new.vision;
        self.db()
            .write(move |c| {
                let now = now_ms();
                c.execute(
                    "INSERT INTO providers (id, owner_id, name, kind, base_url, api_key_enc, default_model, created_at, updated_at, vision)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8, ?9)",
                    params![
                        id.to_string(),
                        owner.map(|o| o.to_string()),
                        name,
                        kind.as_str(),
                        base_url,
                        key,
                        model,
                        now,
                        vision
                    ],
                )?;
                Ok(c.query_row(&format!("SELECT {COLS} FROM providers WHERE id = ?1"), [id.to_string()], from_row)?)
            })
            .await
    }

    /// Create a profile: personal by default, shared if `new.shared` (admins only).
    pub async fn create_provider(
        &self,
        ctx: &UserCtx,
        new: NewProvider,
    ) -> Result<ProviderProfile> {
        let owner = if new.shared {
            ctx.require_admin()?;
            None
        } else {
            Some(ctx.user_id())
        };
        check_access(&clean_url(&new.base_url)?, self.access_for(owner).await?)?;
        let p = self.insert_provider(owner, new).await?;
        Ok(with_permissions(p, Some(ctx)))
    }

    /// Create a shared profile from the local CLI.
    pub async fn create_shared_provider(
        &self,
        _admin: &AdminCtx,
        new: NewProvider,
    ) -> Result<ProviderProfile> {
        let p = self.insert_provider(None, new).await?;
        Ok(with_permissions(p, None))
    }

    /// Shared profiles plus the caller's own personal profiles.
    pub async fn list_providers(&self, ctx: &UserCtx) -> Result<Vec<ProviderProfile>> {
        let uid = ctx.user_id().to_string();
        let list = self
            .db()
            .read(move |c| {
                let mut stmt = c.prepare(&format!(
                    "SELECT {COLS} FROM providers WHERE owner_id IS NULL OR owner_id = ?1
                     ORDER BY owner_id IS NOT NULL, name COLLATE NOCASE"
                ))?;
                let rows = stmt.query_map([uid], from_row)?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await?;
        Ok(list
            .into_iter()
            .map(|p| with_permissions(p, Some(ctx)))
            .collect())
    }

    /// All shared profiles (local CLI).
    pub async fn list_shared_providers(&self, _admin: &AdminCtx) -> Result<Vec<ProviderProfile>> {
        let list = self
            .db()
            .read(|c| {
                let mut stmt = c.prepare(&format!(
                    "SELECT {COLS} FROM providers WHERE owner_id IS NULL ORDER BY name COLLATE NOCASE"
                ))?;
                let rows = stmt.query_map([], from_row)?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await?;
        Ok(list
            .into_iter()
            .map(|p| with_permissions(p, None))
            .collect())
    }

    pub async fn get_provider(&self, ctx: &UserCtx, id: Uuid) -> Result<ProviderProfile> {
        let ctx2 = ctx.clone();
        self.db().read(move |c| get_usable(c, &ctx2, id)).await
    }

    async fn editable_provider(&self, ctx: &UserCtx, id: Uuid) -> Result<ProviderProfile> {
        let p = self.get_provider(ctx, id).await?;
        if !p.can_edit {
            return Err(Error::Forbidden);
        }
        Ok(p)
    }

    pub async fn update_provider(
        &self,
        ctx: &UserCtx,
        id: Uuid,
        patch: ProviderPatch,
    ) -> Result<ProviderProfile> {
        let existing = self.editable_provider(ctx, id).await?;
        let name = patch.name.as_deref().map(clean_name).transpose()?;
        let base_url = patch.base_url.as_deref().map(clean_url).transpose()?;
        if let Some(u) = &base_url {
            check_access(u, self.access_for(existing.owner_id).await?)?;
        }
        // Some(None) = clear, Some(Some(x)) = set, None = keep.
        let model = patch
            .default_model
            .as_deref()
            .map(|m| clean_model(Some(m)))
            .transpose()?;
        let key = match patch.api_key.as_deref() {
            Some(k) => Some(self.encrypt_key(id, Some(k))?),
            None => None,
        };
        let p = self
            .db()
            .write(move |c| {
                let tx = c.transaction()?;
                if let Some(n) = name {
                    tx.execute(
                        "UPDATE providers SET name = ?2 WHERE id = ?1",
                        params![id.to_string(), n],
                    )?;
                }
                if let Some(u) = base_url {
                    tx.execute(
                        "UPDATE providers SET base_url = ?2 WHERE id = ?1",
                        params![id.to_string(), u],
                    )?;
                }
                if let Some(m) = model {
                    tx.execute(
                        "UPDATE providers SET default_model = ?2 WHERE id = ?1",
                        params![id.to_string(), m],
                    )?;
                }
                if let Some(v) = patch.vision {
                    tx.execute(
                        "UPDATE providers SET vision = ?2 WHERE id = ?1",
                        params![id.to_string(), v],
                    )?;
                }
                if let Some(k) = key {
                    tx.execute(
                        "UPDATE providers SET api_key_enc = ?2 WHERE id = ?1",
                        params![id.to_string(), k],
                    )?;
                }
                tx.execute(
                    "UPDATE providers SET updated_at = ?2 WHERE id = ?1",
                    params![id.to_string(), now_ms()],
                )?;
                let p = tx.query_row(
                    &format!("SELECT {COLS} FROM providers WHERE id = ?1"),
                    [id.to_string()],
                    from_row,
                )?;
                tx.commit()?;
                Ok(p)
            })
            .await?;
        Ok(with_permissions(p, Some(ctx)))
    }

    pub async fn delete_provider(&self, ctx: &UserCtx, id: Uuid) -> Result<()> {
        self.editable_provider(ctx, id).await?;
        self.db()
            .write(move |c| {
                c.execute("DELETE FROM providers WHERE id = ?1", [id.to_string()])?;
                Ok(())
            })
            .await
    }

    /// Build a client for a profile the user may use.
    pub(crate) async fn provider_client(
        &self,
        profile: &ProviderProfile,
    ) -> Result<Arc<dyn ChatProvider>> {
        #[cfg(test)]
        if let Some(p) = self.inner.test_provider.lock().unwrap().clone() {
            return Ok(p);
        }
        let id = profile.id;
        let enc: Option<Vec<u8>> = self
            .db()
            .read(move |c| {
                Ok(c.query_row(
                    "SELECT api_key_enc FROM providers WHERE id = ?1",
                    [id.to_string()],
                    |r| r.get(0),
                )?)
            })
            .await?;
        let key = match enc {
            Some(enc) => Some(
                self.secrets()
                    .decrypt_str(&key_context(id), &enc)?
                    .to_string(),
            ),
            None => None,
        };
        match profile.kind {
            ProviderKind::OpenaiCompat => {
                let access = self.access_for(profile.owner_id).await?;
                let client = OpenAiCompat::new(&profile.base_url, key)
                    .and_then(|c| c.with_access(access))
                    .map_err(|e| Error::invalid(e.to_string()))?;
                Ok(Arc::new(client))
            }
        }
    }

    /// List the models a provider offers. Doubles as a connection test.
    pub async fn provider_models(&self, ctx: &UserCtx, id: Uuid) -> Result<Vec<ModelInfo>> {
        let profile = self.get_provider(ctx, id).await?;
        let client = self.provider_client(&profile).await?;
        client.list_models().await.map_err(Error::upstream)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Role;
    use crate::testutil::{self, login};

    fn new(name: &str, shared: bool) -> NewProvider {
        NewProvider {
            name: name.into(),
            kind: ProviderKind::OpenaiCompat,
            // Shared (admin) profiles may use local servers; personal ones may not.
            base_url: if shared {
                "http://localhost:8080"
            } else {
                "https://api.example.com"
            }
            .into(),
            api_key: Some("sk-secret".into()),
            default_model: Some("m1".into()),
            vision: false,
            shared,
        }
    }

    #[tokio::test]
    async fn visibility_and_permissions() {
        let core = testutil::core().await;
        let admin = login(&core, "admin", Role::Admin).await;
        let bob = login(&core, "bob", Role::User).await;
        let carol = login(&core, "carol", Role::User).await;

        assert!(matches!(
            core.create_provider(&bob, new("x", true)).await,
            Err(Error::Forbidden)
        ));
        let shared = core
            .create_provider(&admin, new("Basalt", true))
            .await
            .unwrap();
        assert_eq!(shared.base_url, "http://localhost:8080/v1");
        assert!(shared.has_api_key);
        let bobs = core
            .create_provider(&bob, new("Bob's OpenAI", false))
            .await
            .unwrap();

        let names = |v: Vec<ProviderProfile>| {
            v.into_iter()
                .map(|p| (p.name, p.can_edit))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names(core.list_providers(&bob).await.unwrap()),
            vec![("Basalt".into(), false), ("Bob's OpenAI".into(), true)]
        );
        assert_eq!(
            names(core.list_providers(&carol).await.unwrap()),
            vec![("Basalt".into(), false)]
        );
        assert_eq!(
            names(core.list_providers(&admin).await.unwrap()),
            vec![("Basalt".into(), true)]
        );

        // Carol can't see or touch Bob's profile; Bob can't edit the shared one.
        assert!(matches!(
            core.get_provider(&carol, bobs.id).await,
            Err(Error::NotFound)
        ));
        assert!(matches!(
            core.delete_provider(&carol, bobs.id).await,
            Err(Error::NotFound)
        ));
        assert!(matches!(
            core.delete_provider(&admin, bobs.id).await,
            Err(Error::NotFound)
        ));
        assert!(matches!(
            core.update_provider(&bob, shared.id, ProviderPatch::default())
                .await,
            Err(Error::Forbidden)
        ));

        let p = core
            .update_provider(
                &bob,
                bobs.id,
                ProviderPatch {
                    api_key: Some(String::new()),
                    default_model: Some(String::new()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(!p.has_api_key);
        assert_eq!(p.default_model, None);
        core.delete_provider(&bob, bobs.id).await.unwrap();
    }

    #[tokio::test]
    async fn api_key_is_encrypted_at_rest() {
        let core = testutil::core().await;
        let admin = login(&core, "admin", Role::Admin).await;
        let p = core
            .create_provider(&admin, new("Basalt", true))
            .await
            .unwrap();
        let id = p.id;
        let raw: Vec<u8> = core
            .db()
            .read(move |c| {
                Ok(c.query_row(
                    "SELECT api_key_enc FROM providers WHERE id = ?1",
                    [id.to_string()],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap();
        assert!(!raw.windows(9).any(|w| w == b"sk-secret"));
        assert_eq!(
            &*core.secrets().decrypt_str(&key_context(id), &raw).unwrap(),
            "sk-secret"
        );
    }

    #[tokio::test]
    async fn rejects_bad_urls() {
        let core = testutil::core().await;
        let bob = login(&core, "bob", Role::User).await;
        let mut n = new("x", false);
        n.base_url = "file:///etc/passwd".into();
        assert!(matches!(
            core.create_provider(&bob, n).await,
            Err(Error::Invalid(_))
        ));
    }
}
