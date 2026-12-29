//! Admin policy for what users may connect the server to: private-network
//! URLs, user-added network tools (MCP servers, HTTP tools), and whether the
//! operator allowed running commands at all.

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use torg_net::Access;
use uuid::Uuid;

use crate::auth::{AdminCtx, Role, UserCtx};
use crate::server_settings::{get, put};
use crate::{Core, Error, Result};

const KEY: &str = "network.policy";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct NetworkPolicy {
    /// Let non-admin users point providers, CalDAV accounts, MCP servers and
    /// HTTP tools at loopback / private / link-local addresses.
    pub allow_user_private_urls: bool,
    /// Let non-admin users add their own MCP servers and HTTP tools.
    pub allow_user_network_tools: bool,
}

impl Default for NetworkPolicy {
    fn default() -> Self {
        Self {
            allow_user_private_urls: false,
            allow_user_network_tools: true,
        }
    }
}

/// What admins see: the policy plus the operator's command switch (read-only).
#[derive(Debug, Clone, Serialize)]
pub struct NetworkSettings {
    #[serde(flatten)]
    pub policy: NetworkPolicy,
    /// Started with `--allow-commands`: stdio MCP servers and shell tools are available.
    pub commands_allowed: bool,
}

pub(crate) fn load(conn: &Connection) -> Result<NetworkPolicy> {
    Ok(get(conn, KEY)?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default())
}

fn role_of(conn: &Connection, user: Uuid) -> Result<Option<Role>> {
    use rusqlite::OptionalExtension;
    let role: Option<String> = conn
        .query_row(
            "SELECT role FROM users WHERE id = ?1",
            [user.to_string()],
            |r| r.get(0),
        )
        .optional()?;
    Ok(role.map(|r| {
        if r == "admin" {
            Role::Admin
        } else {
            Role::User
        }
    }))
}

/// Access level for something owned by `owner` (`None` = shared / set up by an admin).
pub(crate) fn access_for(conn: &Connection, owner: Option<Uuid>) -> Result<Access> {
    let Some(owner) = owner else {
        return Ok(Access::Any);
    };
    if role_of(conn, owner)? == Some(Role::Admin) || load(conn)?.allow_user_private_urls {
        return Ok(Access::Any);
    }
    Ok(Access::PublicOnly)
}

impl Core {
    pub(crate) async fn access_for(&self, owner: Option<Uuid>) -> Result<Access> {
        self.db().read(move |c| access_for(c, owner)).await
    }

    pub(crate) async fn access_for_user(&self, ctx: &UserCtx) -> Result<Access> {
        if ctx.is_admin() {
            return Ok(Access::Any);
        }
        self.access_for(Some(ctx.user_id())).await
    }

    pub(crate) async fn network_policy(&self) -> Result<NetworkPolicy> {
        self.db().read(load).await
    }

    /// Non-admins may add MCP servers / HTTP tools only if the admin allows it.
    pub(crate) async fn require_network_tools(&self, ctx: &UserCtx) -> Result<()> {
        if ctx.is_admin() || self.network_policy().await?.allow_user_network_tools {
            Ok(())
        } else {
            Err(Error::Forbidden)
        }
    }

    pub async fn network_settings(&self, _admin: &AdminCtx) -> Result<NetworkSettings> {
        Ok(NetworkSettings {
            policy: self.network_policy().await?,
            commands_allowed: self.config().allow_commands,
        })
    }

    pub async fn set_network_policy(
        &self,
        admin: &AdminCtx,
        policy: NetworkPolicy,
    ) -> Result<NetworkSettings> {
        let json = serde_json::to_string(&policy).map_err(|e| Error::Internal(e.into()))?;
        self.db().write(move |c| put(c, KEY, Some(&json))).await?;
        self.network_settings(admin).await
    }
}
