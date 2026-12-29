//! Authorization contexts.
//!
//! Every operation on user-owned data takes a [`UserCtx`]; every admin operation
//! takes an [`AdminCtx`]. A `UserCtx` can only be obtained by authenticating a
//! session token (or logging in), so code outside this crate cannot forge one.
//! Repository queries filter by `ctx.user_id()`, which keeps users isolated.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Admin,
    User,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Admin => "admin",
            Role::User => "user",
        }
    }

    pub(crate) fn parse(s: &str) -> rusqlite::Result<Self> {
        match s {
            "admin" => Ok(Role::Admin),
            "user" => Ok(Role::User),
            other => Err(rusqlite::Error::FromSqlConversionFailure(
                0,
                rusqlite::types::Type::Text,
                format!("unknown role {other:?}").into(),
            )),
        }
    }
}

/// An authenticated user, as established by a session token.
#[derive(Debug, Clone)]
pub struct UserCtx {
    user_id: Uuid,
    username: String,
    role: Role,
    session_id: Option<Uuid>,
}

impl UserCtx {
    pub(crate) fn new(
        user_id: Uuid,
        username: String,
        role: Role,
        session_id: Option<Uuid>,
    ) -> Self {
        Self {
            user_id,
            username,
            role,
            session_id,
        }
    }

    pub fn user_id(&self) -> Uuid {
        self.user_id
    }
    pub fn username(&self) -> &str {
        &self.username
    }
    pub fn role(&self) -> Role {
        self.role
    }
    pub fn is_admin(&self) -> bool {
        self.role == Role::Admin
    }
    /// The session this request was authenticated with.
    pub fn session_id(&self) -> Option<Uuid> {
        self.session_id
    }

    pub fn require_admin(&self) -> Result<AdminCtx> {
        if self.is_admin() {
            Ok(AdminCtx {
                actor: Some(self.clone()),
            })
        } else {
            Err(Error::Forbidden)
        }
    }
}

/// Proof of admin rights: either an authenticated admin user or the local
/// operator running the CLI on the server machine.
#[derive(Debug, Clone)]
pub struct AdminCtx {
    actor: Option<UserCtx>,
}

impl AdminCtx {
    /// Admin context for the local CLI. Only use from code that already has
    /// direct access to the server's data directory (i.e. the server binary).
    pub fn local_operator() -> Self {
        Self { actor: None }
    }

    /// The admin user acting, or `None` for the local operator.
    pub fn actor(&self) -> Option<&UserCtx> {
        self.actor.as_ref()
    }

    pub fn actor_id(&self) -> Option<Uuid> {
        self.actor.as_ref().map(|a| a.user_id)
    }
}
