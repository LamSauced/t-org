//! t-org desktop: a window onto a t-org server: one hosted inside this app
//! ("this computer"), one at an address, or a paired one reached through
//! remote access (from anywhere; a local proxy serves the UI and forwards the
//! API through the encrypted connection). The bundled launcher page picks the
//! mode; after that the window shows the server's web UI.
//!
//! Security model:
//! - App commands (start the server, create the first admin, …) are allowed
//!   only for the bundled launcher (capabilities/launcher.json).
//! - Server pages get exactly one native ability, notifications, granted at
//!   runtime for that server's origin.
//! - The window only navigates within the launcher and the chosen server;
//!   other links and pop-ups open in the system browser.

use std::sync::Mutex;

use serde::Serialize;
use tauri::ipc::CapabilityBuilder;
#[cfg(desktop)]
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
#[cfg(desktop)]
use tauri::tray::TrayIconBuilder;
use tauri::webview::NewWindowResponse;
use tauri::{
    AppHandle, Emitter, Manager, RunEvent, State, Url, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder, WindowEvent,
};
#[cfg(desktop)]
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};
use tauri_plugin_opener::OpenerExt;
use torg_remote::client::RemoteClient;
use torg_remote::proxy::Proxy;

mod config;
#[cfg_attr(mobile, path = "host_mobile.rs")]
mod host;

use config::DesktopConfig;

const MAIN: &str = "main";

/// A paired server's connection and the local address showing it.
struct PairedConn {
    client: std::sync::Arc<RemoteClient>,
    proxy: Proxy,
}

pub struct AppState {
    config: Mutex<DesktopConfig>,
    host: tokio::sync::Mutex<Option<host::Host>>,
    paired: tokio::sync::Mutex<Option<PairedConn>>,
    /// Origin of the server the window shows (navigation stays within it).
    server_origin: Mutex<Option<String>>,
}

type CmdResult<T> = Result<T, String>;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// The launcher's own URL (differs on Windows).
fn launcher_url(query: &str) -> Url {
    let base = if cfg!(windows) {
        "http://tauri.localhost/index.html"
    } else {
        "tauri://localhost/index.html"
    };
    Url::parse(&format!("{base}{query}")).expect("valid launcher URL")
}

fn is_launcher(url: &Url) -> bool {
    matches!(url.scheme(), "tauri") || url.host_str() == Some("tauri.localhost")
}

fn origin_of(url: &Url) -> String {
    url.origin().ascii_serialization()
}

#[derive(Serialize)]
struct LauncherState {
    config: DesktopConfig,
    host_url: Option<String>,
    /// Hosting, and no accounts exist yet.
    needs_admin: bool,
    autostart: bool,
    data_dir: String,
    /// Phones only connect to servers.
    mobile: bool,
    /// The paired server's name, if this device is paired.
    paired_name: Option<String>,
    /// A name to suggest for this device when pairing.
    device_name: String,
}

fn default_device_name() -> String {
    if cfg!(target_os = "android") {
        return "Android phone".into();
    }
    let host = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok())
        .map(|h| h.trim().to_owned())
        .filter(|h| !h.is_empty());
    host.unwrap_or_else(|| "This computer".into())
}

#[cfg(desktop)]
fn autostart_enabled(app: &AppHandle) -> bool {
    app.autolaunch().is_enabled().unwrap_or(false)
}

#[cfg(mobile)]
fn autostart_enabled(_app: &AppHandle) -> bool {
    false
}

#[tauri::command]
async fn get_state(app: AppHandle, state: State<'_, AppState>) -> CmdResult<LauncherState> {
    let host = state.host.lock().await;
    let needs_admin = match host.as_ref() {
        Some(h) => h.needs_admin().await?,
        None => false,
    };
    Ok(LauncherState {
        config: state
            .config
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone(),
        host_url: host.as_ref().map(|h| h.url().to_owned()),
        needs_admin,
        autostart: autostart_enabled(&app),
        data_dir: host::data_dir(&app)
            .map(|d| d.display().to_string())
            .unwrap_or_default(),
        mobile: cfg!(mobile),
        paired_name: state
            .config
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .paired
            .as_ref()
            .map(|p| p.name.clone()),
        device_name: default_device_name(),
    })
}

