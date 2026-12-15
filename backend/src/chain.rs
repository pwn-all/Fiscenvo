//! Tamper-evident chains (B159; migration 0210; docs/SECURITY-MODEL.md "Integrity chain"): each company's audit log
//! and the writes of its posted documents (issued invoices and credit notes, journals, purchases, filed returns) are
//! linked by SHA-256 when their transaction commits. `GET /integrity` walks both chains and compares every posted
//! record with its last entry, so a row deleted, edited or put back from an older copy directly in the database is
//! named by the first entry it breaks. The heads go out with the sealed return files, the FAF and the backup manifest,
//! where a later check finds them again (`anchors`): a chain rebuilt from scratch no longer holds them.

use std::collections::HashMap;

use axum::extract::{Query, State};
use axum::{Json, Router, routing::get};
use futures_util::TryStreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool, Row};
use uuid::Uuid;

use crate::company::CompanyCtx;
use crate::crypto;
use crate::error::{AppError, AppResult};
use crate::{AppState, rfc3339};

/// The posted kinds and the table each one's records are in.
const KINDS: [&str; 4] = ["invoices", "journals", "expenses", "filings"];

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/companies/{cid}/integrity", get(integrity))
}

/// Enters a write of `kind:record` with the SHA-256 of its plaintext (`None`: removed lawfully) in the company's
/// posting chain, in the caller's transaction; the entry is linked when it commits.
pub async fn record(
    tx: &mut PgConnection,
    company: Uuid,
    kind: &'static str,
    record: &str,
    content: Option<&[u8; 32]>,
) -> AppResult<()> {
    debug_assert!(KINDS.contains(&kind), "not a posted kind: {kind}");
    sqlx::query("INSERT INTO posting_chain (company_id, kind, record, content_sha256) VALUES ($1, $2, $3, $4)")
        .bind(company)
        .bind(kind)
        .bind(record)
        .bind(content.map(|c| c.as_slice()))
        .execute(tx)
        .await?;
    Ok(())
}

/// `company::seal_doc` of a posted record, entered in the posting chain with the hash of exactly the plaintext sealed.
pub async fn seal<T: Serialize>(
    tx: &mut PgConnection,
    ctx: &CompanyCtx,
    table: &'static str,
    id: Uuid,
    value: &T,
) -> AppResult<Vec<u8>> {
    let json = zeroize::Zeroizing::new(serde_json::to_vec(value).expect("documents serialise"));
    record(tx, ctx.id, table, &id.to_string(), Some(&crypto::sha256(&json))).await?;
    Ok(crypto::encrypt(&ctx.dek, format!("{table}:{id}").as_bytes(), &json))
}

/// The last entry of each chain, `{audit, postings}` (`{seq, hash}` or null), for a file to carry.
pub async fn heads(db: &PgPool, company: Uuid) -> AppResult<Value> {
    let head = async |table: &str| -> AppResult<Value> {
        let row: Option<(i64, Vec<u8>)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT seq, hash FROM {table} WHERE company_id = $1 AND seq IS NOT NULL ORDER BY seq DESC LIMIT 1"
        )))
        .bind(company)
        .fetch_optional(db)
        .await?;
        Ok(row.map_or(Value::Null, |(seq, hash)| json!({ "seq": seq, "hash": crypto::hex(&hash) })))
    };
    Ok(json!({ "audit": head("audit_log").await?, "postings": head("posting_chain").await? }))
}

