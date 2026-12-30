//! Headless t-org server and local admin CLI.

use std::io::BufRead;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};
use serde::Deserialize;
use torg_core::users::{NewUser, UserPatch};
use torg_core::{AdminCtx, Core, CoreConfig, Role, SecretBox};

const DEFAULT_BIND: &str = "127.0.0.1:7700";

#[derive(Parser)]
#[command(
    name = "t-org-server",
    version,
    about = "t-org organizer/assistant server"
)]
struct Cli {
    /// Config file (TOML). Default: <config dir>/t-org/config.toml if it exists.
    #[arg(long, env = "T_ORG_CONFIG", global = true)]
    config: Option<PathBuf>,
    /// Data directory (database, master key). Default: <data dir>/t-org.
    #[arg(long, env = "T_ORG_DATA_DIR", global = true)]
    data_dir: Option<PathBuf>,
    /// Let admins add stdio MCP servers and shell tools, which run programs on
    /// this machine as the server's user. Off unless given here or in the config file.
    #[arg(long, env = "T_ORG_ALLOW_COMMANDS", global = true)]
    allow_commands: bool,
    /// Let admins point their working folder at any directory on this machine
    /// (the assistant reads and writes files there as the server's user).
    #[arg(long, env = "T_ORG_ALLOW_FOLDERS", global = true)]
    allow_folders: bool,
    /// Enable Google/Microsoft calendar sign-in (work in progress: built
    /// against mocks, not yet verified with the real services).
    #[arg(long, env = "T_ORG_EXPERIMENTAL_OAUTH_SYNC", global = true)]
    experimental_oauth_sync: bool,
    /// Where downloaded models are kept. Default: <data dir>/models.
    #[arg(long, env = "T_ORG_MODELS_DIR", global = true)]
    models_dir: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the server (default).
    Serve(ServeArgs),
    /// Manage user accounts.
    User {
        #[command(subcommand)]
        cmd: UserCmd,
    },
    /// Manage invite codes.
    Invite {
        #[command(subcommand)]
        cmd: InviteCmd,
    },
    /// Manage shared model providers (usable by every user).
    Provider {
        #[command(subcommand)]
        cmd: ProviderCmd,
    },
    /// Server-wide settings.
    Config {
        #[command(subcommand)]
        cmd: ConfigCmd,
    },
    /// Pair a device for remote access: prints a QR code and a link (valid 10
    /// minutes, once). Run at the server, so no confirmation is needed.
    Pair {
        /// The account the device signs in to.
        #[arg(long)]
        user: String,
    },
}

#[derive(Subcommand)]
enum ConfigCmd {
    /// Show server settings.
    Show,
    /// Set the externally reachable URL, e.g. https://org.example.com
    /// (needed for OAuth redirects). Pass "" to clear.
    PublicUrl { url: String },
    /// Configure the Microsoft app registration used for Outlook/Microsoft 365 sync (work in progress).
    Microsoft {
        #[arg(long)]
        client_id: String,
        /// "common" (default), "organizations", "consumers" or a tenant id.
        #[arg(long)]
        tenant: Option<String>,
        /// Read the client secret from stdin (Web app registrations).
        #[arg(long)]
        client_secret_stdin: bool,
    },
    /// Configure the embedding model used for memory. By default a built-in
    /// model (Qwen3-Embedding-0.6B) runs inside the server; it is downloaded
    /// (~640 MB) on first start.
    Embedding {
        /// "builtin" (default), "server" (an OpenAI-compatible /v1/embeddings
        /// endpoint) or "off" (keyword search only).
        #[arg(long, value_parser = ["builtin", "server", "off"])]
        mode: Option<String>,
        /// Embedding server URL, e.g. http://127.0.0.1:8081 (implies --mode server).
        #[arg(long)]
        base_url: Option<String>,
        #[arg(long)]
        model: Option<String>,
        /// Text put before search queries (servers; the built-in model has its own).
        #[arg(long)]
        query_prefix: Option<String>,
        /// Use the query instruction recommended for Qwen3-Embedding models.
        #[arg(long, conflicts_with = "query_prefix")]
        qwen3: bool,
        /// Read an API key for the server from stdin.
        #[arg(long)]
        api_key_stdin: bool,
        /// Built-in model: use a Qwen3-Embedding GGUF already on disk instead of downloading.
        #[arg(long, requires = "tokenizer")]
        gguf: Option<PathBuf>,
        /// Built-in model: the matching tokenizer.json.
        #[arg(long, requires = "gguf")]
        tokenizer: Option<PathBuf>,
    },
    /// Remote access (connect from anywhere through paired devices).
    Remote {
        /// Turn remote access on or off.
        #[arg(long, value_parser = ["on", "off"])]
        state: Option<String>,
        /// New devices need the user's OK on a signed-in device ("on", the default) or not.
        #[arg(long, value_parser = ["on", "off"])]
        confirm: Option<String>,
        /// Relays to find each other through (wss:// addresses, comma-separated; "" = defaults).
        #[arg(long)]
        relays: Option<String>,
        /// Where the web app is published ("" = default).
        #[arg(long)]
        web_app_url: Option<String>,
        /// Name shown to devices when pairing.
        #[arg(long)]
        name: Option<String>,
    },
    /// Configure the Google OAuth client used for Google Calendar sync (work in progress).
    Google {
        #[arg(long)]
        client_id: String,
        /// Read the client secret from stdin.
        #[arg(long)]
        client_secret_stdin: bool,
    },
}