/// Pair with the server in a pairing link (emits `pairing-waiting` while the
/// user must allow this device), then use it. Returns the server's name.
#[tauri::command]
async fn pair_server(
    app: AppHandle,
    state: State<'_, AppState>,
    link: String,
    device_name: String,
) -> CmdResult<String> {
    let name = if device_name.trim().is_empty() {
        default_device_name()
    } else {
        device_name
    };
    let waiting = app.clone();
    let paired = torg_remote::client::pair(&link, &name, move || {
        let _ = waiting.emit("pairing-waiting", ());
    })
    .await
    .map_err(err)?;
    if let Some(h) = state.host.lock().await.take() {
        h.stop().await;
    }
    *state.paired.lock().await = None;
    let mut c = state.config.lock().unwrap_or_else(|e| e.into_inner());
    c.mode = Some("paired".into());
    let server = paired.name.clone();
    c.paired = Some(paired);
    c.save(&app).map_err(err)?;
    Ok(server)
}

/// Connect to the paired server (starting the local proxy). Returns its address.
#[tauri::command]
async fn connect_paired(state: State<'_, AppState>) -> CmdResult<String> {
    let mut slot = state.paired.lock().await;
    if slot.is_none() {
        let paired = state
            .config
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .paired
            .clone()
            .ok_or("this device isn't paired with a server")?;
        let client = RemoteClient::new(paired).map_err(err)?;
        let proxy = torg_remote::proxy::start_fixed(client.clone())
            .await
            .map_err(err)?;
        *slot = Some(PairedConn { client, proxy });
    }
    let p = slot.as_ref().expect("set above");
    p.client.connect().await.map_err(err)?;
    Ok(p.proxy.url())
}

/// Start (or restart with new options) the server on this computer.
#[tauri::command]
async fn start_host(
    app: AppHandle,
    state: State<'_, AppState>,
    lan: bool,
    allow_commands: bool,
    allow_folders: bool,
) -> CmdResult<LauncherState> {
    {
        *state.paired.lock().await = None;
        let mut host = state.host.lock().await;
        let same = host
            .as_ref()
            .is_some_and(|h| h.same_options(lan, allow_commands, allow_folders));
        if !same {
            if let Some(old) = host.take() {
                old.stop().await;
            }
            *host = Some(
                host::Host::start(&app, lan, allow_commands, allow_folders)
                    .await
                    .map_err(err)?,
            );
        }
    }
    {
        let mut c = state.config.lock().unwrap_or_else(|e| e.into_inner());
        c.mode = Some("host".into());
        c.lan = lan;
        c.allow_commands = allow_commands;
        c.allow_folders = allow_folders;
        c.save(&app).map_err(err)?;
    }
    get_state(app, state).await
}

/// Create the first admin account of the hosted server.
#[tauri::command]
async fn create_admin(
    state: State<'_, AppState>,
    username: String,
    password: String,
) -> CmdResult<()> {
    let host = state.host.lock().await;
    let h = host
        .as_ref()
        .ok_or("the server on this computer isn't running")?;
    h.create_admin(username, password).await
}

/// Check that `url` is a t-org server and remember it.
#[tauri::command]
async fn connect(app: AppHandle, state: State<'_, AppState>, url: String) -> CmdResult<String> {
    let url = normalize_server_url(&url)?;
    let health = format!("{url}/api/health");
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(err)?;
    let resp = client
        .get(&health)
        .send()
        .await
        .map_err(|e| format!("couldn't reach {url}: {e}"))?;
    let ok = resp.status().is_success()
        && resp
            .json::<serde_json::Value>()
            .await
            .ok()
            .is_some_and(|v| v["status"] == "ok");
    if !ok {
        return Err(format!("{url} doesn't look like a t-org server"));
    }
    // Hosting (or a paired connection) stops when switching to another server.
    if let Some(h) = state.host.lock().await.take() {
        h.stop().await;
    }
    *state.paired.lock().await = None;
    let mut c = state.config.lock().unwrap_or_else(|e| e.into_inner());
    c.mode = Some("remote".into());
    c.server_url = Some(url.clone());
    c.save(&app).map_err(err)?;
    Ok(url)
}

fn normalize_server_url(raw: &str) -> CmdResult<String> {
    let raw = raw.trim();
    let with_scheme = if raw.contains("://") {
        raw.to_owned()
    } else {
        format!("http://{raw}")
    };
    let u = Url::parse(&with_scheme).map_err(|e| format!("invalid URL: {e}"))?;
    if !matches!(u.scheme(), "http" | "https") || u.host_str().is_none() {
        return Err("use an http:// or https:// address".into());
    }
    Ok(u.as_str().trim_end_matches('/').to_owned())
}

