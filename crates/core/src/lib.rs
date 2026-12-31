//! t-org core: domain logic and storage, independent of HTTP and UI.

pub mod agent;
pub mod auth;
pub mod calendar;
pub mod chat;
pub mod crypto;
pub mod db;
mod download;
pub mod email;
mod error;
pub mod files;
pub mod invites;
pub mod mcp;
pub mod memory;
pub mod netpolicy;
pub mod notes;
mod ocr;
pub mod profiles;
pub mod push;
pub mod reminders;
pub mod remote;
pub mod server_settings;
pub mod sessions;
pub mod settings;
pub mod sync;
mod sync_remote;
pub mod telegram;
pub mod textract;
pub mod tools;
pub mod users;
pub mod vision;
pub mod workspace;

use std::path::Path;
use std::sync::Arc;

pub use auth::{AdminCtx, Role, UserCtx};
pub use crypto::SecretBox;
pub use db::Db;
pub use error::{Error, Result};
pub use torg_calendar as cal;
pub use torg_providers as providers;

#[derive(Debug, Clone)]
pub struct CoreConfig {
    /// Sliding session lifetime: extended whenever the session is used.
    pub session_ttl: jiff::SignedDuration,
    /// Default validity of a newly created invite.
    pub invite_ttl: jiff::SignedDuration,
    /// Operator switch (`--allow-commands`): lets admins add stdio MCP servers
    /// and shell tools, which run programs on this machine.
    pub allow_commands: bool,
    /// Where downloaded models live. Default: `models/` next to the database.
    pub models_dir: Option<std::path::PathBuf>,
    /// Operator switch (`--allow-folders`): lets admins point their working
    /// folder at any directory on this machine (others get a managed folder).
    pub allow_folders: bool,
    /// Google and Microsoft calendar sign-in (work in progress; not yet
    /// verified against the real services). Off: connecting is refused.
    pub oauth_sync: bool,
}

impl Default for CoreConfig {
    fn default() -> Self {
        Self {
            session_ttl: jiff::SignedDuration::from_hours(24 * 90),
            invite_ttl: jiff::SignedDuration::from_hours(24 * 7),
            allow_commands: false,
            models_dir: None,
            oauth_sync: false,
            allow_folders: false,
        }
    }
}

/// Cheap-to-clone handle to all core services.
#[derive(Clone)]
pub struct Core {
    inner: Arc<CoreInner>,
}

struct CoreInner {
    db: Db,
    secrets: SecretBox,
    config: CoreConfig,
    turns: agent::ActiveTurns,
    bus: reminders::Bus,
    /// Sync links currently being synced (prevents overlapping runs).
    syncing: std::sync::Mutex<std::collections::HashSet<uuid::Uuid>>,
    /// Per-account lock serializing OAuth token refreshes (e.g. Microsoft rotates refresh tokens).
    oauth_refresh:
        std::sync::Mutex<std::collections::HashMap<uuid::Uuid, Arc<tokio::sync::Mutex<()>>>>,
    /// Connections to MCP servers.
    mcp: mcp::McpManager,
    /// Memory indexer state.
    memory: memory::State,
    /// OCR engine (loaded on first use).
    ocr: ocr::OcrState,
    /// Remote access: settings changes and live status.
    remote: remote::RemoteState,
    /// Telegram bot bridge: settings changes and live status.
    telegram: telegram::TelegramState,
    models_dir: std::path::PathBuf,
    data_dir: std::path::PathBuf,
    /// OAuth sign-ins in progress, by `state`.
    oauth_pending: std::sync::Mutex<std::collections::HashMap<String, sync::PendingAuth>>,
    /// Tests: use this model client instead of building one from the profile.
    #[cfg(test)]
    test_provider: std::sync::Mutex<Option<Arc<dyn torg_providers::ChatProvider>>>,
}

impl Core {
    pub async fn open(
        db_path: impl AsRef<Path>,
        secrets: SecretBox,
        config: CoreConfig,
    ) -> Result<Self> {
        let models_dir = config.models_dir.clone().unwrap_or_else(|| {
            db_path
                .as_ref()
                .parent()
                .unwrap_or(Path::new("."))
                .join("models")
        });
        let data_dir = db_path
            .as_ref()
            .parent()
            .unwrap_or(Path::new("."))
            .to_path_buf();
        let db = Db::open(db_path).await?;
        Ok(Self {
            inner: Arc::new(CoreInner {
                db,
                secrets,
                config,
                turns: Default::default(),
                bus: reminders::new_bus(),
                syncing: Default::default(),
                oauth_refresh: Default::default(),
                oauth_pending: Default::default(),
                mcp: Default::default(),
                memory: Default::default(),
                ocr: Default::default(),
                remote: Default::default(),
                telegram: Default::default(),
                models_dir,
                data_dir,
                #[cfg(test)]
                test_provider: Default::default(),
            }),
        })
    }

    pub fn db(&self) -> &Db {
        &self.inner.db
    }

    pub fn secrets(&self) -> &SecretBox {
        &self.inner.secrets
    }

    pub fn config(&self) -> &CoreConfig {
        &self.inner.config
    }

    /// The directory holding the database (and other server data).
    pub fn data_dir(&self) -> &Path {
        &self.inner.data_dir
    }

    /// Where downloaded models are stored.
    pub fn models_dir(&self) -> &Path {
        &self.inner.models_dir
    }
}

#[cfg(test)]
pub(crate) mod testutil {
    use super::*;

    pub struct TestCore {
        pub core: Core,
        _dir: tempfile::TempDir,
    }

    impl std::ops::Deref for TestCore {
        type Target = Core;
        fn deref(&self) -> &Core {
            &self.core
        }
    }

    /// Tests exercise everything, including the work-in-progress OAuth sync.
    pub async fn core() -> TestCore {
        core_with(CoreConfig {
            oauth_sync: true,
            ..Default::default()
        })
        .await
    }

    pub async fn core_with(config: CoreConfig) -> TestCore {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::open(
            dir.path().join("t-org.db"),
            SecretBox::from_key(&[1u8; 32]),
            config,
        )
        .await
        .unwrap();
        TestCore { core, _dir: dir }
    }

    /// Create a user and return an authenticated context for them.
    pub async fn login(core: &Core, name: &str, role: Role) -> UserCtx {
        core.create_user(
            &AdminCtx::local_operator(),
            users::NewUser {
                username: name.into(),
                display_name: None,
                password: "password123".into(),
                role,
            },
        )
        .await
        .unwrap();
        let res = core.login(name, "password123".into(), None).await.unwrap();
        core.authenticate(&res.token).await.unwrap().unwrap()
    }

    impl TestCore {
        pub fn set_provider(&self, p: Arc<dyn torg_providers::ChatProvider>) {
            *self.core.inner.test_provider.lock().unwrap() = Some(p);
        }
    }
}
