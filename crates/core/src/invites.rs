//! Invite codes: the only way to self-register an account.

use jiff::Timestamp;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::auth::{AdminCtx, Role};
use crate::crypto::{hash_password, hash_token, new_token, validate_password};
use crate::db::{dur_ms, ms_to_dt, now_ms, opt_uuid_at, uuid_at};
use crate::sessions::{LoginResult, clean_device_name, insert_session};
use crate::users::{clean_display_name, insert_user, validate_username};
use crate::{Core, Error, Result};

pub const INVITE_TOKEN_PREFIX: &str = "toi";

#[derive(Debug, Clone, Serialize)]
pub struct Invite {
    pub id: Uuid,
    pub role: Role,
    pub note: Option<String>,
    pub created_by: Option<Uuid>,
    pub created_at: Timestamp,
    pub expires_at: Timestamp,
    pub used_by: Option<Uuid>,
    pub used_at: Option<Timestamp>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct NewInvite {
    #[serde(default)]
    pub role: Option<Role>,
    #[serde(default)]
    pub note: Option<String>,
    /// Validity in hours; defaults to the server's invite TTL. Max 30 days.
    #[serde(default)]
    pub valid_hours: Option<u32>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Registration {
    pub invite: String,
    pub username: String,
    #[serde(default)]
    pub display_name: Option<String>,
    pub password: String,
    #[serde(default)]
    pub device_name: Option<String>,
}

const INVITE_COLS: &str = "id, role, note, created_by, created_at, expires_at, used_by, used_at";

fn invite_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Invite> {
    Ok(Invite {
        id: uuid_at(r, 0)?,
        role: Role::parse(&r.get::<_, String>(1)?)?,
        note: r.get(2)?,
        created_by: opt_uuid_at(r, 3)?,
        created_at: ms_to_dt(r.get(4)?),
        expires_at: ms_to_dt(r.get(5)?),
        used_by: opt_uuid_at(r, 6)?,
        used_at: r.get::<_, Option<i64>>(7)?.map(ms_to_dt),
    })
}

impl Core {
    /// Create an invite. Returns the one-time code (shown once) and the invite record.
    pub async fn create_invite(
        &self,
        admin: &AdminCtx,
        new: NewInvite,
    ) -> Result<(String, Invite)> {
        let ttl = match new.valid_hours {
            Some(h) if h == 0 || h > 24 * 30 => {
                return Err(Error::invalid("valid_hours must be between 1 and 720"));
            }
            Some(h) => jiff::SignedDuration::from_hours(h.into()),
            None => self.config().invite_ttl,
        };
        let note = new
            .note
            .map(|n| n.trim().chars().take(200).collect::<String>())
            .filter(|n| !n.is_empty());
        let role = new.role.unwrap_or(Role::User);
        let created_by = admin.actor_id().map(|u| u.to_string());
        let code = new_token(INVITE_TOKEN_PREFIX);
        let hash = hash_token(&code);
        let id = Uuid::now_v7();
        let invite = self
            .db()
            .write(move |c| {
                let now = now_ms();
                c.execute(
                    "INSERT INTO invites (id, token_hash, role, note, created_by, created_at, expires_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![id.to_string(), hash, role.as_str(), note, created_by, now, now + dur_ms(ttl)],
                )?;
                Ok(c.query_row(
                    &format!("SELECT {INVITE_COLS} FROM invites WHERE id = ?1"),
                    [id.to_string()],
                    invite_from_row,
                )?)
            })
            .await?;
        Ok((code, invite))
    }

    pub async fn list_invites(&self, _admin: &AdminCtx) -> Result<Vec<Invite>> {
        self.db()
            .read(|c| {
                let mut stmt = c.prepare(&format!(
                    "SELECT {INVITE_COLS} FROM invites ORDER BY created_at DESC"
                ))?;
                let rows = stmt.query_map([], invite_from_row)?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await
    }

    pub async fn delete_invite(&self, _admin: &AdminCtx, id: Uuid) -> Result<()> {
        let n = self
            .db()
            .write(move |c| Ok(c.execute("DELETE FROM invites WHERE id = ?1", [id.to_string()])?))
            .await?;
        if n == 0 { Err(Error::NotFound) } else { Ok(()) }
    }

    /// Redeem an invite: creates the account and logs it in.
    pub async fn register(&self, reg: Registration) -> Result<LoginResult> {
        let username = reg.username.trim().to_owned();
        validate_username(&username)?;
        let display_name = clean_display_name(reg.display_name.as_deref(), &username)?;
        validate_password(&reg.password)?;
        if !reg.invite.trim().starts_with(INVITE_TOKEN_PREFIX) {
            return Err(Error::invalid("invite code is invalid or expired"));
        }
        let invite_hash = hash_token(reg.invite.trim());
        let password_hash = hash_password(reg.password).await?;
        let device = clean_device_name(reg.device_name.as_deref());
        let ttl = self.config().session_ttl;

        self.db()
            .write(move |c| {
                let tx = c.transaction()?;
                let now = now_ms();
                let invite: Option<(String, String)> = tx
                    .query_row(
                        "SELECT id, role FROM invites
                         WHERE token_hash = ?1 AND used_at IS NULL AND expires_at > ?2",
                        params![invite_hash, now],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                let Some((invite_id, role)) = invite else {
                    return Err(Error::invalid("invite code is invalid or expired"));
                };
                let user = insert_user(
                    &tx,
                    &username,
                    &display_name,
                    &password_hash,
                    Role::parse(&role)?,
                )?;
                tx.execute(
                    "UPDATE invites SET used_by = ?2, used_at = ?3 WHERE id = ?1",
                    params![invite_id, user.id.to_string(), now],
                )?;
                let res = insert_session(&tx, user, &device, ttl)?;
                tx.commit()?;
                Ok(res)
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil;

    fn reg(code: &str, name: &str) -> Registration {
        Registration {
            invite: code.into(),
            username: name.into(),
            display_name: Some("Carol C".into()),
            password: "password123".into(),
            device_name: Some("phone".into()),
        }
    }

    #[tokio::test]
    async fn invite_is_single_use() {
        let core = testutil::core().await;
        let op = AdminCtx::local_operator();
        let (code, inv) = core.create_invite(&op, NewInvite::default()).await.unwrap();
        assert_eq!(inv.role, Role::User);

        let res = core.register(reg(&code, "carol")).await.unwrap();
        assert_eq!(res.user.display_name, "Carol C");
        assert!(core.authenticate(&res.token).await.unwrap().is_some());

        let again = core.register(reg(&code, "dave")).await.unwrap_err();
        assert!(matches!(again, Error::Invalid(_)));
        let invites = core.list_invites(&op).await.unwrap();
        assert_eq!(invites[0].used_by, Some(res.user.id));
    }

    #[tokio::test]
    async fn failed_registration_does_not_consume_invite() {
        let core = testutil::core().await;
        let op = AdminCtx::local_operator();
        core.create_user(
            &op,
            crate::users::NewUser {
                username: "carol".into(),
                display_name: None,
                password: "password123".into(),
                role: Role::User,
            },
        )
        .await
        .unwrap();
        let (code, _) = core.create_invite(&op, NewInvite::default()).await.unwrap();
        assert!(matches!(
            core.register(reg(&code, "carol")).await,
            Err(Error::Conflict(_))
        ));
        core.register(reg(&code, "carol2")).await.unwrap();
    }
}