/// Show the chosen server's web UI in the window.
#[tauri::command]
async fn open_app(app: AppHandle, state: State<'_, AppState>) -> CmdResult<()> {
    let target = {
        let host = state.host.lock().await;
        let paired = state.paired.lock().await;
        let c = state.config.lock().unwrap_or_else(|e| e.into_inner());
        match c.mode.as_deref() {
            Some("host") => host
                .as_ref()
                .map(|h| h.url().to_owned())
                .ok_or("the server on this computer isn't running")?,
            Some("remote") => c.server_url.clone().ok_or("no server chosen")?,
            Some("paired") => paired
                .as_ref()
                .map(|p| p.proxy.url())
                .ok_or("not connected to the paired server")?,
            _ => return Err("choose this computer or a server first".into()),
        }
    };
    show_server(&app, &state, &target)
}

fn show_server(app: &AppHandle, state: &AppState, target: &str) -> CmdResult<()> {
    let url = Url::parse(target).map_err(err)?;
    let origin = origin_of(&url);
    // Server pages may show notifications and switch back to the launcher.
    app.add_capability(
        CapabilityBuilder::new(format!("server-{}", origin.replace([':', '/', '.'], "-")))
            .local(false)
            .remote(format!("{origin}/*"))
            .window(MAIN)
            .permission("allow-switch-server")
            .permission("notification:allow-notify")
            .permission("notification:allow-is-permission-granted")
            .permission("notification:allow-request-permission"),
    )
    .map_err(err)?;
    *state
        .server_origin
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(origin);
    let w = app.get_webview_window(MAIN).ok_or("no window")?;
    w.navigate(url).map_err(err)?;
    Ok(())
}

#[tauri::command]
fn switch_server(app: AppHandle) -> CmdResult<()> {
    let w = app.get_webview_window(MAIN).ok_or("no window")?;
    w.navigate(launcher_url("?switch=1")).map_err(err)
}

#[tauri::command]
fn set_autostart(app: AppHandle, enabled: bool) -> CmdResult<bool> {
    #[cfg(desktop)]
    {
        let a = app.autolaunch();
        if enabled { a.enable() } else { a.disable() }.map_err(err)?;
        a.is_enabled().map_err(err)
    }
    #[cfg(mobile)]
    {
        let _ = (app, enabled);
        Err("not available on phones".into())
    }
}

/// Open a link in the system browser. `T_ORG_DESKTOP_NO_EXTERNAL=1` (tests)
/// only logs it.
fn open_external(app: &AppHandle, url: &str) {
    if std::env::var_os("T_ORG_DESKTOP_NO_EXTERNAL").is_some() {
        tracing::info!(url, "would open in the browser");
        return;
    }
    let _ = app.opener().open_url(url, None::<&str>);
}