#[derive(Subcommand)]
enum ProviderCmd {
    /// Add a shared OpenAI-compatible provider.
    Add {
        /// Display name, e.g. "Basalt".
        #[arg(long)]
        name: String,
        /// Server URL, e.g. http://localhost:8080 (/v1 is added if no path is given).
        #[arg(long)]
        base_url: String,
        /// Default model id; users who haven't picked a model use this.
        #[arg(long)]
        model: Option<String>,
        /// Read an API key from stdin.
        #[arg(long)]
        api_key_stdin: bool,
        /// The model accepts images (send attached images to it).
        #[arg(long)]
        vision: bool,
    },
    /// List shared providers.
    List,
}

#[derive(Args, Default)]
struct ServeArgs {
    /// Address to listen on, e.g. 0.0.0.0:7700 to accept LAN connections.
    #[arg(long, env = "T_ORG_BIND")]
    bind: Option<String>,
}

#[derive(Subcommand)]
enum UserCmd {
    /// Create a user. Prints a generated password unless --password-stdin is used.
    Add {
        username: String,
        #[arg(long)]
        admin: bool,
        #[arg(long)]
        display_name: Option<String>,
        #[arg(long)]
        password_stdin: bool,
    },
    /// List users.
    List,
    /// Reset a user's password (signs them out everywhere).
    Passwd {
        username: String,
        #[arg(long)]
        password_stdin: bool,
    },
    /// Grant or remove admin rights.
    SetRole {
        username: String,
        #[arg(value_parser = ["admin", "user"])]
        role: String,
    },
    /// Disable a user (signs them out everywhere).
    Disable { username: String },
    /// Re-enable a disabled user.
    Enable { username: String },
    /// Permanently delete a user and all their data.
    Remove { username: String },
}

#[derive(Subcommand)]
enum InviteCmd {
    /// Create a one-time invite code.
    Create {
        #[arg(long)]
        admin: bool,
        /// Hours the invite stays valid (max 720).
        #[arg(long, default_value_t = 168)]
        hours: u32,
        #[arg(long)]
        note: Option<String>,
    },
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct FileConfig {
    bind: Option<String>,
    data_dir: Option<PathBuf>,
    session_ttl_days: Option<u32>,
    invite_ttl_hours: Option<u32>,
    allow_commands: Option<bool>,
    models_dir: Option<PathBuf>,
    experimental_oauth_sync: Option<bool>,
    allow_folders: Option<bool>,
}

fn project_dirs() -> Option<directories::ProjectDirs> {
    directories::ProjectDirs::from("", "", "t-org")
}

fn load_file_config(explicit: Option<&Path>) -> Result<FileConfig> {
    let path = match explicit {
        Some(p) => p.to_path_buf(),
        None => match project_dirs().map(|d| d.config_dir().join("config.toml")) {
            Some(p) if p.exists() => p,
            _ => return Ok(FileConfig::default()),
        },
    };
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))
}

