//! User accounts and administration.

use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::auth::{AdminCtx, Role, UserCtx};
use crate::crypto::{hash_password, validate_password, verify_password};
use crate::db::{ms_to_dt, now_ms, uuid_at};
use crate::error::is_unique_violation;
use crate::{Core, Error, Result};

#[derive(Debug, Clone, Serialize)]
pub struct User {
    pub id: Uuid,
    pub username: String,
    pub display_name: String,
    pub role: Role,
    pub disabled: bool,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NewUser {
    pub username: String,
    #[serde(default)]
    pub display_name: Option<String>,
    pub password: String,
    #[serde(default = "default_role")]
    pub role: Role,
}

fn default_role() -> Role {
    Role::User
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct UserPatch {
    pub display_name: Option<String>,
    pub role: Option<Role>,
    pub disabled: Option<bool>,
    /// Admin password reset. Revokes all of the user's sessions.
    pub password: Option<String>,
}

pub(crate) const USER_COLS: &str =
    "id, username, display_name, role, disabled, created_at, updated_at";

pub(crate) fn user_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<User> {
    Ok(User {
        id: uuid_at(row, 0)?,
        username: row.get(1)?,
        display_name: row.get(2)?,
        role: Role::parse(&row.get::<_, String>(3)?)?,
        disabled: row.get(4)?,
        created_at: ms_to_dt(row.get(5)?),
        updated_at: ms_to_dt(row.get(6)?),
    })
}

pub fn validate_username(name: &str) -> Result<()> {
    let ok_len = (3..=32).contains(&name.len());
    let ok_chars = name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
    let ok_start = name
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric());
    if ok_len && ok_chars && ok_start {
        Ok(())
    } else {
        Err(Error::invalid(
            "username must be 3-32 characters: letters, digits, '_', '-', '.', starting with a letter or digit",
        ))
    }
}

pub(crate) fn clean_display_name(name: Option<&str>, fallback: &str) -> Result<String> {
    let name = name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback);
    if name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err(Error::invalid(
            "display name must be at most 64 printable characters",
        ));
    }
    Ok(name.to_owned())
}

/// Insert a user row inside an existing transaction. `password_hash` must already be hashed.
pub(crate) fn insert_user(
    conn: &Connection,
    username: &str,
    display_name: &str,
    password_hash: &str,
    role: Role,
) -> Result<User> {
    let id = Uuid::now_v7();
    let now = now_ms();
    conn.execute(
        "INSERT INTO users (id, username, display_name, password_hash, role, disabled, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6, ?6)",
        params![id.to_string(), username, display_name, password_hash, role.as_str(), now],
    )
    .map_err(|e| {
        if is_unique_violation(&e) {
            Error::conflict("username is already taken")
        } else {
            e.into()
        }
    })?;
    get_user_by_id(conn, id)
}

pub(crate) fn get_user_by_id(conn: &Connection, id: Uuid) -> Result<User> {
    conn.query_row(
        &format!("SELECT {USER_COLS} FROM users WHERE id = ?1"),
        [id.to_string()],
        user_from_row,
    )
    .optional()?
    .ok_or(Error::NotFound)
}

/// Fails if removing admin rights from `id` (demote, disable, delete) would leave
/// the server without any active admin.
fn ensure_not_last_admin(conn: &Connection, id: Uuid) -> Result<()> {
    let others: i64 = conn.query_row(
        "SELECT COUNT(*) FROM users WHERE role = 'admin' AND disabled = 0 AND id != ?1",
        [id.to_string()],
        |r| r.get(0),
    )?;
    if others == 0 {
        Err(Error::conflict("cannot remove the last active admin"))
    } else {
        Ok(())
    }
}

