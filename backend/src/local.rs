//! Local mode: Fiscenvo on a person's own computer (docs/OPERATIONS.md "Local mode"). Started with no
//! `DATABASE_URL` (a double click), it keeps its data in the user's app-data folder, runs its own PostgreSQL
//! (feature `desktop`), makes the instance keys on first run and listens on 127.0.0.1. The install's first
//! account chooses who else may open it, always over https: other devices on the network with the install's
//! own certificate authority (`lan`), or the internet through the owner's https proxy or tunnel.

pub mod lan;

use std::ffi::OsStr;
use std::io::{self, Write};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::auth::{Auth, ReqMeta, confirm_password};
use crate::config::Config;
use crate::error::{AppError, AppResult};
use crate::validate::Input;
use crate::{AppState, audit, crypto};

/// Ports, the database password and the instance keys. Only the user can read it: 0600 in a 0700 folder on
/// Unix, the user's own profile folder on Windows.
pub const CONFIG_FILE: &str = "config.json";
/// Web and database ports are picked here, below every OS's ephemeral range, so outgoing connections never
/// take them between runs.
const PORTS: std::ops::Range<u16> = 20_000..30_000;

/// Notified by `PUT /api/local/access`: the program serves again with the new setting.
pub static RESTART: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// Local mode runs when `DATABASE_URL` is not set at all; a server always sets it.
pub fn wanted(database_url: Option<&OsStr>) -> bool {
    database_url.is_none()
}

/// The app-data folder: `~/Library/Application Support/Fiscenvo` (macOS), `%APPDATA%\Fiscenvo` (Windows),
/// `$XDG_DATA_HOME/fiscenvo` or `~/.local/share/fiscenvo` (Linux and others). `os` is `std::env::consts::OS`.
pub fn data_dir_for(os: &str, var: impl Fn(&str) -> Option<PathBuf>) -> Option<PathBuf> {
    let var = |name: &str| var(name).filter(|p| !p.as_os_str().is_empty());
    match os {
        "macos" => Some(var("HOME")?.join("Library").join("Application Support").join("Fiscenvo")),
        "windows" => Some(var("APPDATA")?.join("Fiscenvo")),
        // The XDG spec ignores a relative XDG_DATA_HOME.
        _ => match var("XDG_DATA_HOME").filter(|p| p.is_absolute()) {
            Some(xdg) => Some(xdg.join("fiscenvo")),
            None => Some(var("HOME")?.join(".local").join("share").join("fiscenvo")),
        },
    }
}

pub fn data_dir() -> Option<PathBuf> {
    data_dir_for(std::env::consts::OS, |name| std::env::var_os(name).map(PathBuf::from))
}

/// Writes a file whole (a temporary file of its own renamed over it), readable by the user only.
pub fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.tmp", crypto::hex(&crypto::random_bytes::<8>())));
    let write = || {
        let mut open = std::fs::OpenOptions::new();
        open.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
        let mut file = open.open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, path)
    };
    let done = write();
    if done.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    done
}

/// Creates the folder (and its parents) and makes it private to the user on Unix.
pub fn create_private_dir(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// The data folder's copy of the last one-time code shown in the window (`show_code`).
pub const CODE_FILE: &str = "sign-in-code.txt";

/// Shows a one-time code where only someone at this computer sees it, in place of the email a server sends: in
/// Fiscenvo's own window, and in the data folder for a window that is hidden. It never goes over the network, so a
/// tunnel to this computer (which a request alone cannot tell from a local browser) does not get it.
pub fn show_code(dir: &Path, email: &str, purpose: &str, code: &str) {
    let step = if purpose == "recover" { "account recovery" } else { "adding a sign-in step" };
    let text = format!(
        "Fiscenvo code for {email} ({step}): {code}\nValid for 10 minutes. Type it only into Fiscenvo on this computer.\n"
    );
    eprintln!("\n{text}");
    if let Err(e) = write_private(&dir.join(CODE_FILE), text.as_bytes()) {
        tracing::warn!("local mode: cannot write {CODE_FILE}: {e}");
    }
}

/// The saved port while it is free, otherwise a free one from `PORTS` (`None` after 100 busy tries).
pub fn choose_port(saved: Option<u16>, free: impl Fn(u16) -> bool, mut random: impl FnMut() -> u16) -> Option<u16> {
    saved
        .filter(|&p| free(p))
        .or_else(|| (0..100).map(|_| PORTS.start + random() % PORTS.len() as u16).find(|&p| free(p)))
}

pub fn port_free(port: u16) -> bool {
    std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok()
}

pub fn random_port() -> u16 {
    u16::from_le_bytes(crypto::random_bytes())
}

/// Who may open this install.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Access {
    /// This computer only, at http://localhost.
    #[default]
    Local,
    /// Other devices on the owner's network, at https://<name>.local with the install's own CA.
    Network,
    /// Anyone on the internet who has an account, at the owner's domain, through an https proxy or tunnel
    /// that the owner runs on this computer.
    Internet,
}