async fn open_core(
    data_dir: &Path,
    file: &FileConfig,
    allow_commands: bool,
    models_dir: Option<PathBuf>,
    oauth_sync: bool,
    allow_folders: bool,
) -> Result<Core> {
    std::fs::create_dir_all(data_dir)
        .with_context(|| format!("creating {}", data_dir.display()))?;
    let secrets = match std::env::var("T_ORG_MASTER_KEY") {
        Ok(k) if !k.trim().is_empty() => SecretBox::from_base64(&k).context("T_ORG_MASTER_KEY")?,
        _ => SecretBox::load_or_create(&data_dir.join("master.key"))?,
    };
    let mut config = CoreConfig {
        allow_commands: allow_commands || file.allow_commands == Some(true),
        models_dir: models_dir.or_else(|| file.models_dir.clone()),
        oauth_sync: oauth_sync || file.experimental_oauth_sync == Some(true),
        allow_folders: allow_folders || file.allow_folders == Some(true),
        ..Default::default()
    };
    if let Some(d) = file.session_ttl_days {
        config.session_ttl = jiff::SignedDuration::from_hours(24 * i64::from(d.max(1)));
    }
    if let Some(h) = file.invite_ttl_hours {
        config.invite_ttl = jiff::SignedDuration::from_hours(h.clamp(1, 720).into());
    }
    Ok(Core::open(data_dir.join("t-org.db"), secrets, config).await?)
}

fn read_password(from_stdin: bool) -> Result<(String, bool)> {
    if from_stdin {
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line)?;
        let pw = line.trim_end_matches(['\r', '\n']).to_owned();
        if pw.is_empty() {
            bail!("no password given on stdin");
        }
        Ok((pw, false))
    } else {
        Ok((torg_core::crypto::generate_password(), true))
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,tower_http=info".into()),
        )
        .init();

    let cli = Cli::parse();
    let file = load_file_config(cli.config.as_deref())?;
    let data_dir = cli
        .data_dir
        .clone()
        .or_else(|| file.data_dir.clone())
        .or_else(|| project_dirs().map(|d| d.data_dir().to_path_buf()))
        .context("could not determine a data directory; pass --data-dir")?;
    let core = open_core(
        &data_dir,
        &file,
        cli.allow_commands,
        cli.models_dir.clone(),
        cli.experimental_oauth_sync,
        cli.allow_folders,
    )
    .await?;

    // No subcommand means `serve`; still honour T_ORG_BIND then.
    let default_serve = || {
        Cmd::Serve(ServeArgs {
            bind: std::env::var("T_ORG_BIND")
                .ok()
                .filter(|b| !b.trim().is_empty()),
        })
    };
    match cli.cmd.unwrap_or_else(default_serve) {
        Cmd::Serve(args) => serve(core, &data_dir, args.bind.or(file.bind)).await,
        Cmd::User { cmd } => user_cmd(&core, cmd).await,
        Cmd::Invite { cmd } => invite_cmd(&core, cmd).await,
        Cmd::Provider { cmd } => provider_cmd(&core, cmd).await,
        Cmd::Config { cmd } => config_cmd(&core, cmd).await,
        Cmd::Pair { user } => pair_cmd(&core, &user).await,
    }
}

async fn pair_cmd(core: &Core, user: &str) -> Result<()> {
    let op = AdminCtx::local_operator();
    let invite = match core.create_pairing_for(&op, user).await {
        Err(torg_core::Error::NotFound) => anyhow::bail!("no active user named {user:?}"),
        r => r?,
    };
    println!("{}", torg_core::remote::qr_terminal(&invite.link)?);
    println!(
        "Scan with the device's camera, or open this link on it:\n\n  {}\n",
        invite.link
    );
    println!(
        "Valid until {} (10 minutes), for one device.",
        invite.expires_at.strftime("%H:%M UTC")
    );
    Ok(())
}

async fn serve(core: Core, data_dir: &Path, bind: Option<String>) -> Result<()> {
    let bind = bind.unwrap_or_else(|| DEFAULT_BIND.to_owned());
    if core.user_count().await? == 0 {
        tracing::warn!(
            "no user accounts yet. Create the first admin with:\n    \
             t-org-server --data-dir {} user add <name> --admin",
            data_dir.display()
        );
    }
    let listener = tokio::net::TcpListener::bind(&bind)
        .await
        .with_context(|| format!("binding {bind}"))?;
    tracing::info!(addr = %listener.local_addr()?, data_dir = %data_dir.display(), "t-org server listening");
    torg_server::serve(core, listener, shutdown_signal()).await?;
    tracing::info!("shut down");
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending().await,
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = term => {} }
}

