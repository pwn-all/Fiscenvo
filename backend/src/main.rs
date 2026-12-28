use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use fiscenvo::local::lan;
use fiscenvo::{AppState, alerts, app, config::Config, db, housekeeping};
use tracing_subscriber::EnvFilter;

fn main() {
    // The PDF probe's child (pdf::probe): one outside PDF under limits, before anything else starts.
    if std::env::args_os().nth(1).is_some_and(|a| a == fiscenvo::pdf::PROBE_ARG) {
        fiscenvo::pdf::probe_child();
    }
    // A return file checked offline with the installation's public key (docs/TAX-FILING.md "Return files").
    if std::env::args_os().nth(1).is_some_and(|a| a == "verify-seal") {
        let args: Vec<String> = std::env::args().skip(2).collect();
        std::process::exit(fiscenvo::return_file::verify_cli(&args));
    }
    // Issuing on a schedule calls deep: an unoptimised build needs more than the 2 MiB a thread has by default. Memory is
    // taken only as it is used.
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_stack_size(8 * 1024 * 1024)
        .build()
        .expect("runtime")
        .block_on(run());
}

async fn run() {
    let logs = tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info,tower_http=info")));
    // One JSON object per line for a SIEM or log shipper; security events use the `security` target.
    if std::env::var("LOG_FORMAT").is_ok_and(|f| f == "json") {
        logs.json().flatten_event(true).with_current_span(false).init();
    } else {
        logs.with_writer(|| fiscenvo::OneLine(std::io::stdout())).init();
    }
    // No DATABASE_URL at all, e.g. started by a double click: local mode (docs/OPERATIONS.md "Local mode").
    if fiscenvo::local::wanted(std::env::var_os("DATABASE_URL").as_deref()) {
        return local_mode().await;
    }
    tracing::info!("server mode: DATABASE_URL is set");
    #[allow(unused_mut)] // set by the `desktop` feature
    let mut cfg = Config::from_env();
    #[cfg(feature = "desktop")]
    if let Some(dir) = fiscenvo::local::data_dir() {
        fiscenvo::local::use_embedded_web(&mut cfg, &dir);
    }
    serve(cfg, None, fiscenvo::local::stop_signal(), SERVER_GRACE, |_| {}).await;
    // Not back to the runtime: it would wait for blocking work (a page being drawn) beyond the grace.
    std::process::exit(0);
}

/// With the second for closing the database's connections less than the 10 s after which Docker kills the program.
const SERVER_GRACE: Duration = Duration::from_secs(8);

#[cfg(not(feature = "desktop"))]
async fn local_mode() {
    panic!("DATABASE_URL must be set (this build has no local mode: build it with --features desktop)");
}

/// Its own PostgreSQL in the data folder, then the server until Ctrl+C or the window closes; a change of the
/// access setting serves again with the new one.
#[cfg(feature = "desktop")]
async fn local_mode() {
    use fiscenvo::local::{self, Install, Opened};
    use std::sync::atomic::{AtomicBool, Ordering};

    let mut install = match Install::open() {
        Ok(Opened::Ready(install)) => install,
        Ok(Opened::Running(url)) => {
            tracing::warn!("local mode: Fiscenvo is already running for this data folder; opening {url}");
            local::open_browser(&url);
            return;
        }
        Err(e) => return fail(&e),
    };
    tracing::info!("local mode: data in {}", install.dir.display());
    let database_url = match install.start_database().await {
        Ok(url) => url,
        Err(e) => return fail(&format!("cannot start the database: {e}")),
    };
    let mut first = true;
    loop {
        let run = install.config(&database_url);
        // Other devices fetch the CA over plain http first (they do not trust it yet).
        let page = match run.ca_page {
            Some((addr, page)) => match tokio::net::TcpListener::bind(addr).await {
                Ok(listener) => Some(tokio::spawn(axum::serve(listener, page).into_future())),
                Err(e) => {
                    tracing::warn!("local mode: no certificate page on {addr} ({e}); download it in Settings instead");
                    None
                }
            },
            None => None,
        };
        let restart = Arc::new(AtomicBool::new(false));
        let again = restart.clone();
        let stop = async move {
            tokio::select! {
                _ = local::stop_signal() => {}
                _ = local::RESTART.notified() => again.store(true, Ordering::Relaxed),
            }
        };
        // A closed window leaves a few seconds: stop waiting for open connections and stop the database.
        serve(run.cfg, run.tls, stop, Duration::from_secs(3), |cfg| {
            tracing::info!("local mode: open {} in your browser; press Ctrl+C here to stop Fiscenvo", cfg.public_url);
            if std::mem::take(&mut first) {
                local::open_browser(&cfg.public_url);
            }
        })
        .await;
        if let Some(page) = page {
            page.abort();
        }
        if !restart.load(Ordering::Relaxed) {
            break;
        }
        tracing::info!("local mode: the access setting changed, starting again");
    }
    install.stop().await;
}