/// The contents of `config.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LocalConfig {
    /// The web port, kept for the install: browsers keep the device key per origin.
    pub port: u16,
    pub db_port: u16,
    pub db_password: String,
    pub messenger_key: String,
    pub webhook_key: String,
    pub agent_key: String,
    pub plugin_key: String,
    #[serde(default)]
    pub access: Access,
    /// The https address of the owner's proxy or tunnel (internet access).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_url: Option<String>,
}

/// A 64-hex-character key (as `openssl rand -hex 32` makes for a server).
fn key(hex: &str) -> Option<Zeroizing<[u8; 32]>> {
    let bytes = Zeroizing::new(data_encoding::HEXLOWER_PERMISSIVE.decode(hex.as_bytes()).ok()?);
    if bytes.len() != 32 {
        return None;
    }
    let mut key = Zeroizing::new([0u8; 32]);
    key.copy_from_slice(&bytes);
    Some(key)
}

impl LocalConfig {
    /// A new install: a random database password and random instance keys.
    pub fn generate(port: u16, db_port: u16) -> Self {
        let random = || crypto::hex(&crypto::random_bytes::<32>());
        Self {
            port,
            db_port,
            db_password: random(),
            messenger_key: random(),
            webhook_key: random(),
            agent_key: random(),
            plugin_key: random(),
            access: Access::Local,
            public_url: None,
        }
    }

    /// `None` on first run. A damaged file is an error, never replaced: new keys would lock the database
    /// and revoke every grant.
    pub fn load(dir: &Path) -> io::Result<Option<Self>> {
        let text = match std::fs::read_to_string(dir.join(CONFIG_FILE)) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let bad = |what: String| io::Error::new(io::ErrorKind::InvalidData, format!("{CONFIG_FILE}: {what}"));
        let cfg: Self = serde_json::from_str(&text).map_err(|e| bad(e.to_string()))?;
        let keys = [&cfg.db_password, &cfg.messenger_key, &cfg.webhook_key, &cfg.agent_key, &cfg.plugin_key];
        if keys.iter().any(|k| key(k).is_none()) {
            return Err(bad("a password or key is not 64 hex characters".into()));
        }
        Ok(Some(cfg))
    }

    pub fn save(&self, dir: &Path) -> io::Result<()> {
        write_private(&dir.join(CONFIG_FILE), serde_json::to_string_pretty(self).map_err(io::Error::other)?.as_bytes())
    }

    pub fn local_url(&self) -> String {
        format!("http://localhost:{}", self.port)
    }

    /// The address people open. Network access without a usable name (`lan`), or a hand-edited address that
    /// is not https, falls back to this computer only.
    pub fn url(&self, lan: Option<&lan::Lan>) -> String {
        let url = match self.access {
            Access::Local => None,
            Access::Network => lan.map(|l| l.url(self.port)),
            Access::Internet => self.public_url.as_deref().and_then(|u| check_public_url(u).ok()),
        };
        url.unwrap_or_else(|| self.local_url())
    }

    /// Local mode's part of the configuration: the address, the listening address, the proxy trust and the
    /// instance keys. `lan` is set when the network certificate is ready.
    pub fn apply(&self, cfg: &mut Config, dir: &Path, lan: Option<&lan::Lan>) {
        cfg.local = Some(dir.to_path_buf());
        cfg.public_url = self.url(lan);
        let network = self.access == Access::Network && cfg.public_url.starts_with("https://");
        // Loopback unless open to the network: the internet comes in through the owner's proxy or tunnel here.
        let ip = if network { Ipv4Addr::UNSPECIFIED } else { Ipv4Addr::LOCALHOST };
        cfg.bind = SocketAddr::from((ip, self.port));
        // Behind the proxy the client address is its last X-Forwarded-For hop, as on a server.
        cfg.trust_proxy = self.access == Access::Internet && cfg.public_url.starts_with("https://");
        cfg.messengers.key = key(&self.messenger_key);
        cfg.webhooks.key = key(&self.webhook_key);
        cfg.agent.key = key(&self.agent_key);
        cfg.plugins.key = key(&self.plugin_key);
    }

    pub fn database_url(&self) -> String {
        format!("postgres://postgres:{}@127.0.0.1:{}/fiscenvo", self.db_password, self.db_port)
    }
}

/// An address beyond this computer: https and a domain name (a passkey belongs to a domain; an IP address
/// or localhost cannot be one), with no path. Returns its origin; the error is a field error code.
pub fn check_public_url(url: &str) -> Result<String, &'static str> {
    let u = url::Url::parse(url.trim()).map_err(|_| "invalid_url")?;
    if u.scheme() != "https" {
        return Err("https_required");
    }
    match u.host() {
        Some(url::Host::Domain(d)) if d.contains('.') && !d.ends_with(".localhost") => {}
        _ => return Err("domain_required"),
    }
    if u.path() != "/" || u.query().is_some() || u.fragment().is_some() || !u.username().is_empty() {
        return Err("invalid_url");
    }
    Ok(u.origin().ascii_serialization())
}