async fn user_cmd(core: &Core, cmd: UserCmd) -> Result<()> {
    let op = AdminCtx::local_operator();
    let find = |name: String| {
        let op = op.clone();
        async move {
            core.find_user_by_username(&op, &name)
                .await
                .map_err(|e| match e {
                    torg_core::Error::NotFound => anyhow::anyhow!("no user named {name:?}"),
                    e => e.into(),
                })
        }
    };
    match cmd {
        UserCmd::Add {
            username,
            admin,
            display_name,
            password_stdin,
        } => {
            let (password, generated) = read_password(password_stdin)?;
            let role = if admin { Role::Admin } else { Role::User };
            let user = core
                .create_user(
                    &op,
                    NewUser {
                        username,
                        display_name,
                        password: password.clone(),
                        role,
                    },
                )
                .await?;
            println!(
                "created user {:?} (role: {}, id: {})",
                user.username,
                role.as_str(),
                user.id
            );
            if generated {
                println!("password: {password}");
            }
        }
        UserCmd::List => {
            let users = core.list_users(&op).await?;
            println!(
                "{:<24} {:<6} {:<9} DISPLAY NAME",
                "USERNAME", "ROLE", "STATUS"
            );
            for u in users {
                let status = if u.disabled { "disabled" } else { "active" };
                println!(
                    "{:<24} {:<6} {:<9} {}",
                    u.username,
                    u.role.as_str(),
                    status,
                    u.display_name
                );
            }
        }
        UserCmd::Passwd {
            username,
            password_stdin,
        } => {
            let user = find(username).await?;
            let (password, generated) = read_password(password_stdin)?;
            core.update_user(
                &op,
                user.id,
                UserPatch {
                    password: Some(password.clone()),
                    ..Default::default()
                },
            )
            .await?;
            println!(
                "password updated for {:?}; all their sessions were signed out",
                user.username
            );
            if generated {
                println!("password: {password}");
            }
        }
        UserCmd::SetRole { username, role } => {
            let user = find(username).await?;
            let role = if role == "admin" {
                Role::Admin
            } else {
                Role::User
            };
            core.update_user(
                &op,
                user.id,
                UserPatch {
                    role: Some(role),
                    ..Default::default()
                },
            )
            .await?;
            println!("{:?} is now {}", user.username, role.as_str());
        }
        UserCmd::Disable { username } => {
            let user = find(username).await?;
            core.update_user(
                &op,
                user.id,
                UserPatch {
                    disabled: Some(true),
                    ..Default::default()
                },
            )
            .await?;
            println!("disabled {:?}", user.username);
        }
        UserCmd::Enable { username } => {
            let user = find(username).await?;
            core.update_user(
                &op,
                user.id,
                UserPatch {
                    disabled: Some(false),
                    ..Default::default()
                },
            )
            .await?;
            println!("enabled {:?}", user.username);
        }
        UserCmd::Remove { username } => {
            let user = find(username).await?;
            core.delete_user(&op, user.id).await?;
            println!("removed {:?}", user.username);
        }
    }
    Ok(())
}

async fn invite_cmd(core: &Core, cmd: InviteCmd) -> Result<()> {
    let op = AdminCtx::local_operator();
    match cmd {
        InviteCmd::Create { admin, hours, note } => {
            let (code, invite) = core
                .create_invite(
                    &op,
                    torg_core::invites::NewInvite {
                        role: Some(if admin { Role::Admin } else { Role::User }),
                        note,
                        valid_hours: Some(hours),
                    },
                )
                .await?;
            println!(
                "invite code ({} role, expires {}):",
                invite.role.as_str(),
                invite.expires_at
            );
            println!("{code}");
        }
    }
    Ok(())
}

