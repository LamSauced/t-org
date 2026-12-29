//! "This computer": a full t-org server running inside the desktop app.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;

use anyhow::Context;
use tauri::{AppHandle, Manager};
use tokio::sync::oneshot;
use torg_core::{Core, CoreConfig, SecretBox};

/// Ports tried in order. A fixed port keeps the web UI's origin (and so the
/// browser storage holding the sign-in) the same across launches.
const PORTS: std::ops::RangeInclusive<u16> = 7700..=7709;

pub struct Host {
    pub core: Core,
    pub url: String,
    pub lan: bool,
    pub allow_commands: bool,
    shutdown: oneshot::Sender<()>,
    task: tauri::async_runtime::JoinHandle<()>,
}

/// Database, master key and downloaded models live here.
pub fn data_dir(app: &AppHandle) -> anyhow::Result<PathBuf> {
    Ok(app.path().app_data_dir()?.join("server"))
}

impl Host {
    pub async fn start(app: &AppHandle, lan: bool, allow_commands: bool) -> anyhow::Result<Self> {
        let dir = data_dir(app)?;
        std::fs::create_dir_all(&dir).with_context(|| dir.display().to_string())?;
        let secrets = SecretBox::load_or_create(&dir.join("master.key"))?;
        let core = Core::open(
            dir.join("t-org.db"),
            secrets,
            CoreConfig {
                allow_commands,
                // Shared model cache (as for the CLI); default: next to the database.
                models_dir: std::env::var_os("T_ORG_MODELS_DIR").map(PathBuf::from),
                ..Default::default()
            },
        )
        .await?;
        let ip = if lan {
            IpAddr::V4(Ipv4Addr::UNSPECIFIED)
        } else {
            IpAddr::V4(Ipv4Addr::LOCALHOST)
        };
        let mut last_err = None;
        let mut listener = None;
        for port in PORTS {
            match tokio::net::TcpListener::bind(SocketAddr::new(ip, port)).await {
                Ok(l) => {
                    listener = Some(l);
                    break;
                }
                Err(e) => last_err = Some(e),
            }
        }
        let listener = listener.ok_or_else(|| {
            anyhow::anyhow!(
                "no free port in {PORTS:?}: {}",
                last_err.map(|e| e.to_string()).unwrap_or_default()
            )
        })?;
        let port = listener.local_addr()?.port();
        let url = format!("http://127.0.0.1:{port}");
        // Google/Microsoft sign-in opens in this computer's browser and comes
        // back to the server: a loopback redirect works when nothing else is set.
        let op = torg_core::AdminCtx::local_operator();
        let settings = core.server_settings(&op).await?;
        if settings.public_url.is_none()
            || settings
                .public_url
                .as_deref()
                .is_some_and(|u| u.starts_with("http://127.0.0.1:"))
        {
            core.set_server_settings(
                &op,
                torg_core::server_settings::ServerSettings {
                    public_url: Some(url.clone()),
                },
            )
            .await?;
        }
        let (tx, rx) = oneshot::channel::<()>();
        let c = core.clone();
        let task = tauri::async_runtime::spawn(async move {
            if let Err(e) = torg_server::serve(c, listener, async {
                let _ = rx.await;
            })
            .await
            {
                tracing::error!(error = %e, "t-org server stopped");
            }
        });
        tracing::info!(port, lan, data_dir = %dir.display(), "t-org server running in the desktop app");
        Ok(Self {
            core,
            url: format!("http://127.0.0.1:{port}"),
            lan,
            allow_commands,
            shutdown: tx,
            task,
        })
    }

    pub async fn stop(self) {
        let _ = self.shutdown.send(());
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), self.task).await;
    }
}
