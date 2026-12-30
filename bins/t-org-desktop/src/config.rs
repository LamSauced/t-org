//! The desktop app's own settings (which server to show), in the app config dir.

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DesktopConfig {
    /// "host" (a server inside this app), "remote" (a server address) or
    /// "paired" (a server reached through remote access); unset on first start.
    pub mode: Option<String>,
    /// Remote server, e.g. "http://192.168.1.5:7700".
    pub server_url: Option<String>,
    /// Hosting: accept connections from other devices on the network.
    pub lan: bool,
    /// Hosting: allow command MCP servers and shell tools.
    pub allow_commands: bool,
    /// Hosting: let the admin point the assistant's working folder at any folder here.
    pub allow_folders: bool,
    /// The server this device is paired with (includes this device's key).
    pub paired: Option<torg_remote::client::PairedServer>,
}

impl DesktopConfig {
    fn path(app: &AppHandle) -> Option<std::path::PathBuf> {
        app.path()
            .app_config_dir()
            .ok()
            .map(|d| d.join("desktop.json"))
    }

    pub fn load(app: &AppHandle) -> Self {
        Self::path(app)
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, app: &AppHandle) -> anyhow::Result<()> {
        let p = Self::path(app).ok_or_else(|| anyhow::anyhow!("no config directory"))?;
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d)?;
        }
        let tmp = p.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        // It may hold this device's pairing key: readable by this user only.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        }
        std::fs::rename(tmp, p)?;
        Ok(())
    }
}
