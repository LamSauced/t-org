//! Calendar sync engine (two-way or pull-only), CalDAV for now.
//!
//! Model: a *link* mirrors one local calendar to one remote collection. Each
//! iCalendar UID in the calendar is one remote resource (`sync_resources`
//! remembers its href, ETag and the local revision last synced).
//!
//! One sync run per link:
//! 1. **Pull** remote changes (RFC 6578 sync-collection; full listing as a
//!    fallback) and apply them. If the local copy was edited since the last
//!    sync, the remote version wins and the local version is saved in
//!    `sync_conflicts` so the user can restore it.
//! 2. **Push** (two-way only) local creations/edits (`rev > synced_rev`) with
//!    `If-Match`/`If-None-Match`, then local deletions (tombstones).
//!    A precondition failure means the server changed meanwhile; the item is
//!    left for the next pull, which handles it as above.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use torg_calendar::ItemData;
use torg_calendar::model::{parse_calendar, write_calendar};
use torg_sync::caldav::{self, Client, Credentials, RemoteCalendar};
use torg_sync::google::GoogleClient;
use torg_sync::graph::GraphClient;
use torg_sync::oauth;

use crate::sync_remote::{GoogleRemote, GraphRemote, Known, Remote};
use uuid::Uuid;

use crate::auth::UserCtx;
use crate::calendar::{
    CAL_COLS, Calendar, ITEM_COLS, Item, cal_from_row, item_from_row, owned_calendar, store_item,
};
use crate::db::{ms_to_dt, now_ms, uuid_at};
use crate::reminders::ServerEvent;
use crate::{Core, Error, Result};

/// Background sync interval.
const SYNC_INTERVAL: Duration = Duration::from_secs(5 * 60);

// ------------------------------------------------------------------ types

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncMode {
    TwoWay,
    PullOnly,
}