// ---------------------------------------------------------------------------
// API: who may open this install (local mode only; on a server `/api/local` says there is no first run)
// ---------------------------------------------------------------------------

pub fn public_routes() -> Router<AppState> {
    Router::new().route("/api/local", get(first_run))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/local/access", get(get_access).put(set_access))
        .route("/api/local/ca.crt", get(ca_download))
}

fn local_dir(st: &AppState) -> AppResult<&Path> {
    st.cfg.local.as_deref().ok_or_else(AppError::not_found)
}

/// The welcome screen shows before the first account exists.
async fn first_run(State(st): State<AppState>) -> AppResult<Json<Value>> {
    if st.cfg.local.is_none() {
        // A server has no welcome screen; answering keeps the browser console clean on every visit to `/`.
        return Ok(Json(json!({ "first_run": false })));
    }
    let none: bool = sqlx::query_scalar("SELECT NOT EXISTS (SELECT 1 FROM users)").fetch_one(&st.db).await?;
    Ok(Json(json!({ "first_run": none })))
}

/// The install's first account decides who may open it: it is the person who installed it.
async fn first_owner(st: &AppState, user: Uuid) -> AppResult<bool> {
    let first: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM users ORDER BY created_at, id LIMIT 1").fetch_optional(&st.db).await?;
    Ok(first == Some(user))
}

async fn has_totp(st: &AppState, user: Uuid) -> AppResult<bool> {
    Ok(sqlx::query_scalar("SELECT totp_enc IS NOT NULL FROM users WHERE id = $1").bind(user).fetch_one(&st.db).await?)
}

fn load(dir: &Path) -> AppResult<LocalConfig> {
    LocalConfig::load(dir)
        .map_err(|e| AppError::internal(e.to_string()))?
        .ok_or_else(|| AppError::internal(format!("{CONFIG_FILE} is missing")))
}

