//! The database behind the server: how its connections are made, how long anything waits for one, and who may hold
//! one while asking for another (docs/OPERATIONS.md "Limits of waiting").

use std::collections::{HashMap, HashSet};
use std::ops::{Deref, DerefMut};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{Connection, PgConnection, PgPool, Postgres, Transaction};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task;
use uuid::Uuid;

use crate::error::{AppError, AppResult};

/// Connections of one server.
const CONNECTIONS: u32 = 20;
/// How long a request waits for a free connection (or for the database to take a new one): `503 busy` after it.
const ACQUIRE: Duration = Duration::from_secs(5);
/// How long a connection may take to say that it lives, before it is given out and after it comes back.
const CHECK: Duration = Duration::from_secs(1);
/// How long a transaction waits for its turn, holding nothing: `503 busy` after it.
const TURN: Duration = Duration::from_secs(30);

/// PostgreSQL drops the session of a machine that is gone after about a minute instead of two hours.
fn session(url: &str) -> Result<PgConnectOptions, sqlx::Error> {
    let keepalives = [("tcp_keepalives_idle", "30"), ("tcp_keepalives_interval", "10"), ("tcp_keepalives_count", "3")];
    Ok(url.parse::<PgConnectOptions>()?.options(keepalives))
}

/// Brings the schema up to date on a connection of its own, without the limits of [`connect`]: a migration may take
/// minutes, and a second server starting meanwhile waits for it. A database still starting is waited for (30 s).
pub async fn migrate(url: &str) -> Result<(), sqlx::Error> {
    let own = PgPoolOptions::new().max_connections(1).connect_with(session(url)?).await?;
    sqlx::migrate!().run(&own).await?;
    own.close().await;
    Ok(())
}

/// The pool of a server, in server mode, local mode and tests.
pub async fn connect(url: &str) -> Result<PgPool, sqlx::Error> {
    connect_with(url, CONNECTIONS).await
}

/// [`connect`] with `connections` at most. A transaction left open without a word ends after a minute (a longer one says
/// so: [`may_rest`]), and a statement waits 10 s for a row another request holds (`409 busy`). An address naming one of
/// the two in its `options` sets it itself.
pub async fn connect_with(url: &str, connections: u32) -> Result<PgPool, sqlx::Error> {
    let mut session = session(url)?;
    for (name, value) in [("idle_in_transaction_session_timeout", "60s"), ("lock_timeout", "10s")] {
        if !session.get_options().is_some_and(|o| o.contains(name)) {
            session = session.options([(name, value)]);
        }
    }
    // When a connection last kept silent: those not used since then go too, instead of a wait for each of them.
    let silent = Arc::new(Mutex::new(None::<Instant>));
    PgPoolOptions::new()
        .max_connections(connections)
        .acquire_timeout(ACQUIRE)
        // sqlx's own check waits for the answer without a limit: a connection to an address that went silent would
        // keep its place in the pool.
        .test_before_acquire(false)
        .before_acquire(move |c, meta| {
            let silent = silent.clone();
            Box::pin(async move {
                if silent.lock().expect("pool").is_some_and(|at| meta.idle_for > at.elapsed()) {
                    return Err(gone());
                }
                let checked = alive(c).await;
                if checked.is_err() {
                    *silent.lock().expect("pool") = Some(Instant::now());
                }
                checked
            })
        })
        // shortcut: sqlx 0.9 asks a second time after this, in a task of its own and without a limit, so a connection that
        // falls silent between the two answers keeps its place until TCP gives it up. Nothing outside sqlx-core reaches
        // that task (`PoolConnection::return_to_pool`): bound it there once upstream can, or in a patched copy if places
        // are ever seen to go missing.
        .after_release(|c, _| Box::pin(alive(c)))
        .connect_with(session)
        .await
}

/// `Err` closes the connection and frees its place.
async fn alive(c: &mut PgConnection) -> Result<bool, sqlx::Error> {
    tokio::time::timeout(CHECK, c.ping()).await.map_err(|_| gone())?.map(|()| true)
}

fn gone() -> sqlx::Error {
    sqlx::Error::Io(std::io::ErrorKind::TimedOut.into())
}

/// For a transaction that works for minutes between two statements: PostgreSQL ends it after `time` ("10min") of
/// silence instead of a minute.
pub(crate) async fn may_rest(tx: &mut PgConnection, time: &'static str) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT set_config('idle_in_transaction_session_timeout', $1, true)").bind(time).execute(tx).await?;
    Ok(())
}

pub(crate) fn busy() -> AppError {
    AppError::new(StatusCode::SERVICE_UNAVAILABLE, "busy", "The server is busy right now; try again in a moment")
}

/// Who may hold a connection while asking for another. A transaction holds one while the loaders inside it take a second
/// from the pool (and a step with a transaction of its own a third): when such requests held all of them, each would
/// wait for one that nobody can give back. So each takes a turn first, before its connection, and waits for it with
/// empty hands. There are fewer turns than half of the connections (two held in each leave one free), and one company
/// gets half of them.
#[derive(Clone)]
pub struct Turns(Arc<Inner>);

struct Inner {
    server: Arc<Semaphore>,
    per_company: usize,
    companies: Mutex<HashMap<Uuid, Weak<Semaphore>>>,
    /// Tasks in the middle of a turn: what they begin inside it belongs to it, so no request waits for itself.
    inside: Mutex<HashSet<task::Id>>,
    /// Full backups and restores hold a connection for minutes: few at a time, beside the turns.
    backups: Arc<Semaphore>,
}