/// A chain walked from its first entry: how many entries, the last, and the first that breaks it.
#[derive(Default)]
struct Walk {
    entries: i64,
    head: Option<(i64, Vec<u8>)>,
    broken: Option<(i64, &'static str)>,
}

impl Walk {
    fn json(&self) -> Value {
        json!({
            "entries": self.entries,
            "head": self.head.as_ref().map(|(seq, hash)| json!({ "seq": seq, "hash": crypto::hex(hash) })),
            "break": self.broken.map(|(seq, reason)| json!({ "seq": seq, "reason": reason })),
        })
    }
}

/// Recomputes every entry's hash from its row (the payload function of migration 0210) and its link to the one before:
/// a missing sequence number is a deleted entry, a hash that does not match the row an edited one, and a link to
/// another hash an entry put back or inserted.
async fn walk(db: &mut PgConnection, table: &str, payload: &str, company: Uuid) -> AppResult<Walk> {
    let sql = format!(
        "SELECT seq, prev_hash, hash, sha256(prev_hash || {payload}(t)) AS expect FROM {table} t \
         WHERE company_id = $1 AND seq IS NOT NULL ORDER BY seq"
    );
    let mut rows = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(company).fetch(db);
    let mut w = Walk::default();
    let mut prev = vec![0u8; 32];
    while let Some(r) = rows.try_next().await? {
        let (seq, link, hash, expect): (i64, Vec<u8>, Vec<u8>, Vec<u8>) =
            (r.get("seq"), r.get("prev_hash"), r.get("hash"), r.get("expect"));
        w.entries += 1;
        if w.broken.is_none() {
            w.broken = if seq != w.entries {
                Some((w.entries, "missing"))
            } else if link != prev {
                Some((seq, "relinked"))
            } else if hash != expect {
                Some((seq, "edited"))
            } else {
                None
            };
        }
        prev = hash.clone();
        w.head = Some((seq, hash));
    }
    Ok(w)
}

/// The last entry of a record: `(record, seq, content_sha256)`.
type Latest = (String, i64, Option<Vec<u8>>);

/// Each posted record against the last entry of it: still there, still readable with the company key, and the same
/// plaintext. `(seq of that entry, kind, record, reason)`, in chain order.
async fn contents(
    db: &mut PgConnection,
    ctx: &CompanyCtx,
) -> AppResult<(usize, Vec<(i64, String, String, &'static str)>)> {
    let latest = sqlx::query(
        "SELECT DISTINCT ON (kind, record) kind, record, seq, content_sha256 FROM posting_chain \
         WHERE company_id = $1 AND seq IS NOT NULL ORDER BY kind, record, seq DESC",
    )
    .bind(ctx.id)
    .fetch_all(&mut *db)
    .await?;
    let mut by_kind: HashMap<String, Vec<Latest>> = HashMap::new();
    for r in &latest {
        by_kind.entry(r.get("kind")).or_default().push((r.get("record"), r.get("seq"), r.get("content_sha256")));
    }
    let mut out = Vec::new();
    for (kind, entries) in by_kind {
        // A few hundred records at a time: a company of years holds thousands of documents.
        for batch in entries.chunks(500) {
            // The stored ciphertext of each record and the label it is sealed under.
            let stored: HashMap<String, (String, Vec<u8>)> = if kind == "filings" {
                sqlx::query("SELECT kind, period_start, data FROM filings WHERE company_id = $1")
                    .bind(ctx.id)
                    .fetch_all(&mut *db)
                    .await?
                    .into_iter()
                    .map(|r| {
                        let (k, start): (String, time::Date) = (r.get("kind"), r.get("period_start"));
                        (format!("{k}:{start}"), (crate::filings::filing_aad(ctx.id, &k, start), r.get("data")))
                    })
                    .collect()
            } else if KINDS.contains(&kind.as_str()) {
                let ids: Vec<Uuid> = batch.iter().filter_map(|(r, ..)| r.parse().ok()).collect();
                sqlx::query(sqlx::AssertSqlSafe(format!(
                    "SELECT id, data FROM {kind} WHERE company_id = $1 AND id = ANY($2)"
                )))
                .bind(ctx.id)
                .bind(&ids)
                .fetch_all(&mut *db)
                .await?
                .into_iter()
                .map(|r| {
                    let id: Uuid = r.get("id");
                    (id.to_string(), (format!("{kind}:{id}"), r.get("data")))
                })
                .collect()
            } else {
                HashMap::new() // a kind this version does not know: every record of it is reported
            };
            for (record, seq, content) in batch {
                let Some(content) = content else { continue }; // removed lawfully
                let reason = match stored.get(record) {
                    None => Some("missing"),
                    Some((aad, data)) => match crypto::decrypt(&ctx.dek, aad.as_bytes(), data) {
                        Err(_) => Some("unreadable"),
                        Ok(plain) if crypto::sha256(&plain).as_slice() != content.as_slice() => Some("changed"),
                        Ok(_) => None,
                    },
                };
                if let Some(reason) = reason {
                    out.push((*seq, kind.clone(), record.clone(), reason));
                }
            }
        }
    }
    out.sort();
    Ok((latest.len(), out))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct IntegrityQuery {
    /// A head from a sealed file, `<seq>:<hash>`: the chain must still hold it.
    audit: Option<String>,
    postings: Option<String>,
}

/// Whether the entry `seq` of `table` still has the hash a file recorded, `None` when `anchor` is not `<seq>:<hex>`.
async fn anchor(db: &mut PgConnection, table: &str, company: Uuid, anchor: &str) -> AppResult<Option<Value>> {
    let Some((seq, hash)) = anchor.split_once(':').and_then(|(s, h)| {
        Some((s.parse::<i64>().ok().filter(|s| *s > 0)?, data_encoding::HEXLOWER_PERMISSIVE.decode(h.as_bytes()).ok()?))
    }) else {
        return Ok(None);
    };
    let stored: Option<Vec<u8>> =
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT hash FROM {table} WHERE company_id = $1 AND seq = $2")))
            .bind(company)
            .bind(seq)
            .fetch_optional(db)
            .await?
            .flatten();
    Ok(Some(json!({ "seq": seq, "matches": stored.is_some_and(|s| crypto::ct_eq(&s, &hash)) })))
}

/// Integrity checks a company may run in an hour (`429 rate_limited` beyond).
pub const CHECKS_PER_HOUR: u32 = 30;

/// The integrity check: both chains walked, every posted record compared with its last entry, and any heads a file
/// carried found again. Owners, admins and auditors (`CompanyCtx::reads_audit`).
async fn integrity(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Query(q): Query<IntegrityQuery>,
) -> AppResult<Json<Value>> {
    ctx.require_audit_reader()?;
    // Each check decrypts every posted record: a few an hour per company, as other heavy reads.
    st.guard.hit(&format!("integrity:{}", ctx.id), CHECKS_PER_HOUR, 3600).await?;
    // A posting and its document commit together. Compare both as of the same instant.
    let mut tx = ctx.snapshot(&st.db).await?;
    let mut anchors = serde_json::Map::new();
    for (chain, table, given) in [("audit", "audit_log", &q.audit), ("postings", "posting_chain", &q.postings)] {
        if let Some(given) = given.as_deref().map(str::trim).filter(|g| !g.is_empty()) {
            let found = anchor(&mut tx, table, ctx.id, given).await?;
            anchors.insert(chain.into(), found.ok_or_else(|| AppError::field(chain, "invalid"))?);
        }
    }
    let audit = walk(&mut tx, "audit_log", "audit_chain_payload", ctx.id).await?;
    let postings = walk(&mut tx, "posting_chain", "posting_chain_payload", ctx.id).await?;
    let (records, changed) = contents(&mut tx, &ctx).await?;
    tx.commit().await?;
    let anchored = anchors.values().all(|a| a["matches"] == true);
    let ok = audit.broken.is_none() && postings.broken.is_none() && changed.is_empty() && anchored;
    let mut postings_out = postings.json();
    postings_out["records"] = json!(records);
    postings_out["changed_count"] = json!(changed.len());
    postings_out["changed"] = changed
        .iter()
        .take(20)
        .map(|(seq, kind, record, reason)| json!({ "seq": seq, "kind": kind, "record": record, "reason": reason }))
        .collect();
    ctx.audit(&st.db, "integrity.checked", json!({ "ok": ok })).await;
    Ok(Json(json!({
        "ok": ok, "checked_at": rfc3339(time::OffsetDateTime::now_utc()),
        "audit": audit.json(), "postings": postings_out, "anchors": anchors,
    })))
}