/// The CA for other devices on the network (made on first use). Runs file work: call it off the runtime.
async fn network_ca(dir: &Path, lan: &lan::Lan) -> AppResult<Vec<u8>> {
    let (dir, host) = (dir.to_path_buf(), lan.host.clone());
    tokio::task::spawn_blocking(move || lan::ca_cert(&dir, &host))
        .await
        .map_err(|e| AppError::internal(e.to_string()))?
        .map_err(|e| AppError::internal(format!("certificate authority: {e}")))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct AccessQuery {
    /// The owner looks at the network option: make the CA if needed and show how devices get in.
    network: bool,
}

async fn get_access(State(st): State<AppState>, auth: Auth, Query(q): Query<AccessQuery>) -> AppResult<Json<Value>> {
    let dir = local_dir(&st)?;
    let local = load(dir)?;
    let owner = first_owner(&st, auth.user_id).await?;
    // How other devices on the network get in: to the owner who asks (before switching), to everyone after.
    let mut network = Value::Null;
    if let Some(lan) = lan::Lan::detect().filter(|_| (owner && q.network) || local.access == Access::Network) {
        let ca = network_ca(dir, &lan).await?;
        let page = lan.page_url(local.port);
        let qr = qrcode::QrCode::new(page.as_bytes())
            .map_err(|e| AppError::internal(format!("qr: {e}")))?
            .render::<qrcode::render::svg::Color>()
            .min_dimensions(160, 160)
            .build();
        network = json!({
            "url": lan.url(local.port),
            "ip_url": lan.ip_url(local.port),
            "page": page,
            "page_qr_svg": qr,
            "fingerprint": lan::fingerprint(&ca),
        });
    }
    Ok(Json(json!({
        "access": local.access,
        "public_url": local.public_url,
        "url": st.cfg.public_url,
        "local_url": local.local_url(),
        "can_change": owner,
        "totp": has_totp(&st, auth.user_id).await?,
        // For the backup reminder; the path names the user's account, so only its owner sees it.
        "data_dir": owner.then(|| dir.display().to_string()),
        "network": network,
    })))
}

/// The CA certificate, to install on this computer or hand to another device (it is public once the install
/// is open to the network; before that only the owner makes it, as `get_access` does).
async fn ca_download(State(st): State<AppState>, auth: Auth) -> AppResult<axum::response::Response> {
    let dir = local_dir(&st)?;
    if load(dir)?.access != Access::Network && !first_owner(&st, auth.user_id).await? {
        return Err(AppError::forbidden());
    }
    let lan = lan::Lan::detect().ok_or_else(AppError::not_found)?;
    let der = network_ca(dir, &lan).await?;
    let headers = [
        (axum::http::header::CONTENT_TYPE, "application/x-x509-ca-cert"),
        (axum::http::header::CONTENT_DISPOSITION, "attachment; filename=\"fiscenvo-ca.crt\""),
    ];
    Ok(axum::response::IntoResponse::into_response((headers, der)))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct AccessIn {
    access: Access,
    public_url: String,
    password: String,
}

async fn set_access(
    State(st): State<AppState>,
    auth: Auth,
    meta: ReqMeta,
    Input(req): Input<AccessIn>,
) -> AppResult<Json<Value>> {
    let dir = local_dir(&st)?;
    if !first_owner(&st, auth.user_id).await? {
        return Err(AppError::forbidden());
    }
    let mut local = load(dir)?;
    let lan = lan::Lan::detect();
    local.public_url = match req.access {
        Access::Local => local.public_url,
        Access::Network if lan.is_none() => return Err(AppError::field("access", "no_network_name")),
        Access::Network => local.public_url,
        Access::Internet => {
            Some(check_public_url(&req.public_url).map_err(|code| AppError::field("public_url", code))?)
        }
    };
    local.access = req.access;
    let url = local.url(lan.as_ref());
    // A passkey works only at the address it was made for: the authenticator app lets the owner sign in at
    // the new one.
    if url != st.cfg.public_url && !has_totp(&st, auth.user_id).await? {
        return Err(AppError::new(
            StatusCode::CONFLICT,
            "totp_first",
            "Turn on the authenticator app first: passkeys work only at the address they were made for",
        ));
    }
    confirm_password(&st, auth.user_id, &req.password).await?;
    local.save(dir).map_err(|e| AppError::internal(format!("cannot save {CONFIG_FILE}: {e}")))?;
    audit(&st.db, None, Some(auth.user_id), "install.access_changed", json!({ "access": local.access }), &meta.ip)
        .await;
    // Serve again once this answer is out.
    tokio::spawn(async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        RESTART.notify_one();
    });
    Ok(Json(json!({ "url": url })))
}

/// Ctrl+C, SIGTERM (`docker stop`, systemd), or the terminal window closed, or the user logging out or the computer
/// shutting down.
pub async fn stop_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate()).expect("SIGTERM handler");
        // Started with `nohup`, the terminal may close: a handler would undo that.
        let mut hup = (!hangup_ignored()).then(|| signal(SignalKind::hangup()).expect("SIGHUP handler"));
        let hangup = async {
            match &mut hup {
                Some(hup) => hup.recv().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
            _ = hangup => {}
        }
    }
    #[cfg(windows)]
    {
        use tokio::signal::windows::{ctrl_close, ctrl_logoff, ctrl_shutdown};
        let mut close = ctrl_close().expect("console close handler");
        let mut logoff = ctrl_logoff().expect("logoff handler");
        let mut shutdown = ctrl_shutdown().expect("shutdown handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = close.recv() => {}
            _ = logoff.recv() => {}
            _ = shutdown.recv() => {}
        }
    }
}

#[cfg(unix)]
fn hangup_ignored() -> bool {
    let mut now = std::mem::MaybeUninit::<libc::sigaction>::uninit();
    // SAFETY: without a new action `sigaction` only writes the current one to `now`.
    unsafe {
        libc::sigaction(libc::SIGHUP, std::ptr::null(), now.as_mut_ptr()) == 0
            && now.assume_init().sa_sigaction == libc::SIG_IGN
    }
}

// ---------------------------------------------------------------------------
// The install: data folder, single instance, PostgreSQL, web app (feature `desktop`)
// ---------------------------------------------------------------------------

#[cfg(feature = "desktop")]
pub use desktop::*;

#[cfg(feature = "desktop")]
mod desktop {
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use postgresql_embedded::{BOOTSTRAP_SUPERUSER, PostgreSQL, Settings};
    use sha2::{Digest, Sha256};

    use std::net::{Ipv4Addr, SocketAddr};
    use std::sync::Arc;

    use super::lan::{self, Lan};
    use super::{Access, LocalConfig, choose_port, create_private_dir, data_dir, port_free, random_port};
    use crate::config::Config;

    /// The web app (`web/build`), built before the program.
    #[derive(rust_embed::Embed)]
    #[folder = "../web/build"]
    struct Web;