/// `(server, company, backups)` of a pool of `connections`.
fn shares(connections: usize) -> (usize, usize, usize) {
    let backups = (connections / 10).max(1);
    let server = (connections.saturating_sub(1 + backups) / 2).max(1);
    (server, (server / 2).max(1), backups)
}

impl Turns {
    pub fn new(db: &PgPool) -> Self {
        let (server, per_company, backups) = shares(db.options().get_max_connections() as usize);
        Self(Arc::new(Inner {
            server: Arc::new(Semaphore::new(server)),
            per_company,
            companies: Mutex::default(),
            inside: Mutex::default(),
            backups: Arc::new(Semaphore::new(backups)),
        }))
    }

    /// A transaction with its turn; `company`: whose work it is.
    pub async fn begin(&self, db: &PgPool, company: Option<Uuid>) -> AppResult<Tx> {
        let turn = self.turn(company).await?;
        Ok(Tx { tx: db.begin().await?, _turn: turn })
    }

    /// `None` inside a turn this task already has.
    pub(crate) async fn turn(&self, company: Option<Uuid>) -> AppResult<Option<Turn>> {
        let task = task::try_id();
        if task.is_some_and(|t| self.0.inside.lock().expect("turns").contains(&t)) {
            return Ok(None);
        }
        let own = company.map(|id| {
            let mut companies = self.0.companies.lock().expect("turns");
            companies.retain(|_, s| s.strong_count() > 0);
            companies.get(&id).and_then(Weak::upgrade).unwrap_or_else(|| {
                let own = Arc::new(Semaphore::new(self.0.per_company));
                companies.insert(id, Arc::downgrade(&own));
                own
            })
        });
        // The company's first: a company with many requests waits among its own, not in everybody's queue.
        let wait = async {
            let own = match own {
                Some(s) => Some(s.acquire_owned().await.expect("never closed")),
                None => None,
            };
            (own, self.0.server.clone().acquire_owned().await.expect("never closed"))
        };
        let held = tokio::time::timeout(TURN, wait).await.map_err(|_| busy())?;
        if let Some(t) = task {
            self.0.inside.lock().expect("turns").insert(t);
        }
        Ok(Some(Turn { _held: held, task, turns: self.clone() }))
    }

    /// One of the few places for a full backup or restore, waited for as long as it takes.
    pub(crate) async fn backup(&self) -> OwnedSemaphorePermit {
        self.0.backups.clone().acquire_owned().await.expect("never closed")
    }
}

pub(crate) struct Turn {
    _held: (Option<OwnedSemaphorePermit>, OwnedSemaphorePermit),
    task: Option<task::Id>,
    turns: Turns,
}

impl Drop for Turn {
    fn drop(&mut self) {
        if let Some(t) = self.task {
            self.turns.0.inside.lock().expect("turns").remove(&t);
        }
    }
}

/// A transaction that only talks to its own connection, so it needs no turn. Every write of a request begins here or
/// with [`Turns::begin`]: its commit is what keeps the request from being done twice (`idempotency::wrote`).
pub(crate) async fn begin(db: &PgPool) -> Result<Tx, sqlx::Error> {
    Ok(Tx { tx: db.begin().await?, _turn: None })
}

/// A transaction and its turn, which ends with it. Dropped, it is rolled back.
pub struct Tx {
    // Before the turn: fields drop in this order.
    tx: Transaction<'static, Postgres>,
    _turn: Option<Turn>,
}

impl Tx {
    pub async fn commit(self) -> Result<(), sqlx::Error> {
        let done = self.tx.commit().await;
        // Only a refusal of the database says for sure that nothing was saved: an answer lost on the way does not.
        if !matches!(done, Err(sqlx::Error::Database(_))) {
            crate::idempotency::wrote();
        }
        done
    }

    pub async fn rollback(self) -> Result<(), sqlx::Error> {
        self.tx.rollback().await
    }
}

impl Deref for Tx {
    type Target = PgConnection;
    fn deref(&self) -> &PgConnection {
        &self.tx
    }
}

impl DerefMut for Tx {
    fn deref_mut(&mut self) -> &mut PgConnection {
        &mut self.tx
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every holder of a turn may hold two connections and ask for a third, every backup hold one: one stays free.
    #[test]
    fn a_connection_is_always_left() {
        assert_eq!(shares(20), (8, 4, 2));
        assert_eq!(shares(10), (4, 2, 1));
        assert_eq!(shares(4), (1, 1, 1));
        for n in 4..200 {
            let (server, company, backups) = shares(n);
            assert!(2 * server + backups < n, "{n}");
            assert!(company <= server.div_ceil(2), "{n}");
        }
    }

    #[tokio::test]
    async fn a_company_waits_among_its_own_and_nobody_for_themselves() {
        let db = PgPoolOptions::new().max_connections(10).connect_lazy("postgres://nobody@127.0.0.1:1/x").unwrap();
        let turns = Turns::new(&db);
        let (busy, other) = (Some(Uuid::from_u128(1)), Some(Uuid::from_u128(2)));
        let held = [turns.turn(busy).await.unwrap(), turns.turn(busy).await.unwrap()];
        let soon = Duration::from_millis(50);
        assert!(tokio::time::timeout(soon, turns.turn(busy)).await.is_err(), "its two turns are taken");
        assert!(turns.turn(other).await.unwrap().is_some(), "another company has its own");
        drop(held);
        // A step that begins again inside the turn of its own task is part of it; afterwards it waits like all others.
        let t = turns.clone();
        tokio::spawn(async move {
            let first = t.turn(busy).await.unwrap();
            assert!(first.is_some() && t.turn(busy).await.unwrap().is_none());
            drop(first);
            assert!(t.turn(busy).await.unwrap().is_some());
        })
        .await
        .unwrap();
    }
}