impl SyncMode {
    fn as_str(self) -> &'static str {
        match self {
            SyncMode::TwoWay => "two_way",
            SyncMode::PullOnly => "pull_only",
        }
    }
    fn parse(s: &str) -> SyncMode {
        if s == "pull_only" {
            SyncMode::PullOnly
        } else {
            SyncMode::TwoWay
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SyncAccount {
    pub id: Uuid,
    pub kind: String,
    pub name: String,
    pub base_url: String,
    pub username: Option<String>,
    /// "ok", "error" or "needs_auth" (credentials rejected; update them).
    pub status: String,
    pub last_error: Option<String>,
    pub last_sync_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub links: Vec<SyncLink>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SyncLink {
    pub id: Uuid,
    pub calendar_id: Uuid,
    pub remote_url: String,
    pub remote_name: Option<String>,
    pub mode: SyncMode,
    pub last_sync_at: Option<Timestamp>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NewCaldavAccount {
    #[serde(default)]
    pub name: Option<String>,
    /// Server URL; discovery follows `/.well-known/caldav` from there.
    pub base_url: String,
    pub username: String,
    pub password: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct AccountPatch {
    pub name: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiscoveredCalendar {
    pub url: String,
    pub name: Option<String>,
    pub color: Option<String>,
    pub components: Vec<String>,
    pub writable: bool,
    /// Local calendar already linked to it, if any.
    pub linked_calendar_id: Option<Uuid>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LinkInput {
    pub remote_url: String,
    #[serde(default = "default_mode")]
    pub mode: SyncMode,
    /// Link an existing local calendar (its events are merged and pushed);
    /// omitted = create a new local calendar named after the remote one.
    #[serde(default)]
    pub calendar_id: Option<Uuid>,
}

fn default_mode() -> SyncMode {
    SyncMode::TwoWay
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct LinkReport {
    pub link_id: Uuid,
    pub calendar_id: Uuid,
    pub pulled_changed: usize,
    pub pulled_deleted: usize,
    pub pushed_changed: usize,
    pub pushed_deleted: usize,
    pub conflicts: usize,
    /// Remote resources that couldn't be imported.
    pub skipped: Vec<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SyncConflict {
    pub id: Uuid,
    pub calendar_id: Uuid,
    pub uid: String,
    pub summary: String,
    pub reason: String,
    /// The local version that was replaced (iCalendar).
    pub local_ics: String,
    pub created_at: Timestamp,
}

// ---------------------------------------------------------------- storage

struct AccountRow {
    id: Uuid,
    user_id: Uuid,
    kind: String,
    base_url: String,
    username: Option<String>,
    secret_enc: Option<Vec<u8>>,
}

struct LinkRow {
    id: Uuid,
    calendar_id: Uuid,
    remote_url: String,
    mode: SyncMode,
    sync_token: Option<String>,
}

struct Resource {
    href: String,
    etag: Option<String>,
    synced_rev: i64,
}

fn secret_context(account: Uuid) -> String {
    format!("sync_account:{account}:secret")
}

const ACCOUNT_COLS: &str =
    "id, kind, name, base_url, username, status, last_error, last_sync_at, created_at";

fn account_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<SyncAccount> {
    Ok(SyncAccount {
        id: uuid_at(r, 0)?,
        kind: r.get(1)?,
        name: r.get(2)?,
        base_url: r.get(3)?,
        username: r.get(4)?,
        status: r.get(5)?,
        last_error: r.get(6)?,
        last_sync_at: r.get::<_, Option<i64>>(7)?.map(ms_to_dt),
        created_at: ms_to_dt(r.get(8)?),
        links: Vec::new(),
    })
}

fn links_of(conn: &Connection, account: Uuid) -> Result<Vec<SyncLink>> {
    let mut stmt = conn.prepare(
        "SELECT id, calendar_id, remote_url, remote_name, mode, last_sync_at, last_error FROM sync_links
         WHERE account_id = ?1 ORDER BY remote_name",
    )?;
    let rows = stmt.query_map([account.to_string()], |r| {
        Ok(SyncLink {
            id: uuid_at(r, 0)?,
            calendar_id: uuid_at(r, 1)?,
            remote_url: r.get(2)?,
            remote_name: r.get(3)?,
            mode: SyncMode::parse(&r.get::<_, String>(4)?),
            last_sync_at: r.get::<_, Option<i64>>(5)?.map(ms_to_dt),
            last_error: r.get(6)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn owned_account(conn: &Connection, user: Uuid, id: Uuid) -> Result<SyncAccount> {
    let mut a = conn
        .query_row(
            &format!("SELECT {ACCOUNT_COLS} FROM sync_accounts WHERE id = ?1 AND user_id = ?2"),
            params![id.to_string(), user.to_string()],
            account_from_row,
        )
        .optional()?
        .ok_or(Error::NotFound)?;
    a.links = links_of(conn, id)?;
    Ok(a)
}

fn account_row(conn: &Connection, id: Uuid) -> Result<AccountRow> {
    conn.query_row(
        "SELECT id, user_id, base_url, username, secret_enc, kind FROM sync_accounts WHERE id = ?1",
        [id.to_string()],
        |r| {
            Ok(AccountRow {
                id: uuid_at(r, 0)?,
                user_id: uuid_at(r, 1)?,
                base_url: r.get(2)?,
                username: r.get(3)?,
                secret_enc: r.get(4)?,
                kind: r.get(5)?,
            })
        },
    )
    .optional()?
    .ok_or(Error::NotFound)
}

fn load_resources(conn: &Connection, link: Uuid) -> Result<HashMap<String, Resource>> {
    let mut stmt =
        conn.prepare("SELECT uid, href, etag, synced_rev FROM sync_resources WHERE link_id = ?1")?;
    let rows = stmt.query_map([link.to_string()], |r| {
        Ok((
            r.get::<_, String>(0)?,
            Resource {
                href: r.get(1)?,
                etag: r.get(2)?,
                synced_rev: r.get(3)?,
            },
        ))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn group_items(conn: &Connection, calendar: Uuid, uid: &str) -> Result<Vec<Item>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {ITEM_COLS} FROM cal_items WHERE calendar_id = ?1 AND uid = ?2 ORDER BY recurrence_id IS NOT NULL, rowid"
    ))?;
    let rows = stmt.query_map(params![calendar.to_string(), uid], item_from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn group_rev(conn: &Connection, calendar: Uuid, uid: &str) -> Result<Option<i64>> {
    Ok(conn.query_row(
        "SELECT MAX(rev) FROM cal_items WHERE calendar_id = ?1 AND uid = ?2",
        params![calendar.to_string(), uid],
        |r| r.get(0),
    )?)
}

fn group_ics(items: &[Item]) -> String {
    let refs: Vec<_> = items.iter().map(|i| (i.kind, &i.data)).collect();
    write_calendar(None, &refs, Timestamp::now())
}

fn record_conflict(
    conn: &Connection,
    user: Uuid,
    calendar: Uuid,
    local: &[Item],
    reason: &str,
) -> Result<()> {
    let Some(first) = local.first() else {
        return Ok(());
    };
    conn.execute(
        "INSERT INTO sync_conflicts (id, user_id, calendar_id, uid, summary, reason, local_ics, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            Uuid::now_v7().to_string(),
            user.to_string(),
            calendar.to_string(),
            first.data.uid,
            first.data.summary,
            reason,
            group_ics(local),
            now_ms()
        ],
    )?;
    Ok(())
}

/// Replace the local items of one UID with `items`, keeping item ids for
/// instances that still exist. Returns the group's new revision.
fn replace_group(
    conn: &Connection,
    user: Uuid,
    calendar: Uuid,
    uid: &str,
    items: Vec<(torg_calendar::ItemKind, ItemData)>,
) -> Result<i64> {
    let existing: HashMap<String, Uuid> = group_items(conn, calendar, uid)?
        .into_iter()
        .map(|i| {
            (
                i.data
                    .recurrence_id
                    .as_ref()
                    .map(ToString::to_string)
                    .unwrap_or_default(),
                i.id,
            )
        })
        .collect();
    let mut kept = HashSet::new();
    for (kind, data) in items {
        let key = data
            .recurrence_id
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default();
        let id = existing.get(&key).copied().unwrap_or_else(Uuid::now_v7);
        kept.insert(id);
        store_item(conn, user, calendar, kind, id, &data)?;
    }
    for id in existing.values().filter(|id| !kept.contains(*id)) {
        conn.execute("DELETE FROM cal_items WHERE id = ?1", [id.to_string()])?;
    }
    Ok(group_rev(conn, calendar, uid)?.unwrap_or(0))
}

// --------------------------------------------------------------- service

struct SyncGuard<'a> {
    core: &'a Core,
    link: Uuid,
}

impl Drop for SyncGuard<'_> {
    fn drop(&mut self) {
        self.core
            .inner
            .syncing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.link);
    }
}

/// Shown while Google/Microsoft sign-in is turned off.
pub const OAUTH_WIP: &str = "Google and Microsoft calendar sync is a work in progress and isn't available yet; \
     use a CalDAV account for now";

impl Core {
    /// A client for the account. Google accounts use a bearer token that is
    /// refreshed (and saved) shortly before it expires, or when forced.
    /// A connector for the account. OAuth accounts get an access token that is
    /// refreshed (and saved; Microsoft rotates refresh tokens) shortly before
    /// it expires, or when forced.
    async fn account_client(
        &self,
        a: &AccountRow,
        force_refresh: bool,
    ) -> std::result::Result<Remote, SyncError> {
        let secret = match &a.secret_enc {
            Some(enc) => Some(
                self.secrets()
                    .decrypt_str(&secret_context(a.id), enc)?
                    .to_string(),
            ),
            None => None,
        };
        if a.kind == "caldav" {
            let creds = Credentials::Basic {
                username: a.username.clone().unwrap_or_default(),
                password: secret.unwrap_or_default(),
            };
            let access = self.access_for(Some(a.user_id)).await?;
            return Client::new(&a.base_url, creds)
                .and_then(|c| c.with_access(access))
                .map(Remote::Dav)
                .map_err(|e| SyncError::Local(Error::invalid(e.to_string())));
        }
        let mut tokens: oauth::Tokens = serde_json::from_str(secret.as_deref().unwrap_or(""))
            .map_err(|_| SyncError::Remote(caldav::Error::Unauthorized))?;
        if force_refresh || tokens.expires_within(120) {
            let lock = self
                .inner
                .oauth_refresh
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entry(a.id)
                .or_default()
                .clone();
            let _refresh_guard = lock.lock().await;
            // Re-read after acquiring the per-account lock in case another task just refreshed.
            let latest_id = a.id;
            let latest_row = self.db().read(move |c| account_row(c, latest_id)).await?;
            let latest_secret = match &latest_row.secret_enc {
                Some(enc) => Some(
                    self.secrets()
                        .decrypt_str(&secret_context(latest_id), enc)?
                        .to_string(),
                ),
                None => None,
            };
            tokens = serde_json::from_str(latest_secret.as_deref().unwrap_or(""))
                .map_err(|_| SyncError::Remote(caldav::Error::Unauthorized))?;
            if force_refresh || tokens.expires_within(120) {
                let provider = match a.kind.as_str() {
                    "google" => self.google_config().await?.provider,
                    _ => self.microsoft_config().await?.provider,
                };
                tokens = provider.refresh(&tokens).await.map_err(map_oauth)?;
                self.save_tokens(a.id, &tokens).await?;
            }
        }
        let user = a.user_id;
        let tz = self
            .db()
            .read(move |c| Ok(crate::settings::load(c, user)?.tz_name()))
            .await?;
        if a.kind == "google" {
            let client = GoogleClient::new(&a.base_url, tokens.access_token)
                .map_err(|e| SyncError::Local(Error::invalid(e.to_string())))?;
            Ok(Remote::Google(GoogleRemote::new(client, tz)))
        } else {
            let client = GraphClient::new(&a.base_url, tokens.access_token)
                .map_err(|e| SyncError::Local(Error::invalid(e.to_string())))?;
            Ok(Remote::Graph(GraphRemote::new(client, tz)))
        }
    }

    async fn save_tokens(&self, account: Uuid, tokens: &oauth::Tokens) -> Result<()> {
        let json = serde_json::to_string(tokens).map_err(|e| Error::Internal(e.into()))?;
        let enc = self
            .secrets()
            .encrypt_str(&secret_context(account), &json)?;
        self.db()
            .write(move |c| {
                c.execute(
                    "UPDATE sync_accounts SET secret_enc = ?2, updated_at = ?3 WHERE id = ?1",
                    params![account.to_string(), enc, now_ms()],
                )?;
                Ok(())
            })
            .await
    }

    /// The account's calendars.
    async fn discover_for(
        &self,
        _a: &AccountRow,
        remote: &Remote,
    ) -> std::result::Result<Vec<RemoteCalendar>, SyncError> {
        Ok(remote.discover().await?)
    }

    /// Add a CalDAV account after verifying the credentials. Returns the
    /// account and the calendars found on the server.
    pub async fn create_caldav_account(
        &self,
        ctx: &UserCtx,
        input: NewCaldavAccount,
    ) -> Result<(SyncAccount, Vec<DiscoveredCalendar>)> {
        let access = self.access_for_user(ctx).await?;
        let client = Client::new(
            &input.base_url,
            Credentials::Basic {
                username: input.username.clone(),
                password: input.password.clone(),
            },
        )
        .and_then(|c| c.with_access(access))
        .map_err(|e| Error::invalid(e.to_string()))?;
        let remote = client.discover().await.map_err(map_caldav)?;
        let id = Uuid::now_v7();
        let secret = self
            .secrets()
            .encrypt_str(&secret_context(id), &input.password)?;
        let name = input
            .name
            .map(|n| n.trim().to_owned())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| {
                client
                    .resolve("/")
                    .map(|u| u.host_str().unwrap_or("CalDAV").to_owned())
                    .unwrap_or_default()
            });
        let base = client.base_url().to_owned();
        let user = ctx.user_id();
        let username = input.username;
        let account = self
            .db()
            .write(move |c| {
                let now = now_ms();
                c.execute(
                    "INSERT INTO sync_accounts (id, user_id, kind, name, base_url, username, secret_enc, status, created_at, updated_at)
                     VALUES (?1, ?2, 'caldav', ?3, ?4, ?5, ?6, 'ok', ?7, ?7)",
                    params![id.to_string(), user.to_string(), name, base, username, secret, now],
                )?;
                owned_account(c, user, id)
            })
            .await?;
        let found = remote.into_iter().map(|r| discovered(r, None)).collect();
        Ok((account, found))
    }

    pub async fn list_sync_accounts(&self, ctx: &UserCtx) -> Result<Vec<SyncAccount>> {
        let user = ctx.user_id();
        self.db()
            .read(move |c| {
                let ids: Vec<Uuid> = {
                    let mut stmt = c.prepare(
                        "SELECT id FROM sync_accounts WHERE user_id = ?1 ORDER BY created_at",
                    )?;
                    stmt.query_map([user.to_string()], |r| uuid_at(r, 0))?
                        .collect::<rusqlite::Result<_>>()?
                };
                ids.into_iter()
                    .map(|id| owned_account(c, user, id))
                    .collect()
            })
            .await
    }

    pub async fn update_sync_account(
        &self,
        ctx: &UserCtx,
        id: Uuid,
        patch: AccountPatch,
    ) -> Result<SyncAccount> {
        let user = ctx.user_id();
        let secret = patch
            .password
            .as_deref()
            .map(|p| self.secrets().encrypt_str(&secret_context(id), p))
            .transpose()?;
        self.db()
            .write(move |c| {
                let acct = owned_account(c, user, id)?;
                if acct.kind != "caldav" && (patch.username.is_some() || secret.is_some()) {
                    return Err(Error::invalid(
                        "credentials for OAuth accounts are managed by signing in again",
                    ));
                }
                if let Some(n) = patch.name.map(|n| n.trim().to_owned()).filter(|n| !n.is_empty()) {
                    c.execute("UPDATE sync_accounts SET name = ?2 WHERE id = ?1", params![id.to_string(), n])?;
                }
                if let Some(u) = patch.username {
                    c.execute("UPDATE sync_accounts SET username = ?2 WHERE id = ?1", params![id.to_string(), u])?;
                }
                if let Some(s) = secret {
                    // New credentials: allow syncing again.
                    c.execute(
                        "UPDATE sync_accounts SET secret_enc = ?2, status = 'ok', last_error = NULL WHERE id = ?1",
                        params![id.to_string(), s],
                    )?;
                }
                c.execute("UPDATE sync_accounts SET updated_at = ?2 WHERE id = ?1", params![id.to_string(), now_ms()])?;
                owned_account(c, user, id)
            })
            .await
    }

    /// Remove an account. Linked local calendars and their events are kept
    /// (and become editable); nothing is deleted on the server.
    pub async fn delete_sync_account(&self, ctx: &UserCtx, id: Uuid) -> Result<()> {
        let user = ctx.user_id();
        self.db()
            .write(move |c| {
                let a = owned_account(c, user, id)?;
                let tx = c.transaction()?;
                for l in &a.links {
                    unlink_calendar(&tx, l.calendar_id)?;
                }
                tx.execute("DELETE FROM sync_accounts WHERE id = ?1", [id.to_string()])?;
                tx.commit()?;
                Ok(())
            })
            .await
    }

    /// Calendars on the server, marked with any local calendar linked to them.
    pub async fn discover_remote_calendars(
        &self,
        ctx: &UserCtx,
        account_id: Uuid,
    ) -> Result<Vec<DiscoveredCalendar>> {
        let user = ctx.user_id();
        let (row, links) = self
            .db()
            .read(move |c| {
                let a = owned_account(c, user, account_id)?;
                Ok((account_row(c, account_id)?, a.links))
            })
            .await?;
        let client = self.account_client(&row, false).await?;
        let remote = match self.discover_for(&row, &client).await {
            Err(SyncError::Remote(caldav::Error::Unauthorized))
                if matches!(row.kind.as_str(), "google" | "microsoft") =>
            {
                let fresh = self.account_client(&row, true).await?;
                self.discover_for(&row, &fresh).await?
            }
            other => other?,
        };
        Ok(remote
            .into_iter()
            .map(|r| {
                let linked = links
                    .iter()
                    .find(|l| l.remote_url == r.url)
                    .map(|l| l.calendar_id);
                discovered(r, linked)
            })
            .collect())
    }

    /// Mirror a remote calendar into a local one.
    pub async fn link_calendar(
        &self,
        ctx: &UserCtx,
        account_id: Uuid,
        input: LinkInput,
    ) -> Result<SyncLink> {
        let user = ctx.user_id();
        let row = self
            .db()
            .read(move |c| {
                owned_account(c, user, account_id)?;
                account_row(c, account_id)
            })
            .await?;
        let client = self.account_client(&row, false).await?;
        let remote = client
            .calendar_info(&input.remote_url)
            .await
            .map_err(map_caldav)?;
        let mode = if remote.writable {
            input.mode
        } else {
            SyncMode::PullOnly
        };
        let link = self
            .db()
            .write(move |c| {
                let tx = c.transaction()?;
                let cal: Calendar = match input.calendar_id {
                    Some(id) => owned_calendar(&tx, user, id).map_err(|_| Error::invalid("unknown calendar_id"))?,
                    None => {
                        let id = Uuid::now_v7();
                        let now = now_ms();
                        tx.execute(
                            "INSERT INTO calendars (id, user_id, name, color, is_default, created_at, updated_at)
                             VALUES (?1, ?2, ?3, ?4, 0, ?5, ?5)",
                            params![id.to_string(), user.to_string(), remote.name.clone().unwrap_or_else(|| "Synced".into()), remote.color, now],
                        )?;
                        tx.query_row(&format!("SELECT {CAL_COLS} FROM calendars WHERE id = ?1"), [id.to_string()], cal_from_row)?
                    }
                };
                let already: bool = tx.query_row(
                    "SELECT EXISTS (SELECT 1 FROM sync_links WHERE calendar_id = ?1 OR (account_id = ?2 AND remote_url = ?3))",
                    params![cal.id.to_string(), account_id.to_string(), remote.url],
                    |r| r.get(0),
                )?;
                if already {
                    return Err(Error::conflict("that calendar is already linked"));
                }
                let id = Uuid::now_v7();
                tx.execute(
                    "INSERT INTO sync_links (id, account_id, calendar_id, remote_url, remote_name, mode) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![id.to_string(), account_id.to_string(), cal.id.to_string(), remote.url, remote.name, mode.as_str()],
                )?;
                tx.execute(
                    "UPDATE calendars SET read_only = ?2 WHERE id = ?1",
                    params![cal.id.to_string(), mode == SyncMode::PullOnly],
                )?;
                tx.commit()?;
                Ok(links_of(c, account_id)?.into_iter().find(|l| l.id == id).expect("just inserted"))
            })
            .await?;
        self.publish(user, ServerEvent::Changed { what: "calendar" });
        Ok(link)
    }

    /// Stop syncing a calendar. The local calendar and its events are kept.
    pub async fn unlink_calendar(&self, ctx: &UserCtx, link_id: Uuid) -> Result<()> {
        let user = ctx.user_id();
        self.db()
            .write(move |c| {
                let cal: Option<String> = c
                    .query_row(
                        "SELECT l.calendar_id FROM sync_links l JOIN sync_accounts a ON a.id = l.account_id
                         WHERE l.id = ?1 AND a.user_id = ?2",
                        params![link_id.to_string(), user.to_string()],
                        |r| r.get(0),
                    )
                    .optional()?;
                let cal = cal.ok_or(Error::NotFound)?;
                unlink_calendar(c, Uuid::parse_str(&cal).map_err(|e| Error::Internal(e.into()))?)
            })
            .await
    }

    /// Sync all of an account's linked calendars now.
    pub async fn sync_account_now(
        &self,
        ctx: &UserCtx,
        account_id: Uuid,
    ) -> Result<Vec<LinkReport>> {
        let user = ctx.user_id();
        self.db()
            .read(move |c| owned_account(c, user, account_id).map(|_| ()))
            .await?;
        self.sync_account(account_id).await
    }

    pub(crate) async fn sync_account(&self, account_id: Uuid) -> Result<Vec<LinkReport>> {
        let (row, links) = self
            .db()
            .read(move |c| {
                let row = account_row(c, account_id)?;
                let mut stmt = c.prepare("SELECT id, calendar_id, remote_url, mode, sync_token FROM sync_links WHERE account_id = ?1")?;
                let links = stmt
                    .query_map([account_id.to_string()], |r| {
                        Ok(LinkRow {
                            id: uuid_at(r, 0)?,
                            calendar_id: uuid_at(r, 1)?,
                            remote_url: r.get(2)?,
                            mode: SyncMode::parse(&r.get::<_, String>(3)?),
                            sync_token: r.get(4)?,
                        })
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok((row, links))
            })
            .await?;
        let mut reports = Vec::new();
        let mut account_error: Option<(String, &'static str)> = None;
        let mut client = match self.account_client(&row, false).await {
            Ok(c) => Some(c),
            Err(e) => {
                let status = if matches!(e, SyncError::Remote(caldav::Error::Unauthorized)) {
                    "needs_auth"
                } else {
                    "error"
                };
                account_error = Some((e.to_string(), status));
                None
            }
        };
        let mut refreshed = false;
        for link in links {
            let Some(c) = client.as_ref() else {
                let msg = account_error.as_ref().map(|(m, _)| m.clone());
                reports.push(LinkReport {
                    link_id: link.id,
                    calendar_id: link.calendar_id,
                    error: msg,
                    ..Default::default()
                });
                continue;
            };
            let Some(_sync_guard) = self.acquire_sync(link.id) else {
                reports.push(LinkReport {
                    link_id: link.id,
                    calendar_id: link.calendar_id,
                    error: Some("a sync is already running".into()),
                    ..Default::default()
                });
                continue;
            };
            let mut result = self.sync_link(c, row.user_id, &link).await;
            // OAuth access tokens can be revoked or expire early; refresh once and retry.
            if matches!(result, Err(SyncError::Remote(caldav::Error::Unauthorized)))
                && matches!(row.kind.as_str(), "google" | "microsoft")
                && !refreshed
            {
                refreshed = true;
                match self.account_client(&row, true).await {
                    Ok(fresh) => {
                        result = self.sync_link(&fresh, row.user_id, &link).await;
                        client = Some(fresh);
                    }
                    Err(e) => result = Err(e),
                }
            }
            drop(_sync_guard);
            let (report, err) = match result {
                Ok(r) => (r, None),
                Err(e) => {
                    let status = if matches!(e, SyncError::Remote(caldav::Error::Unauthorized)) {
                        "needs_auth"
                    } else {
                        "error"
                    };
                    let msg = e.to_string();
                    account_error = Some((msg.clone(), status));
                    (
                        LinkReport {
                            link_id: link.id,
                            calendar_id: link.calendar_id,
                            error: Some(msg.clone()),
                            ..Default::default()
                        },
                        Some(msg),
                    )
                }
            };
            let id = link.id;
            self.db()
                .write(move |c| {
                    c.execute(
                        "UPDATE sync_links SET last_error = ?2, last_sync_at = CASE WHEN ?2 IS NULL THEN ?3 ELSE last_sync_at END WHERE id = ?1",
                        params![id.to_string(), err, now_ms()],
                    )?;
                    Ok(())
                })
                .await?;
            if report.pulled_changed + report.pulled_deleted > 0 {
                self.publish(row.user_id, ServerEvent::Changed { what: "calendar" });
            }
            reports.push(report);
        }
        self.db()
            .write(move |c| {
                let (status, msg) = match &account_error {
                    Some((m, s)) => (*s, Some(m.clone())),
                    None => ("ok", None),
                };
                c.execute(
                    "UPDATE sync_accounts SET status = ?2, last_error = ?3, last_sync_at = ?4 WHERE id = ?1",
                    params![account_id.to_string(), status, msg, now_ms()],
                )?;
                Ok(())
            })
            .await?;
        Ok(reports)
    }

    fn acquire_sync(&self, link: Uuid) -> Option<SyncGuard<'_>> {
        self.inner
            .syncing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(link)
            .then_some(SyncGuard { core: self, link })
    }

    async fn sync_link(
        &self,
        remote: &Remote,
        user: Uuid,
        link: &LinkRow,
    ) -> std::result::Result<LinkReport, SyncError> {
        let mut report = LinkReport {
            link_id: link.id,
            calendar_id: link.calendar_id,
            ..Default::default()
        };
        let link_id = link.id;
        let calendar = link.calendar_id;
        let resources = self.db().read(move |c| load_resources(c, link_id)).await?;
        let known: Vec<Known> = resources
            .values()
            .map(|r| Known {
                href: r.href.clone(),
                etag: r.etag.clone(),
            })
            .collect();
        let uid_of: HashMap<String, String> = resources
            .iter()
            .map(|(uid, r)| (r.href.clone(), uid.clone()))
            .collect();

        // ---- 1. pull
        let changes = remote
            .changes(&link.remote_url, link.sync_token.as_deref(), &known)
            .await?;
        let to_fetch: Vec<String> = changes
            .changed
            .iter()
            // Skip resources we already have at this ETag (e.g. our own pushes).
            .filter(|c| {
                !resources
                    .values()
                    .any(|r| r.href == c.url && r.etag.is_some() && r.etag == c.etag)
            })
            .map(|c| c.url.clone())
            .collect();
        let (fetched, skipped) = remote.fetch(&link.remote_url, &to_fetch, &uid_of).await?;
        report.skipped.extend(skipped);
        for f in fetched {
            let uid = f.items[0].1.uid.clone();
            let (href, etag, mut items) = (f.href, f.etag, f.items);
            let mut bad = None;
            for (kind, data) in &mut items {
                if data.summary.trim().is_empty() {
                    data.summary = "(untitled)".into();
                }
                data.alarms.truncate(8);
                data.alarms.retain(|a| a.validate().is_ok());
                if let Err(e) = crate::calendar::validate_item(*kind, data) {
                    bad = Some(format!("{} {}: {e}", kind.as_str(), data.uid));
                    break;
                }
            }
            if let Some(reason) = bad {
                report.skipped.push(reason);
                continue;
            }
            let conflict = self
                .db()
                .write(move |c| {
                    let tx = c.transaction()?;
                    let res = tx
                        .query_row(
                            "SELECT synced_rev FROM sync_resources WHERE link_id = ?1 AND uid = ?2",
                            params![link_id.to_string(), uid],
                            |r| r.get::<_, i64>(0),
                        )
                        .optional()?;
                    let local = group_items(&tx, calendar, &uid)?;
                    let current_rev = group_rev(&tx, calendar, &uid)?;
                    let edited_locally = !local.is_empty() && match (res, current_rev) {
                        (Some(synced), Some(cur)) => cur > synced,
                        (None, Some(_)) => true,
                        _ => false,
                    };
                    if edited_locally {
                        record_conflict(&tx, user, calendar, &local, "changed on the server while it was edited here")?;
                    }
                    let rev = replace_group(&tx, user, calendar, &uid, items)?;
                    tx.execute(
                        "INSERT INTO sync_resources (link_id, uid, href, etag, synced_rev) VALUES (?1, ?2, ?3, ?4, ?5)
                         ON CONFLICT (link_id, uid) DO UPDATE SET href = ?3, etag = ?4, synced_rev = ?5",
                        params![link_id.to_string(), uid, href, etag, rev],
                    )?;
                    tx.execute("DELETE FROM cal_tombstones WHERE calendar_id = ?1 AND uid = ?2", params![calendar.to_string(), uid])?;
                    tx.commit()?;
                    Ok(edited_locally)
                })
                .await?;
            report.pulled_changed += 1;
            report.conflicts += usize::from(conflict);
        }
        for href in changes.deleted {
            let conflict = self
                .db()
                .write(move |c| {
                    let tx = c.transaction()?;
                    let found: Option<(String, i64)> = tx
                        .query_row(
                            "SELECT uid, synced_rev FROM sync_resources WHERE link_id = ?1 AND href = ?2",
                            params![link_id.to_string(), href],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .optional()?;
                    let Some((uid, synced)) = found else { return Ok(None) };
                    let local = group_items(&tx, calendar, &uid)?;
                    let edited = group_rev(&tx, calendar, &uid)?.is_some_and(|r| r > synced);
                    if edited {
                        record_conflict(&tx, user, calendar, &local, "deleted on the server while it was edited here")?;
                    }
                    tx.execute("DELETE FROM cal_items WHERE calendar_id = ?1 AND uid = ?2", params![calendar.to_string(), uid])?;
                    tx.execute("DELETE FROM sync_resources WHERE link_id = ?1 AND uid = ?2", params![link_id.to_string(), uid])?;
                    tx.execute("DELETE FROM cal_tombstones WHERE calendar_id = ?1 AND uid = ?2", params![calendar.to_string(), uid])?;
                    tx.commit()?;
                    Ok(Some(edited))
                })
                .await?;
            if let Some(edited) = conflict {
                report.pulled_deleted += 1;
                report.conflicts += usize::from(edited);
            }
        }

        // ---- 2. push
        let mut force_full = false;
        if link.mode == SyncMode::TwoWay {
            let (pending, tombstones, resources) = self
                .db()
                .read(move |c| {
                    // One snapshot, so each group's items match the revision we record.
                    let tx = c.unchecked_transaction()?;
                    let resources = load_resources(&tx, link_id)?;
                    let mut stmt = tx.prepare(
                        "SELECT uid, MAX(rev) FROM cal_items WHERE calendar_id = ?1 GROUP BY uid",
                    )?;
                    let groups: Vec<(String, i64)> = stmt
                        .query_map([calendar.to_string()], |r| Ok((r.get(0)?, r.get(1)?)))?
                        .collect::<rusqlite::Result<_>>()?;
                    drop(stmt);
                    let pending: Vec<(String, i64, Vec<Item>)> = groups
                        .into_iter()
                        .filter(|(uid, rev)| resources.get(uid).is_none_or(|r| *rev > r.synced_rev))
                        .map(|(uid, rev)| {
                            group_items(&tx, calendar, &uid).map(|items| (uid, rev, items))
                        })
                        .collect::<Result<_>>()?;
                    let mut stmt =
                        tx.prepare("SELECT uid FROM cal_tombstones WHERE calendar_id = ?1")?;
                    let tombstones: Vec<String> = stmt
                        .query_map([calendar.to_string()], |r| r.get(0))?
                        .collect::<rusqlite::Result<_>>()?;
                    Ok((pending, tombstones, resources))
                })
                .await?;
            for (uid, pushed_rev, items) in pending {
                let existing = resources.get(&uid).map(|r| Known {
                    href: r.href.clone(),
                    etag: r.etag.clone(),
                });
                match remote
                    .put(&link.remote_url, existing.as_ref(), &items)
                    .await
                {
                    Ok((href, etag)) => {
                        let uid2 = uid.clone();
                        self.db()
                            .write(move |c| {
                                // Edits made after the snapshot keep rev > pushed_rev and go next time.
                                c.execute(
                                    "INSERT INTO sync_resources (link_id, uid, href, etag, synced_rev) VALUES (?1, ?2, ?3, ?4, ?5)
                                     ON CONFLICT (link_id, uid) DO UPDATE SET href = ?3, etag = ?4, synced_rev = ?5",
                                    params![link_id.to_string(), uid2, href, etag, pushed_rev],
                                )?;
                                Ok(())
                            })
                            .await?;
                        report.pushed_changed += 1;
                    }
                    // Changed on the server meanwhile: the next pull resolves it.
                    Err(caldav::Error::PreconditionFailed) => force_full = true,
                    // Can't be represented remotely: keep it local, report it.
                    Err(caldav::Error::Unsupported(why)) => {
                        let title = items
                            .first()
                            .map(|i| i.data.summary.clone())
                            .unwrap_or_default();
                        report.skipped.push(format!("{title}: {why}"));
                    }
                    Err(e) => return Err(e.into()),
                }
            }
            for uid in tombstones {
                if let Some(r) = resources.get(&uid) {
                    match remote.delete(&r.href, r.etag.as_deref()).await {
                        Ok(()) => report.pushed_deleted += 1,
                        // Edited on the server after our deletion: keep theirs (re-fetched on a full sync).
                        Err(caldav::Error::PreconditionFailed) => force_full = true,
                        Err(e) => return Err(e.into()),
                    }
                }
                let uid2 = uid.clone();
                self.db()
                    .write(move |c| {
                        c.execute(
                            "DELETE FROM cal_tombstones WHERE calendar_id = ?1 AND uid = ?2",
                            params![calendar.to_string(), uid2],
                        )?;
                        c.execute(
                            "DELETE FROM sync_resources WHERE link_id = ?1 AND uid = ?2",
                            params![link_id.to_string(), uid2],
                        )?;
                        Ok(())
                    })
                    .await?;
            }
        }

        // ---- 3. remember where we are
        let token = if force_full { None } else { changes.token };
        self.db()
            .write(move |c| {
                c.execute(
                    "UPDATE sync_links SET sync_token = ?2 WHERE id = ?1",
                    params![link_id.to_string(), token],
                )?;
                Ok(())
            })
            .await?;
        Ok(report)
    }

    /// Sync every account with a working configuration, forever.
    pub async fn run_sync_scheduler(self) {
        tokio::time::sleep(Duration::from_secs(30)).await;
        let mut tick = tokio::time::interval(SYNC_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let ids: Vec<Uuid> = match self
                .db()
                .read(|c| {
                    let mut stmt = c.prepare(
                        "SELECT DISTINCT a.id FROM sync_accounts a JOIN sync_links l ON l.account_id = a.id
                         WHERE a.status != 'needs_auth'",
                    )?;
                    Ok(stmt.query_map([], |r| uuid_at(r, 0))?.collect::<rusqlite::Result<Vec<_>>>()?)
                })
                .await
            {
                Ok(ids) => ids,
                Err(e) => {
                    tracing::warn!(error = %e, "sync scheduler: could not list accounts");
                    continue;
                }
            };
            for id in ids {
                match self.sync_account(id).await {
                    Ok(reports) => {
                        for r in reports.iter().filter(|r| r.error.is_some()) {
                            tracing::warn!(account = %id, calendar = %r.calendar_id, error = ?r.error, "sync failed");
                        }
                    }
                    Err(e) => tracing::warn!(account = %id, error = %e, "sync failed"),
                }
            }
        }
    }

    // ---- conflicts

    pub async fn list_sync_conflicts(&self, ctx: &UserCtx) -> Result<Vec<SyncConflict>> {
        let user = ctx.user_id().to_string();
        self.db()
            .read(move |c| {
                let mut stmt = c.prepare(
                    "SELECT id, calendar_id, uid, summary, reason, local_ics, created_at FROM sync_conflicts
                     WHERE user_id = ?1 ORDER BY created_at DESC",
                )?;
                let rows = stmt.query_map([user], conflict_from_row)?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await
    }

    pub async fn dismiss_sync_conflict(&self, ctx: &UserCtx, id: Uuid) -> Result<()> {
        let user = ctx.user_id().to_string();
        let n = self
            .db()
            .write(move |c| {
                Ok(c.execute(
                    "DELETE FROM sync_conflicts WHERE id = ?1 AND user_id = ?2",
                    params![id.to_string(), user],
                )?)
            })
            .await?;
        if n == 0 { Err(Error::NotFound) } else { Ok(()) }
    }

    /// Make the saved local version current again; the next sync pushes it.
    pub async fn restore_sync_conflict(&self, ctx: &UserCtx, id: Uuid) -> Result<()> {
        let user = ctx.user_id();
        self.db()
            .write(move |c| {
                let conflict = c
                    .query_row(
                        "SELECT id, calendar_id, uid, summary, reason, local_ics, created_at FROM sync_conflicts WHERE id = ?1 AND user_id = ?2",
                        params![id.to_string(), user.to_string()],
                        conflict_from_row,
                    )
                    .optional()?
                    .ok_or(Error::NotFound)?;
                crate::calendar::ensure_writable(c, conflict.calendar_id)?;
                let parsed = parse_calendar(&conflict.local_ics).map_err(|e| Error::Internal(anyhow::anyhow!(e.0)))?;
                let tx = c.transaction()?;
                replace_group(&tx, user, conflict.calendar_id, &conflict.uid, parsed.items)?;
                tx.execute("DELETE FROM sync_conflicts WHERE id = ?1", [id.to_string()])?;
                tx.commit()?;
                Ok(())
            })
            .await?;
        self.publish(user, ServerEvent::Changed { what: "calendar" });
        Ok(())
    }
}

/// How long a started sign-in stays valid.
const OAUTH_STATE_TTL: Duration = Duration::from_secs(10 * 60);

/// OAuth providers users can connect accounts from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OAuthProvider {
    Google,
    Microsoft,
}

impl OAuthProvider {
    fn kind(self) -> &'static str {
        match self {
            OAuthProvider::Google => "google",
            OAuthProvider::Microsoft => "microsoft",
        }
    }
    fn label(self) -> &'static str {
        match self {
            OAuthProvider::Google => "Google",
            OAuthProvider::Microsoft => "Microsoft",
        }
    }
}

pub(crate) struct PendingAuth {
    provider: OAuthProvider,
    user_id: Uuid,
    verifier: String,
    redirect_uri: String,
    created: std::time::Instant,
}

#[derive(Debug, Clone, Serialize)]
pub struct OAuthStart {
    /// Open this in the user's browser.
    pub authorize_url: String,
    pub state: String,
    pub redirect_uri: String,
}

impl Core {
    /// Begin connecting a Google account. Without `redirect_uri`, Google
    /// redirects to this server's callback (needs a public URL); a desktop
    /// client may instead pass a loopback URI and call
    /// [`finish_google_auth`](Self::finish_google_auth) itself.
    pub async fn start_google_auth(
        &self,
        ctx: &UserCtx,
        redirect_uri: Option<String>,
    ) -> Result<OAuthStart> {
        self.start_oauth(ctx, OAuthProvider::Google, redirect_uri)
            .await
    }

    /// [`finish_oauth`](Self::finish_oauth) (kept for callers that predate Microsoft support).
    pub async fn finish_google_auth(
        &self,
        ctx: Option<&UserCtx>,
        state: &str,
        code: &str,
    ) -> Result<(SyncAccount, Vec<DiscoveredCalendar>)> {
        self.finish_oauth(ctx, state, code).await
    }

    /// Begin connecting an account from `provider`. Without `redirect_uri`,
    /// the provider redirects to this server's callback (needs a public URL);
    /// a desktop client may pass a loopback URI and call `finish_oauth` itself.
    pub async fn start_oauth(
        &self,
        ctx: &UserCtx,
        provider: OAuthProvider,
        redirect_uri: Option<String>,
    ) -> Result<OAuthStart> {
        if provider == OAuthProvider::Microsoft && !self.config().oauth_sync {
            return Err(Error::invalid(OAUTH_WIP));
        }
        let oauth_provider = match provider {
            OAuthProvider::Google => self.google_config().await?.provider,
            OAuthProvider::Microsoft => self.microsoft_config().await?.provider,
        };
        let server_cb = self.public_callback_url().await?;
        let redirect_uri = match redirect_uri.map(|r| r.trim().to_owned()).filter(|r| !r.is_empty()) {
            Some(r) if oauth::is_loopback_redirect(&r) || server_cb.as_deref() == Some(r.as_str()) => r,
            Some(_) => return Err(Error::invalid("redirect_uri must be this server's callback or a loopback (http://127.0.0.1:...) address")),
            None => server_cb.ok_or_else(|| {
                Error::invalid("this server has no public URL for the OAuth redirect; an admin must set one, or use the desktop app")
            })?,
        };
        let pkce = oauth::Pkce::new();
        let state = oauth::random_state();
        let authorize_url = oauth_provider
            .authorize_url(&redirect_uri, &state, &pkce)
            .map_err(|e| Error::invalid(e.to_string()))?;
        let mut pending = self
            .inner
            .oauth_pending
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        pending.retain(|_, p| p.created.elapsed() < OAUTH_STATE_TTL);
        if pending
            .values()
            .filter(|p| p.user_id == ctx.user_id())
            .count()
            >= 10
        {
            return Err(Error::conflict(
                "too many sign-ins in progress; finish or wait a few minutes",
            ));
        }
        pending.insert(
            state.clone(),
            PendingAuth {
                provider,
                user_id: ctx.user_id(),
                verifier: pkce.verifier,
                redirect_uri: redirect_uri.clone(),
                created: std::time::Instant::now(),
            },
        );
        Ok(OAuthStart {
            authorize_url,
            state,
            redirect_uri,
        })
    }

    /// Complete a sign-in with the `code` the provider returned. `ctx` is the
    /// signed-in user (desktop/loopback flow) or `None` for the browser
    /// callback, where the single-use `state` identifies the user.
    pub async fn finish_oauth(
        &self,
        ctx: Option<&UserCtx>,
        state: &str,
        code: &str,
    ) -> Result<(SyncAccount, Vec<DiscoveredCalendar>)> {
        let pending = {
            let mut map = self
                .inner
                .oauth_pending
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let found = map.get(state).filter(|p| {
                p.created.elapsed() < OAUTH_STATE_TTL
                    && ctx.is_none_or(|c| c.user_id() == p.user_id)
            });
            if found.is_none() {
                return Err(Error::invalid(
                    "this sign-in link is invalid or has expired; start again",
                ));
            }
            map.remove(state).expect("checked above")
        };
        let provider = pending.provider;
        let label = provider.label();
        let (oauth_provider, google, microsoft) = match provider {
            OAuthProvider::Google => {
                let g = self.google_config().await?;
                (g.provider.clone(), Some(g), None)
            }
            OAuthProvider::Microsoft => {
                let m = self.microsoft_config().await?;
                (m.provider.clone(), None, Some(m))
            }
        };
        let mut tokens = oauth_provider
            .exchange_code(code, &pending.verifier, &pending.redirect_uri)
            .await
            .map_err(|e| match e {
                oauth::Error::InvalidGrant => {
                    Error::invalid(format!("{label} rejected the sign-in code; start again"))
                }
                other => Error::upstream(other),
            })?;
        let email = tokens.email.clone().ok_or_else(|| {
            Error::upstream(format!(
                "{label} did not report the account's email address"
            ))
        })?;
        let user = pending.user_id;
        let kind = provider.kind();
        let principal = match (&google, &microsoft) {
            (Some(g), _) => g.api_url.clone(),
            (_, Some(m)) => m.graph_url.clone(),
            _ => unreachable!("one provider config is set"),
        };
        // Re-connecting the same Google/Microsoft account updates it instead of duplicating it.
        let (email2, principal2) = (email.clone(), principal.clone());
        let existing: Option<(Uuid, Option<Vec<u8>>)> = self
            .db()
            .read(move |c| {
                Ok(c.query_row(
                    "SELECT id, secret_enc FROM sync_accounts WHERE user_id = ?1 AND kind = ?3 AND username = ?2",
                    params![user.to_string(), email2, kind],
                    |r| Ok((uuid_at(r, 0)?, r.get(1)?)),
                )
                .optional()?)
            })
            .await?;
        let (id, existing_secret) = match existing {
            Some((id, sec)) => (id, sec),
            None => (Uuid::now_v7(), None),
        };
        // If reconnecting and the provider omitted a new refresh_token, keep the existing one.
        if tokens.refresh_token.is_none()
            && let Some(enc) = existing_secret
            && let Ok(raw) = self.secrets().decrypt_str(&secret_context(id), &enc)
            && let Ok(old) = serde_json::from_str::<oauth::Tokens>(&raw)
        {
            tokens.refresh_token = old.refresh_token;
        }
        if tokens.refresh_token.is_none() {
            return Err(Error::upstream(format!(
                "{label} did not grant offline access (no refresh token); remove the app's access in your {label} account and try again"
            )));
        }
        let secret = self.secrets().encrypt_str(
            &secret_context(id),
            &serde_json::to_string(&tokens).map_err(|e| Error::Internal(e.into()))?,
        )?;
        let account = self
            .db()
            .write(move |c| {
                let now = now_ms();
                c.execute(
                    "INSERT INTO sync_accounts (id, user_id, kind, name, base_url, username, secret_enc, status, created_at, updated_at)
                     VALUES (?1, ?2, ?7, ?3, ?4, ?3, ?5, 'ok', ?6, ?6)
                     ON CONFLICT (id) DO UPDATE SET secret_enc = ?5, base_url = ?4, status = 'ok', last_error = NULL, updated_at = ?6",
                    params![id.to_string(), user.to_string(), email, principal2, secret, now, kind],
                )?;
                owned_account(c, user, id)
            })
            .await?;
        // The account is connected at this point; a failed calendar listing
        // shouldn't undo that (the user can list calendars again later).
        let row = self.db().read(move |c| account_row(c, id)).await?;
        let links = account.links.clone();
        let remote = match self.account_client(&row, false).await {
            Ok(client) => self.discover_for(&row, &client).await,
            Err(e) => Err(e),
        };
        let found = match remote {
            Ok(list) => list
                .into_iter()
                .map(|r| {
                    let linked = links
                        .iter()
                        .find(|l| l.remote_url == r.url)
                        .map(|l| l.calendar_id);
                    discovered(r, linked)
                })
                .collect(),
            Err(e) => {
                tracing::warn!(account = %id, error = %e, "connected account, but listing its calendars failed");
                Vec::new()
            }
        };
        tracing::info!(user = %user, account = %id, provider = kind, "account connected");
        Ok((account, found))
    }
}

fn conflict_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<SyncConflict> {
    Ok(SyncConflict {
        id: uuid_at(r, 0)?,
        calendar_id: uuid_at(r, 1)?,
        uid: r.get(2)?,
        summary: r.get(3)?,
        reason: r.get(4)?,
        local_ics: r.get(5)?,
        created_at: ms_to_dt(r.get(6)?),
    })
}

fn unlink_calendar(conn: &Connection, calendar: Uuid) -> Result<()> {
    conn.execute(
        "DELETE FROM sync_links WHERE calendar_id = ?1",
        [calendar.to_string()],
    )?;
    conn.execute(
        "DELETE FROM cal_tombstones WHERE calendar_id = ?1",
        [calendar.to_string()],
    )?;
    conn.execute(
        "UPDATE calendars SET read_only = 0 WHERE id = ?1",
        [calendar.to_string()],
    )?;
    Ok(())
}

fn discovered(r: RemoteCalendar, linked: Option<Uuid>) -> DiscoveredCalendar {
    DiscoveredCalendar {
        url: r.url,
        name: r.name,
        color: r.color,
        components: r.components,
        writable: r.writable,
        linked_calendar_id: linked,
    }
}

fn map_oauth(e: oauth::Error) -> SyncError {
    SyncError::Remote(match e {
        oauth::Error::InvalidGrant => caldav::Error::Unauthorized,
        oauth::Error::Connect(m) => caldav::Error::Connect(m),
        oauth::Error::Server(m) | oauth::Error::Config(m) => caldav::Error::Server {
            status: 0,
            message: m,
        },
    })
}

impl From<SyncError> for Error {
    fn from(e: SyncError) -> Self {
        match e {
            SyncError::Remote(r) => map_caldav(r),
            SyncError::Local(l) => l,
        }
    }
}

fn map_caldav(e: caldav::Error) -> Error {
    match e {
        caldav::Error::Unauthorized => {
            Error::invalid("the server rejected the username or password")
        }
        caldav::Error::Config(m) => Error::invalid(m),
        caldav::Error::NotFound(u) => Error::invalid(format!("not found on the server: {u}")),
        other => Error::upstream(other),
    }
}

/// Errors inside a sync run.
#[derive(Debug, thiserror::Error)]
enum SyncError {
    #[error(transparent)]
    Remote(#[from] caldav::Error),
    #[error(transparent)]
    Local(#[from] Error),
}

#[cfg(test)]
mod tests {
    use torg_sync::radicale::Radicale;

    use super::*;
    use crate::Role;
    use crate::calendar::{EventInput, Occurrence};
    use crate::settings::ChatSettings;
    use crate::testutil::{self, login};

    fn remote(r: &Radicale) -> Client {
        Client::new(
            &r.url(),
            Credentials::Basic {
                username: "alice".into(),
                password: "secret123".into(),
            },
        )
        .unwrap()
    }

    fn vevent(uid: &str, summary: &str, start: &str) -> String {
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//other client//EN\r\nBEGIN:VEVENT\r\nUID:{uid}\r\nDTSTAMP:20260101T000000Z\r\nDTSTART;TZID=Europe/Berlin:{start}\r\nDURATION:PT1H\r\nSUMMARY:{summary}\r\nX-OTHER-CLIENT:keep me\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        )
    }

    async fn setup(r: &Radicale) -> (testutil::TestCore, UserCtx, String) {
        let core = testutil::core().await;
        let ctx = login(&core, "lam", Role::User).await;
        core.set_chat_settings(
            &ctx,
            ChatSettings {
                timezone: Some("Europe/Berlin".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let cal_url = format!("{}alice/work/", r.url());
        let rc = remote(r);
        let _ = rc.discover().await; // creates alice's principal
        rc.make_calendar(&cal_url, "Work").await.unwrap();
        (core, ctx, cal_url)
    }

    /// The test Radicale runs on loopback: let regular users reach it.
    async fn allow_private(core: &Core) {
        core.set_network_policy(
            &crate::AdminCtx::local_operator(),
            crate::netpolicy::NetworkPolicy {
                allow_user_private_urls: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn private_server_urls_are_blocked_for_regular_users_by_default() {
        let Some(r) = Radicale::start() else { return };
        let core = testutil::core().await;
        let alice = login(&core, "alice", Role::User).await;
        let _ = remote(&r).discover().await;
        let new = || NewCaldavAccount {
            name: None,
            base_url: r.url(),
            username: "alice".into(),
            password: "secret123".into(),
        };
        let err = core
            .create_caldav_account(&alice, new())
            .await
            .err()
            .unwrap();
        assert!(
            err.to_string().contains("private or local network"),
            "{err}"
        );
        // Admins may, and so may everyone once an admin allows it.
        let admin = login(&core, "root", Role::Admin).await;
        core.create_caldav_account(&admin, new()).await.unwrap();
        allow_private(&core).await;
        core.create_caldav_account(&alice, new()).await.unwrap();
    }

    async fn account(core: &Core, ctx: &UserCtx, r: &Radicale) -> SyncAccount {
        allow_private(core).await;
        let (acct, found) = core
            .create_caldav_account(
                ctx,
                NewCaldavAccount {
                    name: Some("Radicale".into()),
                    base_url: r.url(),
                    username: "alice".into(),
                    password: "secret123".into(),
                },
            )
            .await
            .unwrap();
        assert!(
            found.iter().any(|c| c.name.as_deref() == Some("Work")),
            "{found:?}"
        );
        acct
    }

    async fn occurrences(core: &Core, ctx: &UserCtx, cal: Uuid) -> Vec<Occurrence> {
        core.list_occurrences(
            ctx,
            "2026-01-01T00:00:00Z".parse().unwrap(),
            "2026-03-01T00:00:00Z".parse().unwrap(),
            Some(cal),
        )
        .await
        .unwrap()
    }

    async fn sync(core: &Core, ctx: &UserCtx, acct: Uuid) -> LinkReport {
        let mut r = core.sync_account_now(ctx, acct).await.unwrap();
        assert_eq!(r.len(), 1);
        let r = r.remove(0);
        assert!(r.error.is_none(), "{r:?}");
        r
    }

    async fn remote_data(rc: &Client, cal_url: &str) -> Vec<String> {
        let urls: Vec<String> = rc
            .list(cal_url)
            .await
            .unwrap()
            .into_iter()
            .map(|x| x.url)
            .collect();
        rc.multiget(cal_url, &urls)
            .await
            .unwrap()
            .into_iter()
            .map(|f| f.data)
            .collect()
    }

    #[tokio::test]
    async fn two_way_round_trip() {
        let Some(r) = Radicale::start() else { return };
        let (core, ctx, cal_url) = setup(&r).await;
        let rc = remote(&r);
        rc.put(
            &format!("{cal_url}r1.ics"),
            &vevent("r1", "Remote meeting", "20260105T090000"),
            None,
        )
        .await
        .unwrap();

        let acct = account(&core, &ctx, &r).await;
        let link = core
            .link_calendar(
                &ctx,
                acct.id,
                LinkInput {
                    remote_url: cal_url.clone(),
                    mode: SyncMode::TwoWay,
                    calendar_id: None,
                },
            )
            .await
            .unwrap();
        let cal = link.calendar_id;
        assert_eq!(
            core.list_calendars(&ctx)
                .await
                .unwrap()
                .iter()
                .find(|c| c.id == cal)
                .unwrap()
                .name,
            "Work"
        );

        // Pull.
        let rep = sync(&core, &ctx, acct.id).await;
        assert_eq!((rep.pulled_changed, rep.pushed_changed), (1, 0));
        let occ = occurrences(&core, &ctx, cal).await;
        assert_eq!(occ.len(), 1);
        assert_eq!(occ[0].summary, "Remote meeting");
        assert_eq!(
            occ[0].start.to_string(),
            "2026-01-05T09:00:00[Europe/Berlin]"
        );

        // Push a local event.
        let mine = core
            .create_event(
                &ctx,
                EventInput {
                    calendar_id: Some(cal),
                    summary: Some("Local lunch".into()),
                    start: Some("2026-01-06 12:00".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let rep = sync(&core, &ctx, acct.id).await;
        assert_eq!((rep.pulled_changed, rep.pushed_changed), (0, 1), "{rep:?}");
        let data = remote_data(&rc, &cal_url).await;
        assert_eq!(data.len(), 2);
        assert!(
            data.iter()
                .any(|d| d.contains("SUMMARY:Local lunch") && d.contains(&mine.data.uid))
        );

        // A sync with nothing new does nothing (our own push isn't re-imported).
        let rep = sync(&core, &ctx, acct.id).await;
        assert_eq!(
            (
                rep.pulled_changed,
                rep.pulled_deleted,
                rep.pushed_changed,
                rep.pushed_deleted
            ),
            (0, 0, 0, 0),
            "{rep:?}"
        );

        // Remote edit flows down; unknown properties from the other client survive our round trip.
        let etag = rc
            .list(&cal_url)
            .await
            .unwrap()
            .into_iter()
            .find(|x| x.url.ends_with("r1.ics"))
            .unwrap()
            .etag;
        rc.put(
            &format!("{cal_url}r1.ics"),
            &vevent("r1", "Remote meeting (moved)", "20260105T100000"),
            etag.as_deref(),
        )
        .await
        .unwrap();
        let rep = sync(&core, &ctx, acct.id).await;
        assert_eq!(rep.pulled_changed, 1);
        let occ = occurrences(&core, &ctx, cal).await;
        assert_eq!(occ[0].summary, "Remote meeting (moved)");
        assert_eq!(
            occ[0].event_id,
            occ.iter()
                .find(|o| o.summary.starts_with("Remote"))
                .unwrap()
                .event_id
        );

        // Local edit + local delete flow up.
        let remote_ev = occ
            .iter()
            .find(|o| o.summary.starts_with("Remote"))
            .unwrap()
            .event_id;
        core.update_event(
            &ctx,
            mine.id,
            EventInput {
                summary: Some("Local lunch (edited)".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
        core.delete_event(&ctx, remote_ev, None).await.unwrap();
        let rep = sync(&core, &ctx, acct.id).await;
        assert_eq!((rep.pushed_changed, rep.pushed_deleted), (1, 1), "{rep:?}");
        let data = remote_data(&rc, &cal_url).await;
        assert_eq!(data.len(), 1);
        assert!(data[0].contains("SUMMARY:Local lunch (edited)"));

        // Remote delete flows down.
        let only = rc.list(&cal_url).await.unwrap().remove(0);
        rc.delete(&only.url, None).await.unwrap();
        let rep = sync(&core, &ctx, acct.id).await;
        assert_eq!(rep.pulled_deleted, 1);
        assert!(occurrences(&core, &ctx, cal).await.is_empty());
        assert_eq!(core.list_sync_accounts(&ctx).await.unwrap()[0].status, "ok");
    }

    #[tokio::test]
    async fn conflicting_edits_keep_remote_and_save_local() {
        let Some(r) = Radicale::start() else { return };
        let (core, ctx, cal_url) = setup(&r).await;
        let rc = remote(&r);
        rc.put(
            &format!("{cal_url}c1.ics"),
            &vevent("c1", "Original", "20260110T090000"),
            None,
        )
        .await
        .unwrap();
        let acct = account(&core, &ctx, &r).await;
        let link = core
            .link_calendar(
                &ctx,
                acct.id,
                LinkInput {
                    remote_url: cal_url.clone(),
                    mode: SyncMode::TwoWay,
                    calendar_id: None,
                },
            )
            .await
            .unwrap();
        sync(&core, &ctx, acct.id).await;
        let id = occurrences(&core, &ctx, link.calendar_id).await[0].event_id;

        // Both sides edit before the next sync.
        core.update_event(
            &ctx,
            id,
            EventInput {
                summary: Some("Local version".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
        let etag = rc.list(&cal_url).await.unwrap().remove(0).etag;
        rc.put(
            &format!("{cal_url}c1.ics"),
            &vevent("c1", "Remote version", "20260110T090000"),
            etag.as_deref(),
        )
        .await
        .unwrap();

        let rep = sync(&core, &ctx, acct.id).await;
        assert_eq!(rep.conflicts, 1, "{rep:?}");
        assert_eq!(
            occurrences(&core, &ctx, link.calendar_id).await[0].summary,
            "Remote version"
        );
        let conflicts = core.list_sync_conflicts(&ctx).await.unwrap();
        assert_eq!(conflicts.len(), 1);
        assert!(conflicts[0].local_ics.contains("SUMMARY:Local version"));

        // Restore the local version: it becomes current and is pushed.
        core.restore_sync_conflict(&ctx, conflicts[0].id)
            .await
            .unwrap();
        let rep = sync(&core, &ctx, acct.id).await;
        assert_eq!(rep.pushed_changed, 1);
        assert!(remote_data(&rc, &cal_url).await[0].contains("SUMMARY:Local version"));
        assert!(core.list_sync_conflicts(&ctx).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn recurring_series_round_trips_through_the_server() {
        let Some(r) = Radicale::start() else { return };
        let (core, ctx, cal_url) = setup(&r).await;
        let acct = account(&core, &ctx, &r).await;
        let link = core
            .link_calendar(
                &ctx,
                acct.id,
                LinkInput {
                    remote_url: cal_url.clone(),
                    mode: SyncMode::TwoWay,
                    calendar_id: None,
                },
            )
            .await
            .unwrap();
        let series = core
            .create_event(
                &ctx,
                EventInput {
                    calendar_id: Some(link.calendar_id),
                    summary: Some("Standup".into()),
                    start: Some("2026-01-05 09:00".into()),
                    duration_minutes: Some(15),
                    rrule: Some("FREQ=WEEKLY;BYDAY=MO,WE;COUNT=6".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let occ: torg_calendar::When = "2026-01-07T09:00:00[Europe/Berlin]".parse().unwrap();
        core.update_event(
            &ctx,
            series.id,
            EventInput {
                start: Some("2026-01-07 11:00".into()),
                ..Default::default()
            },
            Some(occ.clone()),
        )
        .await
        .unwrap();
        core.delete_event(
            &ctx,
            series.id,
            Some("2026-01-12T09:00:00[Europe/Berlin]".parse().unwrap()),
        )
        .await
        .unwrap();
        let rep = sync(&core, &ctx, acct.id).await;
        assert_eq!(rep.pushed_changed, 1, "one UID = one resource: {rep:?}");
        let data = remote_data(&remote(&r), &cal_url).await;
        assert!(
            data[0].contains("RECURRENCE-ID;TZID=Europe/Berlin:20260107T090000"),
            "{}",
            data[0]
        );
        assert!(data[0].contains("EXDATE;TZID=Europe/Berlin:20260112T090000"));

        // A second account mirroring the same collection sees the same instances.
        let acct2 = account(&core, &ctx, &r).await;
        let link2 = core
            .link_calendar(
                &ctx,
                acct2.id,
                LinkInput {
                    remote_url: cal_url.clone(),
                    mode: SyncMode::PullOnly,
                    calendar_id: None,
                },
            )
            .await
            .unwrap();
        sync(&core, &ctx, acct2.id).await;
        let a: Vec<String> = occurrences(&core, &ctx, link.calendar_id)
            .await
            .iter()
            .map(|o| o.start.to_string())
            .collect();
        let b: Vec<String> = occurrences(&core, &ctx, link2.calendar_id)
            .await
            .iter()
            .map(|o| o.start.to_string())
            .collect();
        assert_eq!(a.len(), 5);
        assert_eq!(a, b);

        // Pull-only calendars are read-only locally.
        let err = core
            .create_event(
                &ctx,
                EventInput {
                    calendar_id: Some(link2.calendar_id),
                    summary: Some("x".into()),
                    start: Some("2026-01-08".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Conflict(_)), "{err:?}");
    }

    #[tokio::test]
    async fn google_sign_in_sync_refresh_and_revocation() {
        use jiff::civil::{Date, Weekday};
        use serde_json::json;
        use torg_sync::mock_google::{CLIENT_ID, CLIENT_SECRET, MockGoogle};

        use crate::server_settings::GoogleOAuthInput;

        let email = "lam@example.com";
        let m = MockGoogle::start().await;

        let la = jiff::tz::TimeZone::get("America/Los_Angeles").unwrap();
        let mut mon: Date = jiff::Timestamp::now().to_zoned_datetime(la.clone()).date()
            + jiff::Span::new().days(30);
        while mon.weekday() != Weekday::Monday {
            mon = mon.tomorrow().unwrap();
        }
        let wed = mon.tomorrow().unwrap().tomorrow().unwrap();

        // Seed a standalone event with a reminder, an all-day event, and a recurring series
        // with one edited exception and one cancelled occurrence.
        m.seed_event(
            "primary",
            json!({
                "id": "g1",
                "summary": "From Google",
                "location": "Room 4",
                "start": { "dateTime": format!("{mon}T09:00:00-08:00"), "timeZone": "America/Los_Angeles" },
                "end": { "dateTime": format!("{mon}T10:00:00-08:00"), "timeZone": "America/Los_Angeles" },
                "reminders": { "useDefault": false, "overrides": [{ "method": "popup", "minutes": 15 }] }
            }),
        );
        m.seed_event(
            "primary",
            json!({
                "id": "g_allday",
                "summary": "Company Offsite",
                "start": { "date": mon.to_string() },
                "end": { "date": mon.tomorrow().unwrap().to_string() }
            }),
        );
        m.seed_event(
            "primary",
            json!({
                "id": "g_series",
                "summary": "Weekly Sync",
                "start": { "dateTime": format!("{mon}T11:00:00-08:00"), "timeZone": "America/Los_Angeles" },
                "end": { "dateTime": format!("{mon}T11:30:00-08:00"), "timeZone": "America/Los_Angeles" },
                "recurrence": ["RRULE:FREQ=DAILY;COUNT=4"]
            }),
        );
        m.seed_event(
            "primary",
            json!({
                "id": "g_series_ex1",
                "recurringEventId": "g_series",
                "originalStartTime": { "dateTime": format!("{}T11:00:00-08:00", mon.tomorrow().unwrap()), "timeZone": "America/Los_Angeles" },
                "summary": "Weekly Sync (moved)",
                "start": { "dateTime": format!("{}T13:00:00-08:00", mon.tomorrow().unwrap()), "timeZone": "America/Los_Angeles" },
                "end": { "dateTime": format!("{}T13:30:00-08:00", mon.tomorrow().unwrap()), "timeZone": "America/Los_Angeles" }
            }),
        );
        m.seed_event(
            "primary",
            json!({
                "id": "g_series_cx",
                "recurringEventId": "g_series",
                "status": "cancelled",
                "originalStartTime": { "dateTime": format!("{wed}T11:00:00-08:00"), "timeZone": "America/Los_Angeles" }
            }),
        );

        // Google sync works even with `oauth_sync: false` (default config).
        let core = testutil::core_with(crate::CoreConfig::default()).await;
        let ctx = login(&core, "lam", Role::User).await;
        core.set_chat_settings(
            &ctx,
            ChatSettings {
                timezone: Some("America/Los_Angeles".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        // Not configured by the admin yet.
        assert!(matches!(
            core.start_google_auth(&ctx, None).await,
            Err(Error::Invalid(_))
        ));
        let op = crate::AdminCtx::local_operator();
        core.set_google_oauth_settings(
            &op,
            GoogleOAuthInput {
                client_id: Some(CLIENT_ID.into()),
                client_secret: Some(CLIENT_SECRET.into()),
                auth_url: Some(m.auth_url()),
                token_url: Some(m.token_url()),
                api_url: Some(m.api_url()),
            },
        )
        .await
        .unwrap();
        assert!(matches!(
            core.start_google_auth(&ctx, None).await,
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            core.start_google_auth(&ctx, Some("https://evil.example/cb".into()))
                .await,
            Err(Error::Invalid(_))
        ));

        // Short-lived access tokens: every client build must refresh.
        m.set_token_ttl(100);
        let start = core
            .start_google_auth(&ctx, Some("http://127.0.0.1:53682/cb".into()))
            .await
            .unwrap();
        let (_, code, state) = m.approve(&start.authorize_url, email);
        let bob = login(&core, "bob", Role::User).await;
        assert!(matches!(
            core.finish_google_auth(Some(&bob), &state, &code).await,
            Err(Error::Invalid(_))
        ));
        let (acct, cals) = core
            .finish_google_auth(Some(&ctx), &state, &code)
            .await
            .unwrap();
        assert_eq!((acct.kind.as_str(), acct.name.as_str()), ("google", email));
        assert_eq!(cals.len(), 3, "primary + Work + Holidays: {cals:?}");
        assert!(
            cals.iter()
                .any(|c| c.name.as_deref() == Some("Holidays") && !c.writable)
        );
        assert!(matches!(
            core.finish_google_auth(Some(&ctx), &state, &code).await,
            Err(Error::Invalid(_))
        ));

        // Link primary calendar and pull.
        let primary_url = cals
            .iter()
            .find(|c| c.name.as_deref() == Some("Personal"))
            .unwrap()
            .url
            .clone();
        let link = core
            .link_calendar(
                &ctx,
                acct.id,
                LinkInput {
                    remote_url: primary_url,
                    mode: SyncMode::TwoWay,
                    calendar_id: None,
                },
            )
            .await
            .unwrap();
        let rep = sync(&core, &ctx, acct.id).await;
        assert_eq!(rep.pulled_changed, 3);
        let win_from = mon
            .to_datetime(jiff::civil::Time::midnight())
            .to_zoned_datetime(la.clone())
            .unwrap()
            .timestamp()
            - jiff::SignedDuration::from_hours(48);
        let win_to = win_from + jiff::SignedDuration::from_hours(24 * 14);
        let occs = core
            .list_occurrences(&ctx, win_from, win_to, Some(link.calendar_id))
            .await
            .unwrap();
        assert!(occs.iter().any(|o| o.summary == "From Google"));
        assert!(
            occs.iter()
                .any(|o| o.summary == "Company Offsite" && o.all_day)
        );
        assert!(occs.iter().any(|o| o.summary == "Weekly Sync (moved)"));
        assert_eq!(
            occs.iter()
                .filter(|o| o.summary.starts_with("Weekly Sync"))
                .count(),
            3,
            "4 daily occurrences minus 1 cancelled"
        );

        // Push a new local event (also forces token refresh).
        core.create_event(
            &ctx,
            EventInput {
                calendar_id: Some(link.calendar_id),
                summary: Some("Made in t-org".into()),
                start: Some(format!("{wed} 15:00")),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let issued = m.issued_access_tokens();
        let rep = sync(&core, &ctx, acct.id).await;
        assert_eq!(rep.pushed_changed, 1);
        assert!(
            m.issued_access_tokens() > issued,
            "expiring token refreshed"
        );
        assert!(
            m.list_raw_events("primary")
                .iter()
                .any(|e| e["summary"].as_str() == Some("Made in t-org"))
        );

        // Incremental syncToken picks up a remote exception change.
        m.seed_event(
            "primary",
            json!({
                "id": "g_remote_new",
                "summary": "Incremental Event",
                "start": { "dateTime": format!("{wed}T17:00:00-08:00"), "timeZone": "America/Los_Angeles" },
                "end": { "dateTime": format!("{wed}T18:00:00-08:00"), "timeZone": "America/Los_Angeles" }
            }),
        );
        let rep = sync(&core, &ctx, acct.id).await;
        assert_eq!(rep.pulled_changed, 1);
        assert!(
            core.list_occurrences(&ctx, win_from, win_to, Some(link.calendar_id))
                .await
                .unwrap()
                .iter()
                .any(|o| o.summary == "Incremental Event")
        );

        // Expired syncToken (HTTP 410) falls back cleanly to a full resync.
        m.invalidate_sync_tokens("primary");
        let rep = sync(&core, &ctx, acct.id).await;
        assert!(rep.error.is_none());

        // Tokens are stored encrypted.
        let id = acct.id;
        let raw: Vec<u8> = core
            .db()
            .read(move |c| {
                Ok(c.query_row(
                    "SELECT secret_enc FROM sync_accounts WHERE id = ?1",
                    [id.to_string()],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap();
        assert!(!raw.windows(13).any(|w| w == b"refresh_token"));

        // Access revoked → needs_auth.
        m.revoke_all();
        let reps = core.sync_account_now(&ctx, acct.id).await.unwrap();
        assert!(reps[0].error.is_some());
        assert_eq!(
            core.list_sync_accounts(&ctx).await.unwrap()[0].status,
            "needs_auth"
        );

        // Reconnect repairs the same account and preserves the calendar link.
        m.set_token_ttl(3600);
        let start = core
            .start_google_auth(&ctx, Some("http://localhost:9999/cb".into()))
            .await
            .unwrap();
        let (_, code, state) = m.approve(&start.authorize_url, email);
        let (again, _) = core
            .finish_google_auth(Some(&ctx), &state, &code)
            .await
            .unwrap();
        assert_eq!(again.id, acct.id);
        assert_eq!(again.links.len(), 1);
        let accounts = core.list_sync_accounts(&ctx).await.unwrap();
        assert_eq!((accounts.len(), accounts[0].status.as_str()), (1, "ok"));
    }

    #[tokio::test]
    async fn microsoft_graph_round_trip() {
        use jiff::civil::{Date, Weekday};
        use serde_json::json;
        use torg_sync::mock_microsoft::{CLIENT_ID, CLIENT_SECRET, MockMicrosoft};

        use crate::server_settings::MicrosoftOAuthInput;

        // Dates relative to today (occurrence edits are tracked in a window around now):
        // `mon` is a Monday about six weeks out; times are Los Angeles wall times.
        let la = jiff::tz::TimeZone::get("America/Los_Angeles").unwrap();
        let mut mon: Date = jiff::Timestamp::now().to_zoned_datetime(la.clone()).date()
            + jiff::Span::new().days(40);
        while mon.weekday() != Weekday::Monday {
            mon = mon.tomorrow().unwrap();
        }
        let day = |n: i64| mon + jiff::Span::new().days(n);
        let local = |n: i64, hm: &str| format!("{}T{hm}:00", day(n));
        let zoned = |n: i64, hm: &str| format!("{}[America/Los_Angeles]", local(n, hm));
        let utc = |n: i64, hm: &str| {
            let dt: jiff::civil::DateTime = local(n, hm).parse().unwrap();
            dt.to_zoned_datetime(la.clone())
                .unwrap()
                .timestamp()
                .strftime("%Y-%m-%dT%H:%M:%SZ")
                .to_string()
        };
        let graph_utc = |n: i64, hm: &str| format!("{}.0000000", utc(n, hm).trim_end_matches('Z'));

        const CAL: &str = MockMicrosoft::DEFAULT_CALENDAR;
        let m = MockMicrosoft::start().await;
        let pst = |n: i64, hm: &str| json!({"dateTime": local(n, hm), "timeZone": "Pacific Standard Time"});
        // Data created in Outlook.
        let dentist = m.add_event(CAL, json!({"subject": "Dentist", "start": pst(2, "15:00"), "end": pst(2, "15:45"),
            "location": {"displayName": "Main St Dental"}, "isReminderOn": true, "reminderMinutesBeforeStart": 30}));
        let standup = m.add_event(CAL, json!({"subject": "Standup", "start": pst(0, "09:00"), "end": pst(0, "09:15"),
            "recurrence": {"pattern": {"type": "weekly", "interval": 1, "daysOfWeek": ["monday", "wednesday"], "firstDayOfWeek": "sunday"},
                           "range": {"type": "numbered", "startDate": day(0).to_string(), "numberOfOccurrences": 6}}}));
        m.edit_occurrence(
            &standup,
            &utc(2, "09:00"),
            json!({"subject": "Standup (moved)", "start": pst(2, "11:00"), "end": pst(2, "11:15")}),
        );
        m.cancel_occurrence(&standup, &utc(7, "09:00"));

        let core = testutil::core().await;
        let ctx = login(&core, "lam", Role::User).await;
        core.set_chat_settings(
            &ctx,
            ChatSettings {
                timezone: Some("America/Los_Angeles".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(matches!(
            core.start_oauth(
                &ctx,
                OAuthProvider::Microsoft,
                Some("http://127.0.0.1:9/cb".into())
            )
            .await,
            Err(Error::Invalid(_))
        ));
        core.set_microsoft_oauth_settings(
            &crate::AdminCtx::local_operator(),
            MicrosoftOAuthInput {
                client_id: Some(CLIENT_ID.into()),
                client_secret: Some(CLIENT_SECRET.into()),
                tenant: None,
                auth_url: Some(m.auth_url()),
                token_url: Some(m.token_url()),
                graph_url: Some(m.graph_url()),
            },
        )
        .await
        .unwrap();

        // Short-lived tokens: every sync refreshes, and Microsoft rotates the
        // refresh token, so a lost rotation would break the second refresh.
        m.set_token_ttl(100);
        let start = core
            .start_oauth(
                &ctx,
                OAuthProvider::Microsoft,
                Some("http://127.0.0.1:9/cb".into()),
            )
            .await
            .unwrap();
        let (_, code, state) = m.approve(&start.authorize_url, "lam@contoso.com");
        let (acct, cals) = core.finish_oauth(Some(&ctx), &state, &code).await.unwrap();
        assert_eq!(
            (acct.kind.as_str(), acct.name.as_str()),
            ("microsoft", "lam@contoso.com")
        );
        let main = cals
            .iter()
            .find(|c| c.name.as_deref() == Some("Calendar"))
            .unwrap();
        let holidays = cals
            .iter()
            .find(|c| c.name.as_deref() == Some("Holidays"))
            .unwrap();
        assert!(main.writable && !holidays.writable);

        let link = core
            .link_calendar(
                &ctx,
                acct.id,
                LinkInput {
                    remote_url: main.url.clone(),
                    mode: SyncMode::TwoWay,
                    calendar_id: None,
                },
            )
            .await
            .unwrap();
        let ro = core
            .link_calendar(
                &ctx,
                acct.id,
                LinkInput {
                    remote_url: holidays.url.clone(),
                    mode: SyncMode::TwoWay,
                    calendar_id: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(
            ro.mode,
            SyncMode::PullOnly,
            "read-only remote calendars are linked pull-only"
        );

        let sync_main = |core: &Core, ctx: &UserCtx| {
            let (core, ctx) = (core.clone(), ctx.clone());
            async move {
                let reps = core.sync_account_now(&ctx, acct.id).await.unwrap();
                let r = reps.into_iter().find(|r| r.link_id == link.id).unwrap();
                assert!(r.error.is_none(), "{r:?}");
                r
            }
        };
        let rep = sync_main(&core, &ctx).await;
        assert_eq!(rep.pulled_changed, 2, "{rep:?}");
        let tokens_after_first = m.issued_access_tokens();

        let (from, to): (jiff::Timestamp, jiff::Timestamp) = (
            utc(-1, "00:00").parse().unwrap(),
            utc(10, "00:00").parse().unwrap(),
        );
        let span = |core: &Core, ctx: &UserCtx| {
            let (core, ctx) = (core.clone(), ctx.clone());
            async move {
                core.list_occurrences(&ctx, from, to, Some(link.calendar_id))
                    .await
                    .unwrap()
                    .iter()
                    .map(|o| format!("{} {}", o.start, o.summary))
                    .collect::<Vec<_>>()
            }
        };
        assert_eq!(
            span(&core, &ctx).await,
            vec![
                format!("{} Standup", zoned(0, "09:00")),
                format!("{} Standup (moved)", zoned(2, "11:00")),
                format!("{} Dentist", zoned(2, "15:00")),
                format!("{} Standup", zoned(9, "09:00")),
            ],
            "edited occurrence moved, cancelled one gone"
        );
        let dentist_occ = core
            .list_occurrences(&ctx, from, to, Some(link.calendar_id))
            .await
            .unwrap()
            .into_iter()
            .find(|o| o.summary == "Dentist")
            .unwrap();
        let d = core.get_item(&ctx, dentist_occ.event_id).await.unwrap();
        assert_eq!(d.data.location.as_deref(), Some("Main St Dental"));
        assert_eq!(d.data.alarms[0].minutes_before, Some(30));

        // Local changes flow to Outlook, including a series with an edited and a deleted occurrence.
        let ev = |summary: &str, start: String, rrule: Option<&str>| EventInput {
            calendar_id: Some(link.calendar_id),
            summary: Some(summary.into()),
            start: Some(start),
            rrule: rrule.map(Into::into),
            ..Default::default()
        };
        let lunch = core
            .create_event(&ctx, ev("Lunch", local(3, "12:00"), None))
            .await
            .unwrap();
        let gym = core
            .create_event(
                &ctx,
                ev(
                    "Gym",
                    local(1, "07:00"),
                    Some("FREQ=WEEKLY;BYDAY=TU;COUNT=3"),
                ),
            )
            .await
            .unwrap();
        let w = |s: String| -> torg_calendar::When { s.parse().unwrap() };
        core.update_event(
            &ctx,
            gym.id,
            EventInput {
                start: Some(local(8, "08:00")),
                ..Default::default()
            },
            Some(w(zoned(8, "07:00"))),
        )
        .await
        .unwrap();
        core.delete_event(&ctx, gym.id, Some(w(zoned(15, "07:00"))))
            .await
            .unwrap();
        core.create_event(
            &ctx,
            ev(
                "Twice monthly",
                local(0, "10:00"),
                Some("FREQ=MONTHLY;BYMONTHDAY=1,15"),
            ),
        )
        .await
        .unwrap();
        let rep = sync_main(&core, &ctx).await;
        assert_eq!(rep.pushed_changed, 2, "{rep:?}");
        assert!(
            rep.skipped
                .iter()
                .any(|s| s.starts_with("Twice monthly") && s.contains("Outlook")),
            "{rep:?}"
        );
        assert!(
            m.issued_access_tokens() > tokens_after_first,
            "token refreshed with the rotated refresh token"
        );
        let remote = m.events(CAL);
        assert!(remote.iter().any(|e| e["subject"] == "Lunch"));
        assert!(!remote.iter().any(|e| e["subject"] == "Twice monthly"));
        let gym_id = remote.iter().find(|e| e["subject"] == "Gym").unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let gym_occ: Vec<(String, String)> = m
            .occurrences(&gym_id, &utc(-1, "00:00"), &utc(30, "00:00"))
            .iter()
            .map(|o| {
                (
                    o["type"].as_str().unwrap().to_owned(),
                    o["start"]["dateTime"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        assert_eq!(
            gym_occ,
            vec![
                ("occurrence".to_owned(), graph_utc(1, "07:00")),
                ("exception".to_owned(), graph_utc(8, "08:00"))
            ],
            "second Tuesday moved to 08:00, third cancelled"
        );

        // Settles: the next sync re-reads the pushed series once, then nothing changes.
        let rep = sync_main(&core, &ctx).await;
        assert_eq!(
            (rep.pushed_changed, rep.pushed_deleted, rep.conflicts),
            (0, 0, 0),
            "{rep:?}"
        );
        let rep = sync_main(&core, &ctx).await;
        assert_eq!(
            (
                rep.pulled_changed,
                rep.pulled_deleted,
                rep.pushed_changed,
                rep.pushed_deleted
            ),
            (0, 0, 0, 0),
            "{rep:?}"
        );

        // Server-side edit and delete; local delete.
        m.edit_event(&dentist, json!({"subject": "Dentist (rescheduled)"}));
        let rep = sync_main(&core, &ctx).await;
        assert_eq!(rep.pulled_changed, 1);
        assert!(
            span(&core, &ctx)
                .await
                .iter()
                .any(|s| s.ends_with("Dentist (rescheduled)"))
        );
        m.delete_event(&dentist);
        core.delete_event(&ctx, lunch.id, None).await.unwrap();
        let rep = sync_main(&core, &ctx).await;
        assert_eq!((rep.pulled_deleted, rep.pushed_deleted), (1, 1), "{rep:?}");
        assert!(!m.events(CAL).iter().any(|e| e["subject"] == "Lunch"));
        assert!(
            !span(&core, &ctx)
                .await
                .iter()
                .any(|s| s.contains("Dentist"))
        );

        // Revoked → needs re-auth.
        m.revoke_all();
        let reps = core.sync_account_now(&ctx, acct.id).await.unwrap();
        assert!(reps.iter().all(|r| r.error.is_some()));
        assert_eq!(
            core.list_sync_accounts(&ctx).await.unwrap()[0].status,
            "needs_auth"
        );
    }

    #[tokio::test]
    async fn credentials_and_isolation() {
        let Some(r) = Radicale::start() else { return };
        let (core, ctx, cal_url) = setup(&r).await;
        let bad = core
            .create_caldav_account(
                &ctx,
                NewCaldavAccount {
                    name: None,
                    base_url: r.url(),
                    username: "alice".into(),
                    password: "wrong".into(),
                },
            )
            .await;
        assert!(matches!(bad, Err(Error::Invalid(_))), "{bad:?}");

        let acct = account(&core, &ctx, &r).await;
        core.link_calendar(
            &ctx,
            acct.id,
            LinkInput {
                remote_url: cal_url.clone(),
                mode: SyncMode::TwoWay,
                calendar_id: None,
            },
        )
        .await
        .unwrap();
        let again = core
            .link_calendar(
                &ctx,
                acct.id,
                LinkInput {
                    remote_url: cal_url.clone(),
                    mode: SyncMode::TwoWay,
                    calendar_id: None,
                },
            )
            .await;
        assert!(matches!(again, Err(Error::Conflict(_))));

        // Password changed on the server side → account flagged.
        core.update_sync_account(
            &ctx,
            acct.id,
            AccountPatch {
                password: Some("rotated".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let reps = core.sync_account_now(&ctx, acct.id).await.unwrap();
        assert!(reps[0].error.is_some());
        assert_eq!(
            core.list_sync_accounts(&ctx).await.unwrap()[0].status,
            "needs_auth"
        );
        // The secret is encrypted at rest.
        let id = acct.id;
        let raw: Vec<u8> = core
            .db()
            .read(move |c| {
                Ok(c.query_row(
                    "SELECT secret_enc FROM sync_accounts WHERE id = ?1",
                    [id.to_string()],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap();
        assert!(!raw.windows(7).any(|w| w == b"rotated"));

        let bob = login(&core, "bob", Role::User).await;
        assert!(core.list_sync_accounts(&bob).await.unwrap().is_empty());
        assert!(matches!(
            core.sync_account_now(&bob, acct.id).await,
            Err(Error::NotFound)
        ));
        assert!(matches!(
            core.discover_remote_calendars(&bob, acct.id).await,
            Err(Error::NotFound)
        ));
        assert!(matches!(
            core.delete_sync_account(&bob, acct.id).await,
            Err(Error::NotFound)
        ));

        // Deleting the account keeps the local calendar and makes it editable.
        core.delete_sync_account(&ctx, acct.id).await.unwrap();
        let cals = core.list_calendars(&ctx).await.unwrap();
        let work = cals
            .iter()
            .find(|c| c.name == "Work")
            .expect("synced calendar kept");
        assert!(!work.read_only);
    }

    #[tokio::test]
    async fn oauth_sync_is_off_unless_the_operator_enables_it() {
        let core = testutil::core_with(crate::CoreConfig::default()).await;
        let ctx = login(&core, "lam", Role::User).await;
        let err = core
            .start_oauth(&ctx, OAuthProvider::Microsoft, None)
            .await
            .err()
            .unwrap();
        assert!(err.to_string().contains("work in progress"), "{err}");
    }
}