async fn provider_cmd(core: &Core, cmd: ProviderCmd) -> Result<()> {
    let op = AdminCtx::local_operator();
    match cmd {
        ProviderCmd::Add {
            name,
            base_url,
            model,
            api_key_stdin,
            vision,
        } => {
            let api_key = if api_key_stdin {
                Some(read_password(true)?.0)
            } else {
                None
            };
            let check_key = api_key.clone();
            let p = core
                .create_shared_provider(
                    &op,
                    torg_core::profiles::NewProvider {
                        name,
                        kind: Default::default(),
                        base_url,
                        api_key,
                        default_model: model,
                        vision,
                        shared: true,
                    },
                )
                .await?;
            println!(
                "added shared provider {:?} ({}) -> {}",
                p.name, p.id, p.base_url
            );
            use torg_core::providers::ChatProvider;
            let client = torg_core::providers::OpenAiCompat::new(&p.base_url, check_key)?;
            match client.list_models().await {
                Ok(models) => {
                    let ids: Vec<_> = models.iter().map(|m| m.id.as_str()).collect();
                    println!("reachable; models: {}", ids.join(", "));
                    if let Some(m) = &p.default_model
                        && !ids.contains(&m.as_str())
                    {
                        println!("warning: default model {m:?} is not in that list");
                    }
                }
                Err(e) => println!("warning: could not list models ({e}); check the URL"),
            }
        }
        ProviderCmd::List => {
            println!("{:<20} {:<36} {:<24} URL", "NAME", "ID", "DEFAULT MODEL");
            for p in core.list_shared_providers(&op).await? {
                println!(
                    "{:<20} {:<36} {:<24} {}",
                    p.name,
                    p.id,
                    p.default_model.as_deref().unwrap_or("-"),
                    p.base_url
                );
            }
        }
    }
    Ok(())
}

const QWEN3_QUERY_PREFIX: &str = "Instruct: Given a question from the user, retrieve their notes, calendar entries and past conversations that help answer it\nQuery: ";