    /// Unpacks the web app into `dir/web-<content hash>` once per build and returns that folder. Another
    /// process unpacking the same build at the same moment is harmless: the first complete copy wins.
    pub fn unpack_web(dir: &Path) -> std::io::Result<PathBuf> {
        let mut hash = Sha256::new();
        for name in Web::iter() {
            hash.update(name.as_bytes());
            hash.update(Web::get(&name).expect("listed").metadata.sha256_hash());
        }
        let web = dir.join(format!("web-{}", &crate::crypto::hex(&hash.finalize())[..16]));
        if web.join("index.html").is_file() {
            return Ok(web);
        }
        let tmp = dir.join(format!("unpacking-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        for name in Web::iter() {
            let path = name.split('/').fold(tmp.clone(), |p, part| p.join(part));
            std::fs::create_dir_all(path.parent().expect("inside tmp"))?;
            std::fs::write(path, Web::get(&name).expect("listed").data)?;
        }
        if let Err(e) = std::fs::rename(&tmp, &web) {
            let _ = std::fs::remove_dir_all(&tmp);
            // Unless another process just unpacked the same build there, nothing would be served.
            if !web.join("index.html").is_file() {
                return Err(e);
            }
        }
        Ok(web)
    }

    /// The program's own web app, unless `WEB_DIR` points at another build. On a server it goes into the
    /// data folder of the user that runs it.
    pub fn use_embedded_web(cfg: &mut Config, dir: &Path) {
        if std::env::var_os("WEB_DIR").is_some() {
            return;
        }
        match create_private_dir(dir).and_then(|()| unpack_web(dir)) {
            Ok(web) => cfg.web_dir = web,
            Err(e) => tracing::warn!("cannot unpack the web app into {}: {e}", dir.display()),
        }
    }

    /// What one run serves (`Install::config`).
    pub struct Run {
        pub cfg: Config,
        pub tls: Option<Arc<tokio_rustls::rustls::ServerConfig>>,
        /// The plain http page where other devices get the CA, and its address.
        pub ca_page: Option<(SocketAddr, axum::Router)>,
    }

    pub enum Opened {
        Ready(Box<Install>),
        /// Another run holds this data folder; this is its address.
        Running(String),
    }

    pub struct Install {
        pub dir: PathBuf,
        pub config: LocalConfig,
        web: Option<PathBuf>,
        pg: Option<PostgreSQL>,
        /// Held until the program ends: one run per data folder.
        _lock: std::fs::File,
    }

    impl Install {
        /// The data folder, locked for this run, with its settings (made on first run) and the web app.
        pub fn open() -> Result<Opened, String> {
            let dir = data_dir().ok_or("cannot find the user's home folder (HOME, or APPDATA on Windows)")?;
            create_private_dir(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
            let lock = std::fs::File::options()
                .create(true)
                .truncate(false)
                .write(true)
                .open(dir.join("fiscenvo.lock"))
                .map_err(|e| format!("cannot open the lock file in {}: {e}", dir.display()))?;
            // `desktop` builds need a newer Rust than the server anyway (postgresql_embedded: 1.94).
            #[allow(clippy::incompatible_msrv)]
            let locked = lock.try_lock();
            match locked {
                Ok(()) => {}
                Err(std::fs::TryLockError::WouldBlock) => {
                    let config = LocalConfig::load(&dir).ok().flatten();
                    let url = config.map(|c| c.url(Lan::detect().as_ref())).unwrap_or_default();
                    return Ok(Opened::Running(url));
                }
                Err(std::fs::TryLockError::Error(e)) => return Err(format!("cannot lock {}: {e}", dir.display())),
            }
            let bad = |e: std::io::Error| format!("{}: {e}", dir.display());
            let mut config = match LocalConfig::load(&dir).map_err(bad)? {
                Some(config) => config,
                // Without the file the database password is gone too: never start over on top of the data.
                None if dir.join("pgdata").exists() => {
                    return Err(format!(
                        "{} is missing in {} but the database is there: restore it from your backup",
                        super::CONFIG_FILE,
                        dir.display()
                    ));
                }
                None => {
                    let port = choose_port(None, port_free, random_port).ok_or("no free port")?;
                    let db_port =
                        choose_port(None, |p| p != port && port_free(p), random_port).ok_or("no free port")?;
                    let config = LocalConfig::generate(port, db_port);
                    config.save(&dir).map_err(bad)?;
                    tracing::info!("local mode: first run, new install in {}", dir.display());
                    config
                }
            };
            let port = choose_port(Some(config.port), port_free, random_port).ok_or("no free port")?;
            if port != config.port {
                tracing::warn!("local mode: port {} is taken by another program, using {port}", config.port);
                config.port = port;
                config.save(&dir).map_err(bad)?;
            }
            let web = match std::env::var_os("WEB_DIR") {
                Some(_) => None,
                None => {
                    let web = unpack_web(&dir).map_err(bad)?;
                    // Builds of other versions (this run holds the folder, so none is in use).
                    for old in std::fs::read_dir(&dir).map_err(bad)?.flatten() {
                        let name = old.file_name();
                        let name = name.to_string_lossy();
                        let stale = name.starts_with("web-") || name.starts_with("unpacking-");
                        if stale && old.path() != web {
                            let _ = std::fs::remove_dir_all(old.path());
                        }
                    }
                    Some(web)
                }
            };
            Ok(Opened::Ready(Box::new(Install { dir, config, web, pg: None, _lock: lock })))
        }

        /// Unpacks PostgreSQL and creates the database on first run, starts it and returns its URL.
        pub async fn start_database(&mut self) -> Result<String, String> {
            let defaults = Settings::new();
            // `Settings::new` makes two empty temporary folders that this install does not use.
            let _ = std::fs::remove_dir(&defaults.data_dir);
            if let Some(dir) = defaults.password_file.parent() {
                let _ = std::fs::remove_dir(dir);
            }
            let settings = Settings {
                installation_dir: self.dir.join("postgresql"),
                password_file: self.dir.join("pgpass"),
                data_dir: self.dir.join("pgdata"),
                host: "127.0.0.1".into(),
                port: self.config.db_port,
                username: BOOTSTRAP_SUPERUSER.into(),
                password: self.config.db_password.clone(),
                // Never delete the data folder when this value is dropped.
                temporary: false,
                timeout: Some(Duration::from_secs(300)),
                // postgresql_embedded starts PostgreSQL with -F (no fsync); the books must survive a power cut.
                // TCP on loopback only, and no Unix socket in the shared /tmp.
                configuration: [("fsync", "on"), ("listen_addresses", "127.0.0.1"), ("unix_socket_directories", "")]
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .into(),
                ..defaults
            };
            if !settings.data_dir.exists() {
                tracing::info!("local mode: setting up the database (first run, up to a minute)");
            }
            let mut pg = PostgreSQL::new(settings);
            pg.setup().await.map_err(|e| e.to_string())?;
            let _ = std::fs::remove_file(self.dir.join("pgpass"));
            // The PostgreSQL of an older release (another minor version) is no longer used.
            for old in std::fs::read_dir(self.dir.join("postgresql")).into_iter().flatten().flatten() {
                let version = old.file_name().to_string_lossy().starts_with(|c: char| c.is_ascii_digit());
                if version && old.path() != pg.settings().installation_dir {
                    let _ = std::fs::remove_dir_all(old.path());
                }
            }
            let url = self.config.database_url();
            if let Err(e) = pg.start().await {
                // A run that was killed can leave its server running: it answers on our port with our password.
                let admin = url.replace("/fiscenvo", "/postgres");
                match sqlx::PgPool::connect(&admin).await {
                    Ok(pool) => {
                        pool.close().await;
                        tracing::warn!("local mode: using the database server a previous run left running");
                    }
                    Err(_) => return Err(e.to_string()),
                }
            }
            if !pg.database_exists("fiscenvo").await.map_err(|e| e.to_string())? {
                pg.create_database("fiscenvo").await.map_err(|e| e.to_string())?;
            }
            self.pg = Some(pg);
            Ok(url)
        }

        /// What this run serves: the environment's configuration with the database and `config.json` read
        /// again (the access setting may have changed since the start), and for other devices on the network
        /// the TLS setup and the plain http page with the CA.
        pub fn config(&self, database_url: &str) -> Run {
            let local = LocalConfig::load(&self.dir).ok().flatten().unwrap_or_else(|| self.config.clone());
            let mut cfg = Config::with_database(database_url.to_string());
            let mut network = None;
            if local.access == Access::Network {
                match Lan::detect().ok_or_else(|| "this computer's name cannot be a network name".to_string()) {
                    Ok(net) => match lan::tls(&self.dir, &net) {
                        Ok((tls, ca)) => network = Some((net, tls, ca)),
                        Err(e) => {
                            tracing::warn!("local mode: no certificate for the network ({e}): this computer only")
                        }
                    },
                    Err(e) => tracing::warn!("local mode: {e}: this computer only"),
                }
            }
            local.apply(&mut cfg, &self.dir, network.as_ref().map(|(net, ..)| net));
            if let Some(web) = &self.web {
                cfg.web_dir = web.clone();
            }
            if let Err(problems) = cfg.check_transport() {
                panic!("insecure configuration: {problems}");
            }
            let (tls, ca_page) = match network {
                Some((net, tls, ca)) => {
                    let page = SocketAddr::from((Ipv4Addr::UNSPECIFIED, local.port.saturating_add(1)));
                    let ip = net.ip_url(local.port).map(|u| format!(" or {u}")).unwrap_or_default();
                    tracing::info!(
                        "local mode: open to the network at {}{ip}; devices get the certificate at {}",
                        cfg.public_url,
                        net.page_url(local.port)
                    );
                    (Some(tls), Some((page, lan::ca_page(ca, &cfg.public_url))))
                }
                None => (None, None),
            };
            Run { cfg, tls, ca_page }
        }

        /// Stops PostgreSQL (a fast shutdown: open sessions end, nothing is lost).
        pub async fn stop(mut self) {
            if let Some(pg) = self.pg.take() {
                match pg.stop().await {
                    Ok(()) => tracing::info!("local mode: database stopped"),
                    Err(e) => tracing::warn!("local mode: stopping the database failed: {e}"),
                }
            }
        }
    }

    /// Opens the default browser; on a Linux machine without a desktop it only logs the address.
    pub fn open_browser(url: &str) {
        if url.is_empty() {
            return; // the running install's address is unknown
        }
        #[cfg(target_os = "macos")]
        let mut cmd = std::process::Command::new("open");
        #[cfg(windows)]
        let mut cmd = std::process::Command::new("explorer");
        #[cfg(not(any(target_os = "macos", windows)))]
        let mut cmd = std::process::Command::new("xdg-open");
        #[cfg(not(any(target_os = "macos", windows)))]
        if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
            return;
        }
        cmd.arg(url).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null());
        // Started before returning (the program may end right after); only the wait is left to a thread.
        match cmd.spawn() {
            Ok(mut opener) => {
                std::thread::spawn(move || opener.wait());
            }
            Err(e) => tracing::warn!("local mode: cannot open the browser ({e}); open {url}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("einv-local-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        create_private_dir(&dir).unwrap();
        dir
    }

    #[test]
    fn local_mode_needs_no_database_url_at_all() {
        assert!(wanted(None));
        assert!(!wanted(Some(OsStr::new("postgres://u:p@db/books"))));
        assert!(!wanted(Some(OsStr::new(""))), "set but empty is a broken server, not a desktop");
    }

    #[test]
    fn data_folder_per_os() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| PathBuf::from(v))
        };
        let home = env(&[("HOME", "/home/aisha")]);
        assert_eq!(
            data_dir_for("macos", env(&[("HOME", "/Users/aisha")])),
            Some(PathBuf::from("/Users/aisha/Library/Application Support/Fiscenvo"))
        );
        let appdata = r"C:\Users\aisha\AppData\Roaming";
        assert_eq!(
            data_dir_for("windows", env(&[("APPDATA", r"C:\Users\aisha\AppData\Roaming")])),
            Some(PathBuf::from(appdata).join("Fiscenvo"))
        );
        assert_eq!(data_dir_for("windows", home), None, "no APPDATA");
        assert_eq!(data_dir_for("linux", home), Some(PathBuf::from("/home/aisha/.local/share/fiscenvo")));
        assert_eq!(
            data_dir_for("linux", env(&[("HOME", "/home/aisha"), ("XDG_DATA_HOME", "/data/xdg")])),
            Some(PathBuf::from("/data/xdg/fiscenvo"))
        );
        assert_eq!(
            data_dir_for("freebsd", env(&[("HOME", "/home/aisha"), ("XDG_DATA_HOME", "relative")])),
            Some(PathBuf::from("/home/aisha/.local/share/fiscenvo")),
            "a relative XDG_DATA_HOME is ignored"
        );
        assert_eq!(data_dir_for("linux", env(&[("HOME", "")])), None);
    }

    #[test]
    fn the_port_stays_while_it_is_free() {
        let mut rolls = [7u16, 3, 10_001].into_iter();
        let mut roll = move || rolls.next().unwrap_or(0);
        assert_eq!(choose_port(Some(23_456), |_| true, &mut roll), Some(23_456));
        // Taken: a new one from the range; 20_007 is busy too, so the next roll.
        assert_eq!(choose_port(Some(23_456), |p| p != 23_456 && p != 20_007, &mut roll), Some(20_003));
        assert_eq!(choose_port(None, |_| true, &mut roll), Some(20_001), "wraps into 20000..30000");
        assert_eq!(choose_port(None, |_| false, &mut roll), None);
        let any = choose_port(None, |_| true, random_port).unwrap();
        assert!(PORTS.contains(&any));
    }

    #[test]
    fn config_is_made_once_and_private() {
        let dir = tmp("config");
        assert_eq!(LocalConfig::load(&dir).unwrap(), None, "first run");
        let cfg = LocalConfig::generate(21_000, 22_000);
        let keys = [&cfg.db_password, &cfg.messenger_key, &cfg.webhook_key, &cfg.agent_key, &cfg.plugin_key];
        assert!(keys.iter().all(|k| k.len() == 64 && key(k).is_some()));
        let distinct: std::collections::HashSet<_> = keys.iter().collect();
        assert_eq!(distinct.len(), 5, "independent random keys");
        assert_ne!(LocalConfig::generate(1, 2).plugin_key, cfg.plugin_key);
        cfg.save(&dir).unwrap();
        assert_eq!(LocalConfig::load(&dir).unwrap(), Some(cfg.clone()), "the next run reads the same");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&dir.join(CONFIG_FILE)), 0o600);
            assert_eq!(mode(&dir), 0o700);
        }
        // A saved choice survives; a damaged file is refused rather than replaced.
        let exposed = LocalConfig {
            access: Access::Internet,
            public_url: Some("https://books.example.ae".into()),
            ..cfg.clone()
        };
        exposed.save(&dir).unwrap();
        assert_eq!(LocalConfig::load(&dir).unwrap().unwrap().access, Access::Internet);
        std::fs::write(dir.join(CONFIG_FILE), r#"{"port": 1}"#).unwrap();
        assert_eq!(LocalConfig::load(&dir).unwrap_err().kind(), io::ErrorKind::InvalidData);
        let short = serde_json::to_string(&LocalConfig { plugin_key: "abcd".into(), ..cfg }).unwrap();
        std::fs::write(dir.join(CONFIG_FILE), short).unwrap();
        assert!(LocalConfig::load(&dir).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn exposed_addresses_must_be_https_domains() {
        assert_eq!(check_public_url(" https://Books.Example.ae/ "), Ok("https://books.example.ae".into()));
        assert_eq!(check_public_url("https://pc.tail1234.ts.net:8443"), Ok("https://pc.tail1234.ts.net:8443".into()));
        for (url, code) in [
            ("http://books.example.ae", "https_required"),
            ("books.example.ae", "invalid_url"),
            ("https://192.168.1.20", "domain_required"),
            ("https://[::1]", "domain_required"),
            ("https://localhost", "domain_required"),
            ("https://app.localhost", "domain_required"),
            ("https://nas", "domain_required"),
            ("https://books.example.ae/fiscenvo", "invalid_url"),
            ("https://books.example.ae/?a=1", "invalid_url"),
            ("https://user@books.example.ae", "invalid_url"),
        ] {
            assert_eq!(check_public_url(url), Err(code), "{url}");
        }
    }

    #[test]
    fn listening_address_per_access_choice() {
        let dir = PathBuf::from("/data/fiscenvo");
        let base = LocalConfig::generate(23_456, 24_567);
        let office = lan::Lan { host: "office".into(), ip: Some(Ipv4Addr::new(192, 168, 1, 20)) };
        let apply = |local: &LocalConfig, lan: Option<&lan::Lan>| {
            let mut cfg = crate::config::tests::cfg();
            local.apply(&mut cfg, &dir, lan);
            cfg
        };
        let loopback: SocketAddr = "127.0.0.1:23456".parse().unwrap();
        // This computer only: loopback, plain http://localhost, no proxy, the instance keys on.
        let cfg = apply(&base, Some(&office));
        assert_eq!((cfg.bind, cfg.public_url.as_str()), (loopback, "http://localhost:23456"));
        assert!(!cfg.trust_proxy && cfg.local.as_deref() == Some(dir.as_path()));
        assert_eq!(cfg.check_transport(), Ok(()));
        assert!(cfg.webhooks.key.is_some() && cfg.plugins.key.is_some());
        assert!(cfg.agent.key.is_some() && cfg.messengers.key.is_some());
        assert_eq!(base.database_url(), format!("postgres://postgres:{}@127.0.0.1:24567/fiscenvo", base.db_password));

        // The network: every interface, https at the computer's name, no proxy.
        let network = LocalConfig { access: Access::Network, ..base.clone() };
        let cfg = apply(&network, Some(&office));
        assert_eq!(cfg.bind, "0.0.0.0:23456".parse().unwrap());
        assert_eq!(cfg.public_url, "https://office.local:23456");
        assert!(!cfg.trust_proxy && cfg.secure_cookie());
        assert_eq!(cfg.check_transport(), Ok(()));
        // Without a certificate (no usable name): this computer only, never plain http on the network.
        let cfg = apply(&network, None);
        assert_eq!((cfg.bind, cfg.public_url.as_str()), (loopback, "http://localhost:23456"));

        // The internet: loopback behind the owner's proxy or tunnel, which is trusted for the client address.
        let internet = LocalConfig {
            access: Access::Internet,
            public_url: Some("https://books.example.ae".into()),
            ..base.clone()
        };
        let cfg = apply(&internet, Some(&office));
        assert_eq!((cfg.bind, cfg.public_url.as_str()), (loopback, "https://books.example.ae"));
        assert!(cfg.trust_proxy && cfg.secure_cookie());
        // A hand-edited plain-http address is never served: back to this computer only.
        let plain = LocalConfig { public_url: Some("http://books.example.ae".into()), ..internet.clone() };
        let cfg = apply(&plain, None);
        assert_eq!((cfg.bind, cfg.public_url.as_str(), cfg.trust_proxy), (loopback, "http://localhost:23456", false));
        assert_eq!(LocalConfig { public_url: None, ..internet }.url(None), "http://localhost:23456");

        let parsed: LocalConfig = serde_json::from_value({
            let mut v = serde_json::to_value(&base).unwrap();
            v.as_object_mut().unwrap().remove("access");
            v
        })
        .unwrap();
        assert_eq!(parsed.access, Access::Local, "no choice saved means this computer only");
    }
}