fn show_main(app: &AppHandle) {
    #[cfg(mobile)]
    let _ = app;
    #[cfg(desktop)]
    if let Some(w) = app.get_webview_window(MAIN) {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

fn build_window(app: &AppHandle, hidden: bool) -> tauri::Result<WebviewWindow> {
    let handle = app.clone();
    let opener = app.clone();
    WebviewWindowBuilder::new(app, MAIN, WebviewUrl::App("index.html".into()))
        .title("t-org")
        .inner_size(1200.0, 820.0)
        .min_inner_size(380.0, 560.0)
        .visible(!hidden)
        // Stay on the launcher and the chosen server; anything else opens in the browser.
        .on_navigation(move |url| {
            if is_launcher(url) {
                return true;
            }
            let state = handle.state::<AppState>();
            let allowed = state
                .server_origin
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if allowed.as_deref() == Some(origin_of(url).as_str()) {
                return true;
            }
            if matches!(url.scheme(), "http" | "https" | "mailto") {
                open_external(&handle, url.as_str());
            }
            false
        })
        // Pop-ups (links with target=_blank, sign-in windows) go to the browser.
        .on_new_window(move |url, _| {
            if matches!(url.scheme(), "http" | "https" | "mailto") {
                open_external(&opener, url.as_str());
            }
            NewWindowResponse::Deny
        })
        .build()
}

#[cfg(desktop)]
fn build_tray(app: &AppHandle) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", "Open t-org", true, None::<&str>)?;
    let browser = MenuItem::with_id(app, "browser", "Open in browser", true, None::<&str>)?;
    let switch = MenuItem::with_id(app, "switch", "Switch server…", true, None::<&str>)?;
    let autostart = CheckMenuItem::with_id(
        app,
        "autostart",
        "Start at login",
        true,
        app.autolaunch().is_enabled().unwrap_or(false),
        None::<&str>,
    )?;
    let quit = MenuItem::with_id(app, "quit", "Quit t-org", true, None::<&str>)?;
    let menu = Menu::with_items(
        app,
        &[
            &open,
            &browser,
            &switch,
            &PredefinedMenuItem::separator(app)?,
            &autostart,
            &PredefinedMenuItem::separator(app)?,
            &quit,
        ],
    )?;
    let autostart_item = autostart.clone();
    let mut tray = TrayIconBuilder::with_id("main");
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.tooltip("t-org")
        .menu(&menu)
        .on_menu_event(move |app, event| match event.id().as_ref() {
            "open" => show_main(app),
            "browser" => {
                let state = app.state::<AppState>();
                let origin = state
                    .server_origin
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                if let Some(o) = origin {
                    open_external(app, &o);
                }
            }
            "switch" => {
                show_main(app);
                if let Some(w) = app.get_webview_window(MAIN) {
                    let _ = w.navigate(launcher_url("?switch=1"));
                }
            }
            "autostart" => {
                let a = app.autolaunch();
                let on = a.is_enabled().unwrap_or(false);
                let _ = if on { a.disable() } else { a.enable() };
                let _ = autostart_item.set_checked(a.is_enabled().unwrap_or(false));
            }
            "quit" => {
                let app = app.clone();
                tauri::async_runtime::spawn(async move {
                    if let Some(h) = app.state::<AppState>().host.lock().await.take() {
                        h.stop().await;
                    }
                    app.exit(0);
                });
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let tauri::tray::TrayIconEvent::Click {
                button: tauri::tray::MouseButton::Left,
                ..
            } = event
            {
                show_main(tray.app_handle());
            }
        })
        .build(app)?;
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let hidden = cfg!(desktop) && std::env::args().any(|a| a == "--minimized");

    let builder = tauri::Builder::default();
    #[cfg(desktop)]
    let builder = builder
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_main(app)
        }))
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            Some(vec!["--minimized"]),
        ));
    let app = builder
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![
            get_state,
            start_host,
            create_admin,
            connect,
            open_app,
            set_autostart,
            pair_server,
            connect_paired,
            switch_server
        ])
        .setup(move |app| {
            let handle = app.handle().clone();
            app.manage(AppState {
                config: Mutex::new(DesktopConfig::load(&handle)),
                host: tokio::sync::Mutex::new(None),
                paired: tokio::sync::Mutex::new(None),
                server_origin: Mutex::new(None),
            });
            build_window(&handle, hidden)?;
            #[cfg(desktop)]
            build_tray(&handle)?;
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building t-org");

    app.run(|_app, _event| {
        #[cfg(desktop)]
        on_run_event(_app, _event);
    });
}

#[cfg(desktop)]
fn on_run_event(app: &AppHandle, event: RunEvent) {
    match event {
        // Closing the window keeps t-org in the tray (the server and reminders keep running).
        RunEvent::WindowEvent {
            label,
            event: WindowEvent::CloseRequested { api, .. },
            ..
        } if label == MAIN => {
            api.prevent_close();
            if let Some(w) = app.get_webview_window(MAIN) {
                let _ = w.hide();
            }
        }
        RunEvent::ExitRequested {
            api, code: None, ..
        } => {
            // Last window closed without "Quit": stay in the tray.
            api.prevent_exit();
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_urls_are_normalized() {
        assert_eq!(
            normalize_server_url("192.168.1.5:7700").unwrap(),
            "http://192.168.1.5:7700"
        );
        assert_eq!(
            normalize_server_url("https://org.example.com/").unwrap(),
            "https://org.example.com"
        );
        assert!(normalize_server_url("ftp://x").is_err());
        assert!(normalize_server_url("").is_err());
    }

    #[test]
    fn launcher_urls_are_recognized() {
        assert!(is_launcher(&launcher_url("?switch=1")));
        assert!(!is_launcher(&Url::parse("http://127.0.0.1:7700/").unwrap()));
        assert_eq!(
            origin_of(&Url::parse("http://127.0.0.1:7700/#/chat").unwrap()),
            "http://127.0.0.1:7700"
        );
    }
}