impl Core {
    /// Number of user accounts. Used to detect a fresh install that needs an admin.
    pub async fn user_count(&self) -> Result<i64> {
        self.db()
            .read(|c| Ok(c.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))?))
            .await
    }

    pub async fn create_user(&self, _admin: &AdminCtx, new: NewUser) -> Result<User> {
        let username = new.username.trim().to_owned();
        validate_username(&username)?;
        let display_name = clean_display_name(new.display_name.as_deref(), &username)?;
        validate_password(&new.password)?;
        let hash = hash_password(new.password).await?;
        self.db()
            .write(move |c| insert_user(c, &username, &display_name, &hash, new.role))
            .await
    }

    pub async fn list_users(&self, _admin: &AdminCtx) -> Result<Vec<User>> {
        self.db()
            .read(|c| {
                let mut stmt = c.prepare(&format!(
                    "SELECT {USER_COLS} FROM users ORDER BY username COLLATE NOCASE"
                ))?;
                let rows = stmt.query_map([], user_from_row)?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await
    }

    pub async fn get_user(&self, _admin: &AdminCtx, id: Uuid) -> Result<User> {
        self.db().read(move |c| get_user_by_id(c, id)).await
    }

    pub async fn find_user_by_username(&self, _admin: &AdminCtx, username: &str) -> Result<User> {
        let username = username.trim().to_owned();
        self.db()
            .read(move |c| {
                c.query_row(
                    &format!("SELECT {USER_COLS} FROM users WHERE username = ?1"),
                    [username],
                    user_from_row,
                )
                .optional()?
                .ok_or(Error::NotFound)
            })
            .await
    }

    /// Look up a user id by username (used before creating a session over remote access).
    pub async fn user_id_for_username(&self, username: &str) -> Result<Option<Uuid>> {
        let username = username.trim().to_lowercase();
        self.db()
            .read(move |c| {
                let raw: Option<String> = c
                    .query_row(
                        "SELECT id FROM users WHERE LOWER(username) = ?1",
                        [username],
                        |r| r.get(0),
                    )
                    .optional()?;
                Ok(raw.and_then(|s| s.parse().ok()))
            })
            .await
    }

    pub async fn update_user(&self, _admin: &AdminCtx, id: Uuid, patch: UserPatch) -> Result<User> {
        let display_name = patch
            .display_name
            .as_deref()
            .map(|n| {
                if n.trim().is_empty() {
                    Err(Error::invalid("display name cannot be empty"))
                } else {
                    clean_display_name(Some(n), "")
                }
            })
            .transpose()?;
        let new_hash = match patch.password {
            Some(pw) => {
                validate_password(&pw)?;
                Some(hash_password(pw).await?)
            }
            None => None,
        };
        let (role, disabled) = (patch.role, patch.disabled);

        let (user, newly_disabled) = self
            .db()
            .write(move |c| {
                let tx = c.transaction()?;
                let current = get_user_by_id(&tx, id)?;
                let new_role = role.unwrap_or(current.role);
                let new_disabled = disabled.unwrap_or(current.disabled);
                let loses_admin = current.role == Role::Admin
                    && !current.disabled
                    && (new_role != Role::Admin || new_disabled);
                if loses_admin {
                    ensure_not_last_admin(&tx, id)?;
                }
                let now = now_ms();
                tx.execute(
                    "UPDATE users SET display_name = COALESCE(?2, display_name), role = ?3,
                         disabled = ?4, password_hash = COALESCE(?5, password_hash), updated_at = ?6
                     WHERE id = ?1",
                    params![
                        id.to_string(),
                        display_name,
                        new_role.as_str(),
                        new_disabled,
                        new_hash,
                        now
                    ],
                )?;
                let newly_disabled = new_disabled && !current.disabled;
                // Credentials changed or account locked: sign the user out everywhere.
                if new_hash.is_some() || newly_disabled {
                    tx.execute("DELETE FROM sessions WHERE user_id = ?1", [id.to_string()])?;
                }
                let user = get_user_by_id(&tx, id)?;
                tx.commit()?;
                Ok((user, newly_disabled))
            })
            .await?;
        if newly_disabled {
            self.publish(
                id,
                crate::reminders::ServerEvent::Changed { what: "devices" },
            );
        }
        Ok(user)
    }

    pub async fn delete_user(&self, _admin: &AdminCtx, id: Uuid) -> Result<()> {
        self.db()
            .write(move |c| {
                let tx = c.transaction()?;
                let user = get_user_by_id(&tx, id)?;
                if user.role == Role::Admin && !user.disabled {
                    ensure_not_last_admin(&tx, id)?;
                }
                // Sessions and all other user-owned rows cascade.
                tx.execute("DELETE FROM users WHERE id = ?1", [id.to_string()])?;
                tx.commit()?;
                Ok(())
            })
            .await?;
        self.publish(
            id,
            crate::reminders::ServerEvent::Changed { what: "devices" },
        );
        let ws = self.managed_root(id);
        let hist = self
            .data_dir()
            .join("workspace-history")
            .join(id.to_string());
        let _ = tokio::task::spawn_blocking(move || {
            let _ = std::fs::remove_dir_all(ws);
            let _ = std::fs::remove_dir_all(hist);
        })
        .await;
        Ok(())
    }

    // ----------------------------------------------------------- self-service

    pub async fn me(&self, ctx: &UserCtx) -> Result<User> {
        let id = ctx.user_id();
        self.db().read(move |c| get_user_by_id(c, id)).await
    }

    pub async fn update_display_name(&self, ctx: &UserCtx, display_name: &str) -> Result<User> {
        if display_name.trim().is_empty() {
            return Err(Error::invalid("display name cannot be empty"));
        }
        let name = clean_display_name(Some(display_name), "")?;
        let id = ctx.user_id();
        self.db()
            .write(move |c| {
                c.execute(
                    "UPDATE users SET display_name = ?2, updated_at = ?3 WHERE id = ?1",
                    params![id.to_string(), name, now_ms()],
                )?;
                get_user_by_id(c, id)
            })
            .await
    }

    /// Change own password; signs out all *other* sessions.
    pub async fn change_password(&self, ctx: &UserCtx, current: String, new: String) -> Result<()> {
        validate_password(&new)?;
        let id = ctx.user_id();
        let stored: Option<String> = self
            .db()
            .read(move |c| {
                Ok(c.query_row(
                    "SELECT password_hash FROM users WHERE id = ?1",
                    [id.to_string()],
                    |r| r.get(0),
                )
                .optional()?)
            })
            .await?;
        if !verify_password(current, stored).await? {
            return Err(Error::Unauthorized);
        }
        let hash = hash_password(new).await?;
        let keep = ctx.session_id().map(|s| s.to_string()).unwrap_or_default();
        self.db()
            .write(move |c| {
                let tx = c.transaction()?;
                tx.execute(
                    "UPDATE users SET password_hash = ?2, updated_at = ?3 WHERE id = ?1",
                    params![id.to_string(), hash, now_ms()],
                )?;
                tx.execute(
                    "DELETE FROM sessions WHERE user_id = ?1 AND id != ?2",
                    params![id.to_string(), keep],
                )?;
                tx.commit()?;
                Ok(())
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil;

    fn new_user(name: &str, role: Role) -> NewUser {
        NewUser {
            username: name.into(),
            display_name: None,
            password: "password123".into(),
            role,
        }
    }

    #[tokio::test]
    async fn create_and_duplicate_username() {
        let core = testutil::core().await;
        let op = AdminCtx::local_operator();
        let u = core
            .create_user(&op, new_user("Alice", Role::Admin))
            .await
            .unwrap();
        assert_eq!(u.display_name, "Alice");
        let err = core
            .create_user(&op, new_user("alice", Role::User))
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Conflict(_)), "{err:?}");
        assert_eq!(core.user_count().await.unwrap(), 1);
    }

    #[tokio::test]
    async fn rejects_bad_input() {
        let core = testutil::core().await;
        let op = AdminCtx::local_operator();
        for bad in ["ab", "-bob", "bob smith", "bob/x"] {
            assert!(
                core.create_user(&op, new_user(bad, Role::User))
                    .await
                    .is_err(),
                "{bad}"
            );
        }
        let mut short = new_user("bob", Role::User);
        short.password = "short".into();
        assert!(matches!(
            core.create_user(&op, short).await,
            Err(Error::Invalid(_))
        ));
    }

    #[tokio::test]
    async fn last_admin_is_protected() {
        let core = testutil::core().await;
        let op = AdminCtx::local_operator();
        let a = core
            .create_user(&op, new_user("admin1", Role::Admin))
            .await
            .unwrap();
        let demote = UserPatch {
            role: Some(Role::User),
            ..Default::default()
        };
        let disable = UserPatch {
            disabled: Some(true),
            ..Default::default()
        };
        assert!(matches!(
            core.update_user(&op, a.id, demote.clone()).await,
            Err(Error::Conflict(_))
        ));
        assert!(matches!(
            core.update_user(&op, a.id, disable).await,
            Err(Error::Conflict(_))
        ));
        assert!(matches!(
            core.delete_user(&op, a.id).await,
            Err(Error::Conflict(_))
        ));

        let b = core
            .create_user(&op, new_user("admin2", Role::Admin))
            .await
            .unwrap();
        core.update_user(&op, a.id, demote).await.unwrap();
        assert!(matches!(
            core.delete_user(&op, b.id).await,
            Err(Error::Conflict(_))
        ));
    }
}