/// A start-up failure in local mode. A double-clicked program's window closes when it ends: keep it open
/// until Enter so the message can be read.
#[cfg(feature = "desktop")]
fn fail(message: &str) {
    use std::io::IsTerminal;
    tracing::error!("local mode: {message}");
    if std::io::stdin().is_terminal() {
        eprintln!("Fiscenvo could not start. Press Enter to close this window.");
        let _ = std::io::stdin().read_line(&mut String::new());
    }
    std::process::exit(1);
}

/// Connects and migrates, listens, runs the background workers and serves until `stop`. Then no new work is taken up,
/// and `grace` limits the wait for the work under way: what is not finished by then is rolled back. `ready` runs once
/// the port is open.
async fn serve(
    cfg: Config,
    tls: Option<Arc<tokio_rustls::rustls::ServerConfig>>,
    stop: impl Future<Output = ()> + Send + 'static,
    grace: Duration,
    ready: impl FnOnce(&Config),
) {
    tracing::info!("{}", cfg.posture());
    let mut stop = Box::pin(stop);
    // Told to stop while still starting: a migration under way is rolled back.
    let db = tokio::select! {
        () = &mut stop => return,
        db = async {
            db::migrate(&cfg.database_url).await.expect("cannot prepare the database");
            db::connect(&cfg.database_url).await.expect("cannot connect to PostgreSQL")
        } => db,
    };
    let bind = cfg.bind;
    if !cfg.cookie_secure {
        tracing::warn!("COOKIE_SECURE=false: development mode, never use this in production");
    }
    let mut tries = 0;
    let listener = loop {
        match tokio::net::TcpListener::bind(bind).await {
            Ok(listener) => break listener,
            // Local mode serving again: the previous run's port is being freed.
            Err(_) if cfg.local.is_some() && tries < 20 => tries += 1,
            Err(e) => panic!("cannot bind: {e}"),
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let scheme = if tls.is_some() { "https" } else { "http" };
    tracing::info!("{} listening on {scheme}://{bind}", fiscenvo::version::product());
    ready(&cfg);
    let state = AppState::new(db.clone(), cfg);
    if state.mailer.is_none() {
        tracing::warn!("SMTP_URL not set: email (invitations, password reset, reminders) is disabled");
    }
    let workers = [
        tokio::spawn(housekeeping(state.clone())),
        tokio::spawn(alerts::worker(state.clone())),
        tokio::spawn(fiscenvo::crm::worker(state.clone())),
        tokio::spawn(fiscenvo::messengers::on_start(state.clone())),
        tokio::spawn(fiscenvo::messengers::worker(state.clone())),
        tokio::spawn(fiscenvo::outreach::on_start(state.clone())),
        tokio::spawn(fiscenvo::outreach::worker(state.clone())),
        tokio::spawn(fiscenvo::webhooks::worker(state.clone())),
        tokio::spawn(fiscenvo::plugins::jobs::on_start(state.clone())),
        tokio::spawn(fiscenvo::plugins::jobs::worker(state.clone())),
    ];
    let stopped = Arc::new(tokio::sync::Notify::new());
    let (stopping, told) = (stopped.clone(), state.clone());
    let shutdown = async move {
        stop.await;
        told.stop();
        stopping.notify_one();
    };
    let app = app(state.clone());
    let server: std::pin::Pin<Box<dyn Future<Output = std::io::Result<()>> + Send>> = match tls {
        None => Box::pin(
            axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
                .with_graceful_shutdown(shutdown)
                .into_future(),
        ),
        // Other devices on the network (local mode): https with the install's certificate.
        Some(tls) => Box::pin(
            axum::serve(
                lan::TlsListener::new(listener, tls).expect("TLS listener"),
                lan::tls_app(app).into_make_service_with_connect_info::<lan::Peer>(),
            )
            .with_graceful_shutdown(shutdown)
            .into_future(),
        ),
    };
    tokio::select! {
        // Writes whose browser is gone and the background workers outlive the connections.
        () = async { server.await.expect("server error"); state.idle().await } => {}
        () = async { stopped.notified().await; tokio::time::sleep(grace).await } => {
            tracing::warn!("stopping with work under way: it is rolled back");
        }
    }
    for worker in workers {
        worker.abort();
    }
    let _ = tokio::time::timeout(Duration::from_secs(1), db.close()).await;
}
