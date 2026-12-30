//! Phones don't host a server: they connect to one. This stub keeps the
//! shared code paths compiling; a `Host` can never exist on mobile.

use std::path::PathBuf;

use tauri::AppHandle;

pub enum Host {}

pub fn data_dir(_app: &AppHandle) -> anyhow::Result<PathBuf> {
    anyhow::bail!("phones connect to a t-org server")
}

impl Host {
    pub async fn start(
        _app: &AppHandle,
        _lan: bool,
        _allow_commands: bool,
        _allow_folders: bool,
    ) -> anyhow::Result<Self> {
        anyhow::bail!("running t-org on a phone isn't supported; connect to a t-org server")
    }

    pub fn url(&self) -> &str {
        match *self {}
    }

    pub fn same_options(&self, _lan: bool, _allow_commands: bool, _allow_folders: bool) -> bool {
        match *self {}
    }

    pub async fn needs_admin(&self) -> Result<bool, String> {
        match *self {}
    }

    pub async fn create_admin(&self, _username: String, _password: String) -> Result<(), String> {
        match *self {}
    }

    pub async fn stop(self) {
        match self {}
    }
}