async fn config_cmd(core: &Core, cmd: ConfigCmd) -> Result<()> {
    use torg_core::server_settings::{GoogleOAuthInput, ServerSettings};
    let op = AdminCtx::local_operator();
    match cmd {
        ConfigCmd::Show => {
            let s = core.server_settings(&op).await?;
            let g = core.google_oauth_settings(&op).await?;
            println!(
                "public_url:          {}",
                s.public_url.as_deref().unwrap_or("(not set)")
            );
            println!(
                "google client_id:    {}",
                g.client_id.as_deref().unwrap_or("(not set)")
            );
            println!("google secret set:   {}", g.has_client_secret);
            println!(
                "google redirect_uri: {}",
                g.redirect_uri.as_deref().unwrap_or("(needs public_url)")
            );
            let ms = core.microsoft_oauth_settings(&op).await?;
            println!(
                "microsoft client_id: {}",
                ms.client_id.as_deref().unwrap_or("(not set)")
            );
            println!("microsoft tenant:    {}", ms.tenant);
            println!("microsoft secret:    {}", ms.has_client_secret);
            let e = core.embedding_settings(&op).await?;
            println!("embedding mode:      {}", e.mode);
            println!(
                "embedding url:       {}",
                e.base_url.as_deref().unwrap_or("(not set)")
            );
            println!(
                "embedding model:     {}",
                e.model.as_deref().unwrap_or("(server default)")
            );
            let st = core.memory_status(&op).await?;
            println!(
                "memory index:        {} chunks, {} embedded",
                st.chunks, st.embedded
            );
            let r = core.remote_settings(&op).await?;
            println!(
                "remote access:       {}",
                if r.enabled { "on" } else { "off" }
            );
            println!("remote confirm:      {}", r.confirm_pairing);
            println!("remote relays:       {}", r.relays.join(", "));
            println!("remote web app:      {}", r.web_app_url);
            println!("remote server key:   {}", r.server_key);
        }
        ConfigCmd::Remote {
            state,
            confirm,
            relays,
            web_app_url,
            name,
        } => {
            let r = core
                .set_remote_settings(
                    &op,
                    torg_core::remote::RemoteSettingsInput {
                        enabled: state.map(|s| s == "on"),
                        confirm_pairing: confirm.map(|s| s == "on"),
                        relays: relays.map(|r| r.split(',').map(|x| x.trim().to_owned()).collect()),
                        web_app_url,
                        name,
                        ..Default::default()
                    },
                )
                .await?;
            println!(
                "remote access {} (confirmation {}), relays: {}",
                if r.enabled { "on" } else { "off" },
                if r.confirm_pairing { "on" } else { "off" },
                r.relays.join(", ")
            );
        }
        ConfigCmd::Embedding {
            mode,
            base_url,
            model,
            query_prefix,
            qwen3,
            api_key_stdin,
            gguf,
            tokenizer,
        } => {
            let api_key = if api_key_stdin {
                Some(read_password(true)?.0)
            } else {
                None
            };
            let query_prefix = if qwen3 {
                Some(QWEN3_QUERY_PREFIX.to_owned())
            } else {
                query_prefix
            };
            let mode = mode.or_else(|| base_url.as_ref().map(|_| "server".to_owned()));
            let path = |p: Option<PathBuf>| -> Result<Option<String>> {
                p.map(|p| {
                    Ok(std::fs::canonicalize(&p)
                        .with_context(|| p.display().to_string())?
                        .display()
                        .to_string())
                })
                .transpose()
            };
            let s = core
                .set_embedding_settings(
                    &op,
                    torg_core::memory::EmbeddingInput {
                        mode,
                        base_url,
                        model,
                        api_key,
                        query_prefix,
                        recall_threshold: None,
                        gguf_path: path(gguf)?,
                        tokenizer_path: path(tokenizer)?,
                    },
                )
                .await?;
            match s.mode.as_str() {
                "off" => println!("embeddings turned off (memory search uses keywords only)"),
                "server" => {
                    let dims = core.test_embedding(&op).await?;
                    println!(
                        "embedding server {} answers ({dims} dimensions)",
                        s.base_url.as_deref().unwrap_or("")
                    );
                }
                _ => match s.builtin_download.state {
                    "ready" => println!("built-in model {} ready", s.builtin_name),
                    _ => println!(
                        "built-in model {}: downloads to {} when the server starts",
                        s.builtin_name,
                        core.models_dir().display()
                    ),
                },
            }
        }
        ConfigCmd::PublicUrl { url } => {
            let s = core
                .set_server_settings(
                    &op,
                    ServerSettings {
                        public_url: Some(url),
                    },
                )
                .await?;
            println!(
                "public_url: {}",
                s.public_url.as_deref().unwrap_or("(cleared)")
            );
        }
        ConfigCmd::Microsoft {
            client_id,
            tenant,
            client_secret_stdin,
        } => {
            if !core.config().oauth_sync {
                eprintln!(
                    "note: Google/Microsoft sync is a work in progress and turned off; \
                     settings are saved but users can't connect until the server runs with --experimental-oauth-sync"
                );
            }
            use torg_core::server_settings::MicrosoftOAuthInput;
            let secret = if client_secret_stdin {
                Some(read_password(true)?.0)
            } else {
                None
            };
            let ms = core
                .set_microsoft_oauth_settings(
                    &op,
                    MicrosoftOAuthInput {
                        client_id: Some(client_id),
                        client_secret: secret,
                        tenant,
                        ..Default::default()
                    },
                )
                .await?;
            println!(
                "Microsoft app configured (tenant {}, secret set: {}).",
                ms.tenant, ms.has_client_secret
            );
            match ms.redirect_uri {
                Some(r) => {
                    println!("Add this redirect URI to the app registration (Web platform): {r}")
                }
                None => println!(
                    "Set a public URL (config public-url) to use browser sign-in; the desktop app can sign in without one."
                ),
            }
        }
        ConfigCmd::Google {
            client_id,
            client_secret_stdin,
        } => {
            if !core.config().oauth_sync {
                eprintln!(
                    "note: Google/Microsoft sync is a work in progress and turned off; \
                     settings are saved but users can't connect until the server runs with --experimental-oauth-sync"
                );
            }
            let secret = if client_secret_stdin {
                Some(read_password(true)?.0)
            } else {
                None
            };
            let g = core
                .set_google_oauth_settings(
                    &op,
                    GoogleOAuthInput {
                        client_id: Some(client_id),
                        client_secret: secret,
                        ..Default::default()
                    },
                )
                .await?;
            println!(
                "Google OAuth client configured (secret set: {}).",
                g.has_client_secret
            );
            match g.redirect_uri {
                Some(r) => println!("Register this redirect URI with Google: {r}"),
                None => println!(
                    "Set a public URL (config public-url) to use browser sign-in; the desktop app can sign in without one."
                ),
            }
        }
    }
    Ok(())
}
