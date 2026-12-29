//! Login sessions: one opaque bearer token per device.

use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use uuid::Uuid;

use crate::auth::{Role, UserCtx};
use crate::crypto::{hash_token, new_token, verify_password};
use crate::db::{dur_ms, ms_to_dt, now_ms, uuid_at};
use crate::users::{User, get_user_by_id};
use crate::{Core, Error, Result};

pub const SESSION_TOKEN_PREFIX: &str = "tos";

/// Don't write `last_used_at` on every request; refresh at most this often.
const TOUCH_INTERVAL_MS: i64 = 5 * 60 * 1000;

#[derive(Debug, Clone, Serialize)]
pub struct SessionInfo {
    pub id: Uuid,
    pub device_name: String,
    pub created_at: Timestamp,
    pub last_used_at: Timestamp,
    pub expires_at: Timestamp,
    /// True for the session making the request.
    pub current: bool,
}

#[derive(Debug, Clone)]
pub struct LoginResult {
    /// The bearer token. Shown to the client once; only its hash is stored.
    pub token: String,
    pub session_id: Uuid,
    pub expires_at: Timestamp,
    pub user: User,
}

pub(crate) fn clean_device_name(name: Option<&str>) -> String {
    let name: String = name
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect();
    let name = name.trim();
    if name.is_empty() {
        "unknown device".into()
    } else {
        name.into()
    }
}

/// Create a session row inside an existing transaction.
pub(crate) fn insert_session(
    conn: &Connection,
    user: User,
    device_name: &str,
    ttl: jiff::SignedDuration,
) -> Result<LoginResult> {
    let token = new_token(SESSION_TOKEN_PREFIX);
    let id = Uuid::now_v7();
    let now = now_ms();
    let expires = now + dur_ms(ttl);
    conn.execute(
        "INSERT INTO sessions (id, user_id, token_hash, device_name, created_at, last_used_at, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6)",
        params![id.to_string(), user.id.to_string(), hash_token(&token), device_name, now, expires],
    )?;
    Ok(LoginResult {
        token,
        session_id: id,
        expires_at: ms_to_dt(expires),
        user,
    })
}

