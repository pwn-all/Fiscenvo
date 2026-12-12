use std::net::SocketAddr;

use fiscenvo::{AppState, alerts, app, config::Config, housekeeping};
use sqlx::postgres::PgPoolOptions;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() {
    let logs = tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info,tower_http=info")));
    // One JSON object per line for a SIEM or log shipper; security events use the `security` target.
    if std::env::var("LOG_FORMAT").is_ok_and(|f| f == "json") {
        logs.json().flatten_event(true).with_current_span(false).init();
    } else {
        logs.init();
    }
    let cfg = Config::from_env();
    tracing::info!("{}", cfg.posture());
    let db = PgPoolOptions::new()
        .max_connections(20)
        .connect(&cfg.database_url)
        .await
        .expect("cannot connect to PostgreSQL");
    sqlx::migrate!().run(&db).await.expect("database migration failed");
    let bind = cfg.bind;
    if !cfg.cookie_secure {
        tracing::warn!("COOKIE_SECURE=false: development mode, never use this in production");
    }
    let listener = tokio::net::TcpListener::bind(bind).await.expect("cannot bind");
    tracing::info!("{} listening on http://{bind}", fiscenvo::version::product());
    let state = AppState::new(db, cfg);
    if state.mailer.is_none() {
        tracing::warn!("SMTP_URL not set: email (invitations, password reset, reminders) is disabled");
    }
    tokio::spawn(housekeeping(state.clone()));
    tokio::spawn(alerts::worker(state.clone()));
    tokio::spawn(fiscenvo::crm::worker(state.clone()));
    tokio::spawn(fiscenvo::messengers::on_start(state.clone()));
    tokio::spawn(fiscenvo::messengers::worker(state.clone()));
    tokio::spawn(fiscenvo::outreach::on_start(state.clone()));
    tokio::spawn(fiscenvo::outreach::worker(state.clone()));
    tokio::spawn(fiscenvo::webhooks::worker(state.clone()));
    tokio::spawn(fiscenvo::plugins::jobs::on_start(state.clone()));
    tokio::spawn(fiscenvo::plugins::jobs::worker(state.clone()));
    axum::serve(listener, app(state).into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
        .expect("server error");
}