impl Core {
    /// Verify credentials and open a new session. All failure modes (unknown user,
    /// wrong password, disabled account) return [`Error::Unauthorized`].
    pub async fn login(
        &self,
        username: &str,
        password: String,
        device_name: Option<&str>,
    ) -> Result<LoginResult> {
        let username = username.trim().to_owned();
        let row: Option<(String, String, bool)> = self
            .db()
            .read(move |c| {
                Ok(c.query_row(
                    "SELECT id, password_hash, disabled FROM users WHERE username = ?1",
                    [username],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?)
            })
            .await?;
        let (id, hash, disabled) = match row {
            Some((id, hash, disabled)) => (Some(id), Some(hash), disabled),
            None => (None, None, false),
        };
        // Always run the verifier so response time doesn't reveal valid usernames.
        let ok = verify_password(password, hash).await?;
        let id = match id {
            Some(id) if ok && !disabled => {
                Uuid::parse_str(&id).map_err(|e| Error::Internal(e.into()))?
            }
            _ => return Err(Error::Unauthorized),
        };

        let device = clean_device_name(device_name);
        let ttl = self.config().session_ttl;
        self.db()
            .write(move |c| {
                let user = get_user_by_id(c, id)?;
                insert_session(c, user, &device, ttl)
            })
            .await
    }

    /// Resolve a bearer token to a user context. Returns `Ok(None)` for unknown,
    /// expired or revoked tokens and for disabled accounts.
    pub async fn authenticate(&self, token: &str) -> Result<Option<UserCtx>> {
        if !token.starts_with(SESSION_TOKEN_PREFIX) || token.len() > 128 {
            return Ok(None);
        }
        let hash = hash_token(token);
        let now = now_ms();
        let found = self
            .db()
            .read(move |c| {
                Ok(c.query_row(
                    "SELECT s.id, s.last_used_at, u.id, u.username, u.role
                     FROM sessions s JOIN users u ON u.id = s.user_id
                     WHERE s.token_hash = ?1 AND s.expires_at > ?2 AND u.disabled = 0",
                    params![hash, now],
                    |r| {
                        Ok((
                            uuid_at(r, 0)?,
                            r.get::<_, i64>(1)?,
                            uuid_at(r, 2)?,
                            r.get::<_, String>(3)?,
                            Role::parse(&r.get::<_, String>(4)?)?,
                        ))
                    },
                )
                .optional()?)
            })
            .await?;
        let Some((session_id, last_used, user_id, username, role)) = found else {
            return Ok(None);
        };

        if now - last_used > TOUCH_INTERVAL_MS {
            let expires = now + dur_ms(self.config().session_ttl);
            self.db()
                .write(move |c| {
                    c.execute(
                        "UPDATE sessions SET last_used_at = ?2, expires_at = ?3 WHERE id = ?1",
                        params![session_id.to_string(), now, expires],
                    )?;
                    Ok(())
                })
                .await?;
        }
        Ok(Some(UserCtx::new(
            user_id,
            username,
            role,
            Some(session_id),
        )))
    }

    /// End the session used by `ctx`.
    pub async fn logout(&self, ctx: &UserCtx) -> Result<()> {
        let Some(sid) = ctx.session_id() else {
            return Ok(());
        };
        self.revoke_session(ctx, sid).await
    }

    pub async fn list_sessions(&self, ctx: &UserCtx) -> Result<Vec<SessionInfo>> {
        let user_id = ctx.user_id();
        let current = ctx.session_id();
        let now = now_ms();
        self.db()
            .read(move |c| {
                let mut stmt = c.prepare(
                    "SELECT id, device_name, created_at, last_used_at, expires_at FROM sessions
                     WHERE user_id = ?1 AND expires_at > ?2 ORDER BY last_used_at DESC",
                )?;
                let rows = stmt.query_map(params![user_id.to_string(), now], |r| {
                    let id = uuid_at(r, 0)?;
                    Ok(SessionInfo {
                        id,
                        device_name: r.get(1)?,
                        created_at: ms_to_dt(r.get(2)?),
                        last_used_at: ms_to_dt(r.get(3)?),
                        expires_at: ms_to_dt(r.get(4)?),
                        current: Some(id) == current,
                    })
                })?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await
    }

    /// Revoke one of the caller's own sessions. Other users' sessions are `NotFound`.
    pub async fn revoke_session(&self, ctx: &UserCtx, session_id: Uuid) -> Result<()> {
        let user_id = ctx.user_id();
        let n = self
            .db()
            .write(move |c| {
                Ok(c.execute(
                    "DELETE FROM sessions WHERE id = ?1 AND user_id = ?2",
                    params![session_id.to_string(), user_id.to_string()],
                )?)
            })
            .await?;
        if n == 0 { Err(Error::NotFound) } else { Ok(()) }
    }

    /// Delete expired sessions; returns how many were removed.
    pub async fn purge_expired_sessions(&self) -> Result<usize> {
        let now = now_ms();
        self.db()
            .write(move |c| Ok(c.execute("DELETE FROM sessions WHERE expires_at <= ?1", [now])?))
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::AdminCtx;
    use crate::testutil;
    use crate::users::{NewUser, UserPatch};

    async fn setup() -> (testutil::TestCore, User, User) {
        let core = testutil::core().await;
        let op = AdminCtx::local_operator();
        let mk = |name: &str, role| NewUser {
            username: name.into(),
            display_name: None,
            password: "password123".into(),
            role,
        };
        let a = core
            .create_user(&op, mk("alice", Role::Admin))
            .await
            .unwrap();
        let b = core.create_user(&op, mk("bob", Role::User)).await.unwrap();
        (core, a, b)
    }

    #[tokio::test]
    async fn login_authenticate_logout() {
        let (core, alice, _) = setup().await;
        let res = core
            .login("ALICE", "password123".into(), Some("laptop"))
            .await
            .unwrap();
        assert_eq!(res.user.id, alice.id);
        let ctx = core.authenticate(&res.token).await.unwrap().unwrap();
        assert_eq!(ctx.user_id(), alice.id);
        assert!(ctx.is_admin());
        core.logout(&ctx).await.unwrap();
        assert!(core.authenticate(&res.token).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn wrong_password_and_unknown_user_look_identical() {
        let (core, _, _) = setup().await;
        assert!(matches!(
            core.login("alice", "nope-nope".into(), None).await,
            Err(Error::Unauthorized)
        ));
        assert!(matches!(
            core.login("nobody", "nope-nope".into(), None).await,
            Err(Error::Unauthorized)
        ));
        assert!(core.authenticate("tos_garbage").await.unwrap().is_none());
        assert!(core.authenticate("not-a-token").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn users_cannot_touch_each_others_sessions() {
        let (core, _, _) = setup().await;
        let a = core
            .login("alice", "password123".into(), None)
            .await
            .unwrap();
        let b = core.login("bob", "password123".into(), None).await.unwrap();
        let bob = core.authenticate(&b.token).await.unwrap().unwrap();

        assert!(matches!(
            core.revoke_session(&bob, a.session_id).await,
            Err(Error::NotFound)
        ));
        let bobs = core.list_sessions(&bob).await.unwrap();
        assert_eq!(bobs.len(), 1);
        assert!(bobs[0].current);
        assert!(core.authenticate(&a.token).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn disabling_or_resetting_password_revokes_sessions() {
        let (core, _, bob) = setup().await;
        let op = AdminCtx::local_operator();
        let s = core.login("bob", "password123".into(), None).await.unwrap();
        core.update_user(
            &op,
            bob.id,
            UserPatch {
                disabled: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(core.authenticate(&s.token).await.unwrap().is_none());
        assert!(matches!(
            core.login("bob", "password123".into(), None).await,
            Err(Error::Unauthorized)
        ));

        core.update_user(
            &op,
            bob.id,
            UserPatch {
                disabled: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let s = core.login("bob", "password123".into(), None).await.unwrap();
        core.update_user(
            &op,
            bob.id,
            UserPatch {
                password: Some("newpassword1".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(core.authenticate(&s.token).await.unwrap().is_none());
        core.login("bob", "newpassword1".into(), None)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn change_password_keeps_current_session_only() {
        let (core, _, _) = setup().await;
        let s1 = core
            .login("bob", "password123".into(), Some("phone"))
            .await
            .unwrap();
        let s2 = core
            .login("bob", "password123".into(), Some("laptop"))
            .await
            .unwrap();
        let ctx = core.authenticate(&s1.token).await.unwrap().unwrap();
        assert!(matches!(
            core.change_password(&ctx, "wrong-pass".into(), "newpassword1".into())
                .await,
            Err(Error::Unauthorized)
        ));
        core.change_password(&ctx, "password123".into(), "newpassword1".into())
            .await
            .unwrap();
        assert!(core.authenticate(&s1.token).await.unwrap().is_some());
        assert!(core.authenticate(&s2.token).await.unwrap().is_none());
    }
}
