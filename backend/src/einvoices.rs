//! E-invoice transmission (docs/E-INVOICING.md "Transmission"): issued documents handed to the e-invoicing provider
//! on request, on issue, in bulk and as retries of the automation run; checks on what the provider has not
//! finished; the archive of what was handed over; correcting a refused document and re-issuing an accepted one.
//!
//! The server holds no company key, so retries and checks run in `automation/run` (`automate`), which finds the
//! documents due through the plaintext `invoices.einvoice_status` and `einvoice_next_at` (`EInvoiceState::next_at`);
//! with the owner's grant, a provider's status webhook has the document it names checked at once (`receive`).

use axum::extract::{Path, State};
use axum::{Json, Router, routing::get, routing::post};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::company::{AspSettings, CompanyCtx, Role, load_asp, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::invoices::{self, Attempt, EInvoiceState, Line, Stored, Track};
use crate::registry::Rotated;
use crate::validate::{Errors, Input, Patch};
use crate::{AppState, asp, crypto, pint_ae, rfc3339};

pub const ROTATED: &[Rotated] = &[Rotated {
    column: "einvoice_archive.data",
    aad: "einvoice_archive",
    select: "SELECT id, data FROM einvoice_archive WHERE company_id = $1",
    update: "UPDATE einvoice_archive SET data = $2 WHERE id = $1",
}];

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/einvoices/submit", post(submit_many))
        .route("/api/companies/{cid}/invoices/{id}/einvoice", get(record_list))
        .route("/api/companies/{cid}/invoices/{id}/einvoice/correct", post(correct))
        .route("/api/companies/{cid}/invoices/{id}/reissue", post(reissue))
        .route("/api/companies/{cid}/einvoicing/webhook", get(get_hook).put(put_hook))
        .route("/api/companies/{cid}/einvoicing/registration", get(get_registration))
        .route("/api/companies/{cid}/einvoicing/registration/sync", post(sync_registration))
}

/// Settings → E-invoicing, "Registration at the provider" (docs/E-INVOICING.md "A-Cube"): the company as the provider
/// has it registered (A-Cube's legal entity: onboarding status, registry data, Peppol capabilities), read on request.
/// `{ "provider", "registration": null }` when the provider's API shows none.
async fn get_registration(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let s = load_asp(&st, &ctx).await?;
    // Compared with the company as its e-invoices name it today: a VAT group member's with the group's TRN.
    let profile = invoices::seller_on(&st, &ctx, invoices::today()).await?;
    let registration = crate::asp::registration(&st, &s, &profile).await?;
    Ok(Json(json!({ "provider": s.provider, "registration": registration })))
}

/// Has the provider publish the company's Peppol capabilities again (A-Cube's `sync`), e.g. once a change of
/// registered data is confirmed. Audited `einvoicing.capabilities_published`.
async fn sync_registration(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let s = load_asp(&st, &ctx).await?;
    let profile = invoices::seller_on(&st, &ctx, invoices::today()).await?;
    crate::asp::republish(&st, &s, &profile).await?;
    ctx.audit(&st.db, "einvoicing.capabilities_published", json!({ "provider": s.provider })).await;
    let registration = crate::asp::registration(&st, &s, &profile).await?;
    Ok(Json(json!({ "provider": s.provider, "registration": registration })))
}

/// Attempts kept on a document (the oldest go first).
const ATTEMPTS: usize = 20;
/// Documents one automation run hands over or checks.
const PER_RUN: i64 = 20;

// ---------------------------------------------------------------------------
// The archive: what was handed over, byte for byte, and what the provider answered
// ---------------------------------------------------------------------------

/// A sealed archive row: the XML submitted (`attempt`, previously `sent`), a provider answer (`status`) or
/// the Tax Data Document it reported (`tdd`), for the document with this UUID (BTAE-07; a corrected document
/// gets a new one).
#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct Entry {
    uuid: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    xml: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sha256: Option<String>,
    /// The specification it follows (its CustomizationID) and the version of the app that wrote it.
    #[serde(skip_serializing_if = "Option::is_none")]
    spec: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    generator: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    state: Option<EInvoiceState>,
}

impl Entry {
    fn document(uuid: Option<Uuid>, xml: &str) -> Self {
        let spec = xml.split_once("<cbc:CustomizationID>").and_then(|(_, r)| r.split_once('<')).map(|(v, _)| v.into());
        Self {
            uuid,
            sha256: Some(crate::crypto::hex(&crate::crypto::sha256(xml.as_bytes()))),
            xml: Some(xml.into()),
            spec,
            generator: Some(concat!("Fiscenvo ", env!("CARGO_PKG_VERSION")).into()),
            state: None,
        }
    }
}

async fn archive(st: &AppState, ctx: &CompanyCtx, invoice: Uuid, kind: &str, entry: &Entry) -> AppResult<()> {
    let id = Uuid::now_v7();
    // Under the company key's lock (`CompanyCtx::begin`): a key rotated while the provider was asked refuses the row,
    // which sealed with the retired key nothing could open again (nor rotate the key once more).
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query("INSERT INTO einvoice_archive (id, company_id, invoice_id, kind, data) VALUES ($1, $2, $3, $4, $5)")
        .bind(id)
        .bind(ctx.id)
        .bind(invoice)
        .bind(kind)
        .bind(seal_doc(&ctx.dek, "einvoice_archive", id, entry))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// A document's archive rows, oldest first. An empty list of kinds selects all of them.
async fn entries(
    st: &AppState,
    ctx: &CompanyCtx,
    invoice: Uuid,
    kinds: &[&str],
    record: Option<Uuid>,
) -> AppResult<Vec<(Uuid, String, OffsetDateTime, Entry)>> {
    let rows = sqlx::query(
        "SELECT id, kind, created_at, data FROM einvoice_archive WHERE company_id = $1 AND invoice_id = $2 \
         AND (cardinality($3::text[]) = 0 OR kind = ANY($3)) AND ($4::uuid IS NULL OR id = $4) ORDER BY created_at, id",
    )
    .bind(ctx.id)
    .bind(invoice)
    .bind(kinds)
    .bind(record)
    .fetch_all(&st.db)
    .await?;
    rows.iter()
        .map(|r| {
            let id: Uuid = r.get("id");
            let entry = open_doc(&ctx.dek, "einvoice_archive", id, &r.get::<Vec<u8>, _>("data"))?;
            Ok((id, r.get("kind"), r.get("created_at"), entry))
        })
        .collect()
}

/// The XML handed to the provider in the live environment for the document's current UUID, if it was.
async fn stored_xml(st: &AppState, ctx: &CompanyCtx, s: &Stored) -> AppResult<Option<String>> {
    let Some(uuid) = s.doc.uuid else { return Ok(None) };
    let sent = entries(st, ctx, s.id, &["sent", "attempt"], None).await?;
    Ok(sent.into_iter().rev().find(|(.., e)| e.uuid == Some(uuid)).and_then(|(.., e)| e.xml))
}

/// One exact version, including a refused predecessor of the invoice now on screen.
pub async fn archived_xml(st: &AppState, ctx: &CompanyCtx, invoice: Uuid, record: Uuid) -> AppResult<String> {
    entries(st, ctx, invoice, &["sent", "attempt"], Some(record))
        .await?
        .pop()
        .and_then(|(.., entry)| entry.xml)
        .ok_or_else(AppError::not_found)
}

async fn render_xml(st: &AppState, ctx: &CompanyCtx, s: &Stored) -> AppResult<String> {
    pint_ae::to_xml_with(s.number.as_deref().unwrap_or_default(), &s.doc, &attachments(st, ctx, s).await?)
}

/// The e-invoice XML of an issued document, for download, email and every hand-over: the exact copy handed to the
/// provider in the live environment, so a later change of the generator never changes what was sent (MD 243/2025
/// Art. 11 as replaced by MD 197/2026: retained and producible; MoF E-invoicing Guidelines §5.4: integrity), else
/// generated now. Documents handed over before the archive existed have no copy and are generated.
pub async fn xml(st: &AppState, ctx: &CompanyCtx, s: &Stored) -> AppResult<String> {
    // A sale our customer raised under self-billing: its e-invoice is the one the customer sent.
    if let Some(r) = &s.doc.raised_by_buyer {
        return crate::inbound::received_xml(st, ctx, r.inbound_id).await;
    }
    match stored_xml(st, ctx, s).await? {
        Some(x) => Ok(x),
        None => render_xml(st, ctx, s).await,
    }
}

/// The files an issued document's e-invoice embeds (IBG-24): the versions frozen on issue, checked against their
/// SHA-256, then its own PDF when asked for. Read for the company's e-invoice whoever generates it (the members
/// who attached them could see them).
async fn attachments(st: &AppState, ctx: &CompanyCtx, s: &Stored) -> AppResult<Vec<pint_ae::Attachment>> {
    let mut out = Vec::with_capacity(s.doc.embedded.len() + 1);
    for e in &s.doc.embedded {
        let missing = || {
            AppError::conflict("attachment_missing", format!("The attached file {} is no longer in Files", e.filename))
        };
        let (_, _, _, bytes) =
            crate::files::version_bytes(st, ctx, e.file_id, Some(e.version_id)).await.map_err(|_| missing())?;
        if crate::crypto::hex(&crate::crypto::sha256(&bytes)) != e.sha256 {
            return Err(missing());
        }
        out.push(pint_ae::Attachment { filename: e.filename.clone(), mime: e.mime.clone(), bytes });
    }
    if s.doc.input.embed_pdf {
        let bytes = crate::sales::invoice_pdf_bytes(st, ctx, s).await?;
        let filename = format!("{}.pdf", s.number.as_deref().unwrap_or("invoice"));
        out.push(pint_ae::Attachment { filename, mime: "application/pdf".into(), bytes });
    }
    Ok(out)
}

/// The archive of a document, newest last, without the XML itself (GET …/xml serves the copy that was sent).
async fn record_list(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    let s = invoices::load_any(&st, &ctx, id, false).await?;
    let rows = entries(&st, &ctx, s.id, &[], None).await?;
    // Keep the XML row immutable. Show it as sent only once a live answer for that UUID confirms hand-over.
    let taken: std::collections::HashSet<_> = rows
        .iter()
        .filter(|(.., e)| e.state.as_ref().is_some_and(|s| s.sent_at.is_some() || s.handed_over()))
        .filter_map(|(.., e)| e.uuid)
        .collect();
    Ok(Json(json!(
        rows.iter()
            .map(|(id, kind, at, e)| {
                let kind = if kind == "attempt" && e.uuid.is_some_and(|uuid| taken.contains(&uuid)) { "sent" } else { kind.as_str() };
                let mut row = json!({ "id": id, "kind": kind, "created_at": rfc3339(*at), "uuid": e.uuid,
                    "sha256": e.sha256, "spec": e.spec, "generator": e.generator, "bytes": e.xml.as_ref().map(String::len) });
                if let Some(s) = &e.state {
                    row["status"] = json!(s.status);
                    row["asp_ref"] = json!(s.asp_ref);
                    row["message"] = json!(s.message);
                    row["exchange"] = json!(s.exchange);
                    row["reporting"] = json!(s.reporting);
                }
                row
            })
            .collect::<Vec<_>>()
    )))
}

// ---------------------------------------------------------------------------
// Handing over and checking
// ---------------------------------------------------------------------------

/// Whether the document is an e-invoice the provider may take.
fn sendable(s: &Stored) -> AppResult<()> {
    if !s.issued() {
        return Err(AppError::conflict("conflict", "Issue the document before submitting it"));
    }
    if s.imported.is_some() {
        return Err(AppError::conflict("imported", "Documents brought over from another app are not e-invoiced here"));
    }
    if s.doc.b2c {
        return Err(invoices::not_einvoice());
    }
    if s.doc.excluded().is_some() {
        return Err(AppError::conflict(
            "excluded",
            "An excluded transaction (MD 243/2025 Art. 4) is not sent unless you choose to send it voluntarily",
        ));
    }
    if s.doc.raised_by_buyer.is_some() {
        return Err(AppError::conflict(
            "self_billed_by_buyer",
            "Your customer raised this document under self-billing and transmits it; it is not sent from here",
        ));
    }
    Ok(())
}

/// A predefined buyer endpoint (9900000097-99: deemed supplies, exports, reporting only): there is no buyer to
/// deliver to, only the FTA to report to (PINT AE; A-Cube: "accepted" then means processed).
fn reporting_only(s: &Stored) -> bool {
    let buyer = s.doc.customer.as_ref().map(|c| &c.data);
    s.kind != "self_billed"
        && buyer
            .and_then(|b| pint_ae::buyer_endpoint(&s.doc, b))
            .is_some_and(|(scheme, v)| scheme == pint_ae::EAS_UAE_TIN && v.starts_with("99000000"))
}

/// The answer was given by the provider and environment the company uses now (a document sent through another
/// one cannot be checked here). A state recorded before they were kept went to the simulator when its reference
/// says so, else to a provider of the company's: checked with the one set up now, as before.
fn same_service(e: &EInvoiceState, settings: &AspSettings) -> bool {
    // An address with or without its last slash is one address (`asp::feed` hashes it as typed).
    let at = |url: Option<String>| asp::feed(&AspSettings { endpoint_url: url, ..settings.clone() });
    let bare = settings.endpoint_url.as_deref().map(|u| u.trim_end_matches('/').to_string());
    let slash = bare.as_ref().map(|u| format!("{u}/"));
    if e.service.as_ref().is_some_and(|k| *k != asp::feed(settings) && *k != at(bare) && *k != at(slash)) {
        return false;
    }
    match &e.environment {
        Some(env) => e.provider.as_deref().is_none_or(|p| p == settings.provider) && env == asp::environment(settings),
        None => (e.env() == "sandbox") == (settings.provider == "sandbox"),
    }
}

/// The document went to a bridge at another address than the one set up now: the bridge may have moved, so it is asked
/// there and must name the document's UUID (`asp::status`).
fn moved(e: &EInvoiceState, settings: &AspSettings) -> bool {
    settings.provider == "http" && e.provider.as_deref() == Some("http") && !same_service(e, settings)
}

fn now() -> String {
    rfc3339(OffsetDateTime::now_utc())
}

/// A check updates one transmission. A new submission after a terminal refusal starts another one,
/// even with the same provider. Only the attempt history carries across to the new transmission.
fn merge(
    before: &EInvoiceState,
    mut a: EInvoiceState,
    settings: &AspSettings,
    submitted: bool,
    reporting_only: bool,
) -> EInvoiceState {
    let now = now();
    let same = !submitted && (same_service(before, settings) || moved(before, settings));
    a.service = Some(asp::feed(settings));
    a.provider = Some(settings.provider.clone());
    a.environment = Some(asp::environment(settings).into());
    a.updated_at = Some(now.clone());
    if reporting_only && a.status != "rejected" {
        a.exchange = Some(Track { status: "not_required".into(), ..Default::default() });
    }
    let (old_exchange, old_reporting) = if same { (&before.exchange, &before.reporting) } else { (&None, &None) };
    // The FTA took the tax data once: a later answer never takes that back, only its contradiction is noted.
    if let Some(old) = old_reporting.as_ref().filter(|_| before.reported())
        && let Some(new) = a.reporting.as_mut().filter(|t| t.status != "reported")
    {
        *new = Track { contradicted: Some(new.status.clone()), ..old.clone() };
    }
    for (new, old) in [(&mut a.exchange, old_exchange), (&mut a.reporting, old_reporting)] {
        if let Some(t) = new.as_mut() {
            let kept = old.as_ref().filter(|o| o.status == t.status);
            t.at = kept.and_then(|o| o.at.clone()).or(Some(now.clone()));
            t.reference = t.reference.take().or(kept.and_then(|o| o.reference.clone()));
        } else {
            *new = old.clone();
        }
    }
    if same {
        (a.sent_at, a.accepted_at) = (before.sent_at.clone(), before.accepted_at.clone());
    }
    let has_ref = a.asp_ref.as_deref().is_some_and(|r| !r.trim().is_empty());
    if a.sent_at.is_none() && has_ref && a.status != "rejected" {
        a.sent_at = Some(now.clone());
    }
    let delivered = a.exchange.as_ref().is_some_and(|t| ["accepted", "delivered"].contains(&t.status.as_str()));
    if a.accepted_at.is_none() && (a.status == "accepted" || delivered) {
        a.accepted_at = Some(now.clone());
    }
    a.attempts = before.attempts.clone();
    if submitted {
        a.attempts.push(Attempt { at: now, outcome: a.status.clone(), message: a.message.clone() });
    }
    let extra = a.attempts.len().saturating_sub(ATTEMPTS);
    a.attempts.drain(..extra);
    a
}

/// A hand-over the provider did not answer (unreachable, an unusable reply): queued for the automation run.
fn queued(before: &EInvoiceState, settings: &AspSettings, message: &str) -> EInvoiceState {
    let mut q = EInvoiceState {
        status: "queued".into(),
        message: Some(message.into()),
        updated_at: Some(now()),
        provider: Some(settings.provider.clone()),
        environment: Some(asp::environment(settings).into()),
        service: Some(asp::feed(settings)),
        attempts: before.attempts.clone(),
        ..Default::default()
    };
    q.attempts.push(Attempt { at: now(), outcome: "error".into(), message: Some(message.into()) });
    let extra = q.attempts.len().saturating_sub(ATTEMPTS);
    q.attempts.drain(..extra);
    q
}

/// Records the provider's answer about `s`. Archive live submissions and changed answers, plus any
/// Tax Data Document. A refusal alerts the owners and admins.
async fn record(
    st: &AppState,
    ctx: &CompanyCtx,
    s: &mut Stored,
    answer: EInvoiceState,
    settings: &AspSettings,
    submitted: bool,
    tdd: Option<String>,
) -> AppResult<()> {
    let before = s.doc.einvoice.clone();
    let state = merge(&before, answer, settings, submitted, reporting_only(s));
    // What the provider says about the document, without the times.
    let said = |e: &EInvoiceState| {
        let track =
            |t: &Option<Track>| t.as_ref().map(|t| (t.status.clone(), t.reference.clone(), t.contradicted.clone()));
        let at = (e.provider.clone(), e.environment.clone());
        (e.status.clone(), e.asp_ref.clone(), e.message.clone(), track(&e.exchange), track(&e.reporting), at)
    };
    // A check that tells nothing new (most of the automation run's) writes no new version and no amendment: only
    // its next check moves. Another answer recorded meanwhile wins, as `store_einvoice` decides.
    if !submitted && tdd.is_none() && said(&before) == said(&state) {
        let current = invoices::load_any(st, ctx, s.id, false).await?;
        if current.doc.einvoice != before {
            return Err(AppError::conflict("invoice_changed", "The e-invoice status changed meanwhile; reload it"));
        }
        let next = EInvoiceState { updated_at: state.updated_at.clone(), ..before }.next_at();
        // Only on the version read: a write since (an answer recorded, a correction) set its own next step.
        // The webhook's lookup too: documents handed over before it existed get it at their next check.
        sqlx::query(
            "UPDATE invoices SET einvoice_next_at = $3, einvoice_ref_hash = $5 \
             WHERE id = $1 AND company_id = $2 AND updated_at = $4",
        )
        .bind(s.id)
        .bind(ctx.id)
        .bind(next)
        .bind(current.updated_at)
        .bind(current.doc.einvoice.ref_hash().map(|h| h.to_vec()))
        .execute(&st.db)
        .await?;
        *s = current;
        return Ok(());
    }
    if state.env() == "live" {
        if submitted || said(&before) != said(&state) || before.env() != "live" {
            let answer = EInvoiceState { attempts: Vec::new(), ..state.clone() };
            archive(st, ctx, s.id, "status", &Entry { uuid: s.doc.uuid, state: Some(answer), ..Default::default() })
                .await?;
        }
        if let Some(tdd) = tdd {
            archive(st, ctx, s.id, "tdd", &Entry::document(s.doc.uuid, &tdd)).await?;
        }
    }
    let refused = ["rejected", "failed"].contains(&state.status.as_str()) && state.status != before.status;
    let live = state.env() == "live";
    invoices::store_einvoice(st, ctx, s, state).await?;
    if refused && live {
        // An email to the owners and admins (alerts.rs), and a bell notice while it stays refused.
        ctx.audit(&st.db, "einvoice.rejected", json!({ "invoice_id": s.id, "status": s.doc.einvoice.status })).await;
    }
    Ok(())
}

/// Hands an issued document to the provider: on request, on issue, in bulk and from the automation run. A lease
/// keeps two of them from sending one document at the same moment. A provider that does not answer leaves the
/// document queued, with the attempt logged, and the error is returned (`424 asp_error`).
pub async fn send(st: &AppState, ctx: &CompanyCtx, id: Uuid, settings: &AspSettings) -> AppResult<Stored> {
    let Some(lease) = crate::try_lock(&st.db, &format!("einvoice:{id}")).await? else {
        return Err(AppError::conflict("einvoice_busy", "This document is being sent right now"));
    };
    let out = send_held(st, ctx, id, settings, None).await;
    lease.release().await;
    out
}

/// [`send`] under its lease.
async fn send_held(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    settings: &AspSettings,
    corrected: Option<String>,
) -> AppResult<Stored> {
    ctx.require(Role::Accountant)?;
    let mut s = invoices::load_any(st, ctx, id, true).await?;
    sendable(&s)?;
    // A live transmission is final; a sandbox or test one is not a transmission, so the document goes once more
    // to a live provider, under the same number and UUID.
    let e = &s.doc.einvoice;
    if e.handed_over() && e.env() == "live" {
        return Err(AppError::conflict("conflict", "Already submitted"));
    }
    // A live refusal goes again only once nobody has the document and the provider is done with it (`correctable`).
    if e.env() == "live"
        && ["rejected", "failed"].contains(&e.status.as_str())
        && (!correctable(e) || fta_has(st, ctx, &s).await?)
    {
        return Err(AppError::conflict(
            "conflict",
            "The buyer or the FTA has this document, or the provider is still working on it: it is not sent again",
        ));
    }
    if e.handed_over() && e.env() == asp::environment(settings) {
        return Err(AppError::conflict(
            "conflict",
            "Already validated in this sandbox or test service: it goes again once a live provider is set up",
        ));
    }
    // An immediate refusal, a timeout or a key rotation during the request must not lose the exact
    // payload. Retries reuse it byte for byte. A correction has a fresh UUID and its own copy.
    let stored = stored_xml(st, ctx, &s).await?;
    // An earlier hand-over went unanswered, or its server stopped before it could note the answer (the copy is stored
    // first): the provider may hold it already (A-Cube looks further for it).
    let retry = stored.is_some() || e.attempts.iter().any(|a| a.outcome == "error");
    let xml = match stored {
        Some(frozen) => frozen,
        None => {
            let payload = match corrected {
                Some(attachment) => attachment,
                None => render_xml(st, ctx, &s).await?,
            };
            if asp::environment(settings) == "live" {
                archive(st, ctx, s.id, "attempt", &Entry::document(s.doc.uuid, &payload)).await?;
            }
            payload
        }
    };
    match asp::submit(st, settings, &xml, s.doc.uuid.unwrap_or_default(), retry).await {
        Ok(answer) => {
            let answer = match earlier_version(st, ctx, &s, &answer, settings).await? {
                // The new version was refused. Its XML remains an attempt.
                Some(r) => EInvoiceState {
                    status: "rejected".into(),
                    message: Some(format!("{} (reference {r})", asp::EARLIER)),
                    ..Default::default()
                },
                None => answer,
            };
            record(st, ctx, &mut s, answer, settings, true, None).await?;
            ctx.audit(&st.db, "einvoice.submitted", json!({ "invoice_id": id, "status": s.doc.einvoice.status })).await;
            Ok(s)
        }
        Err(AppError::Api { status, code: "asp_error", message }) => {
            let state = queued(&s.doc.einvoice, settings, &message);
            invoices::store_einvoice(st, ctx, &mut s, state).await?;
            ctx.audit(&st.db, "einvoice.queued", json!({ "invoice_id": id })).await;
            Err(AppError::Api { status, code: "asp_error", message })
        }
        Err(e) => Err(e),
    }
}

/// The provider's reference when it answered a hand-over with a document it took under an earlier UUID of this one
/// (a version since corrected): it still holds the number and filed nothing new. Flick answers a number it holds
/// with that document (`no_error`), and A-Cube's retry finds a document by its number: their references are their
/// own per document. The bridge took this version under its `Idempotency-Key` (the UUID), so a reference it reuses
/// across versions (the number, say) says nothing; it names another version's UUID itself (`asp::submit`).
async fn earlier_version(
    st: &AppState,
    ctx: &CompanyCtx,
    s: &Stored,
    answer: &EInvoiceState,
    settings: &AspSettings,
) -> AppResult<Option<String>> {
    if settings.provider == "http" {
        return Ok(None);
    }
    let Some(r) = answer.asp_ref.as_deref().map(str::trim).filter(|r| !r.is_empty()) else { return Ok(None) };
    let earlier = entries(st, ctx, s.id, &["status"], None).await?.into_iter().any(|(.., e)| {
        e.uuid != s.doc.uuid
            && e.state.as_ref().filter(|x| same_service(x, settings)).and_then(|x| x.asp_ref.as_deref()).map(str::trim)
                == Some(r)
    });
    Ok(earlier.then(|| r.to_string()))
}

/// Asks the provider about a document it took (Refresh, and the automation run), under the document's lease as
/// `send`: a check never lands between a hand-over or a correction and what they record.
pub async fn refresh(st: &AppState, ctx: &CompanyCtx, id: Uuid, settings: &AspSettings) -> AppResult<Stored> {
    let Some(lease) = crate::try_lock(&st.db, &format!("einvoice:{id}")).await? else {
        return Err(AppError::conflict("einvoice_busy", "This document is being sent or checked right now"));
    };
    let out = refresh_held(st, ctx, id, settings).await;
    lease.release().await;
    out
}

/// [`refresh`] under its lease.
async fn refresh_held(st: &AppState, ctx: &CompanyCtx, id: Uuid, settings: &AspSettings) -> AppResult<Stored> {
    ctx.require(Role::Accountant)?;
    let mut s = invoices::load_any(st, ctx, id, true).await?;
    let e = &s.doc.einvoice;
    let asp_ref = e.asp_ref.clone().filter(|r| !r.trim().is_empty());
    let asp_ref = asp_ref.ok_or_else(|| AppError::conflict("conflict", "Not submitted yet"))?;
    let moved = moved(e, settings);
    if !moved && !same_service(e, settings) {
        return Err(AppError::conflict(
            "provider_changed",
            "This document went through another provider or environment than the one set up now",
        ));
    }
    let reported = e.reported();
    let (answer, tdd) = asp::status(st, settings, &asp_ref, s.doc.uuid, !reported, moved).await?;
    record(st, ctx, &mut s, answer, settings, false, tdd).await?;
    Ok(s)
}

/// Documents handed over when issued: e-invoices only, never a consumer's simplified tax invoice, a document
/// brought over from another app or a transaction MD 243/2025 Art. 4(1)(a)-(j) as replaced by MD 269/2026 excludes.
pub fn auto(s: &Stored) -> bool {
    !s.doc.b2c && s.imported.is_none() && s.doc.excluded().is_none()
}

/// After issuing (`invoices::issue_in_series`): handed over at once when the company chose so (Settings →
/// E-invoicing, "Send e-invoices as soon as they are issued"), best effort: an unanswered hand-over queues the document for the automation
/// run, and issuing never fails because of the provider.
pub async fn on_issue(st: &AppState, ctx: &CompanyCtx, s: &mut Stored) {
    if !auto(s) {
        return;
    }
    let settings = match load_asp(st, ctx).await {
        Ok(a) if a.auto_submit && a.provider != "none" => a,
        _ => return,
    };
    match send(st, ctx, s.id, &settings).await {
        Ok(sent) => *s = sent,
        Err(e) => {
            tracing::info!("e-invoice {} not handed over on issue: {e:?}", s.id);
            if let Ok(now) = invoices::load_any(st, ctx, s.id, false).await {
                *s = now;
            }
        }
    }
}

/// The automation step (`registry::automate`): queued documents are handed over again, oldest first, then
/// documents the provider has not finished with are checked; at most `PER_RUN` a run. The first provider that does
/// not answer ends the run's hand-overs (each would wait for the same timeout): the provider's outage is the
/// documents' wait, and they go out once it answers (MoF E-invoicing Guidelines App. 3 §15.3).
pub async fn automate(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    if ctx.role < Role::Accountant {
        return Ok(json!({}));
    }
    let due: Vec<(Uuid, Option<String>)> = sqlx::query_as(
        "SELECT id, einvoice_status FROM invoices WHERE company_id = $1 AND einvoice_next_at <= now() \
         AND deleted_at IS NULL ORDER BY einvoice_status = 'queued' DESC, created_at LIMIT $2",
    )
    .bind(ctx.id)
    .bind(PER_RUN)
    .fetch_all(&st.db)
    .await?;
    let (mut submitted, mut checked, mut failed) = (0, 0, 0);
    let settings = if due.is_empty() { None } else { Some(load_asp(st, ctx).await?) };
    let Some(settings) = settings.filter(|a| a.provider != "none") else {
        return Ok(json!({ "submitted": 0, "checked": 0, "failed": 0 }));
    };
    let mut done = Vec::new();
    let mut down = false;
    for (id, status) in due {
        if status.as_deref() == Some("queued") {
            if down {
                continue;
            }
            match send(st, ctx, id, &settings).await {
                Ok(_) => submitted += 1,
                // Not an e-invoice to send (any more): it leaves the queue.
                Err(AppError::Api {
                    code: "excluded" | "not_einvoice" | "imported" | "self_billed_by_buyer", ..
                }) => {
                    sqlx::query("UPDATE invoices SET einvoice_next_at = NULL WHERE id = $1 AND company_id = $2")
                        .bind(id)
                        .bind(ctx.id)
                        .execute(&st.db)
                        .await?;
                    continue;
                }
                Err(e) => {
                    failed += 1;
                    down = matches!(e, AppError::Api { code: "asp_error", .. });
                    tracing::info!("queued e-invoice {id} not handed over: {e:?}");
                }
            }
        } else {
            match refresh(st, ctx, id, &settings).await {
                Ok(_) => checked += 1,
                Err(e) => {
                    failed += 1;
                    tracing::info!("e-invoice {id} not checked: {e:?}");
                }
            }
        }
        done.push(id);
    }
    // Whatever kept a document from moving on (another provider set up now, a busy lease, a refusal before the
    // provider was asked), it waits an hour rather than take every run's turn.
    sqlx::query(
        "UPDATE invoices SET einvoice_next_at = now() + interval '1 hour' \
         WHERE company_id = $1 AND id = ANY($2) AND einvoice_next_at <= now()",
    )
    .bind(ctx.id)
    .bind(&done)
    .execute(&st.db)
    .await?;
    Ok(json!({ "submitted": submitted, "checked": checked, "failed": failed }))
}

/// The bell's e-invoice notices (`/notifications`): documents the provider refused, those queued while it did not
/// answer, and those past their deadline without reaching a live provider (`invoices.einvoice_due`).
pub async fn bell(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    let (refused, queued, late): (i64, i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE einvoice_status IN ('rejected', 'failed')), \
                count(*) FILTER (WHERE einvoice_status = 'queued'), \
                count(*) FILTER (WHERE einvoice_due < $2) \
         FROM invoices WHERE company_id = $1 AND status = 'issued' AND deleted_at IS NULL",
    )
    .bind(ctx.id)
    .bind(invoices::today())
    .fetch_one(&st.db)
    .await?;
    Ok(json!({ "refused": refused, "queued": queued, "late": late }))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ManyIn {
    ids: Vec<Uuid>,
}

/// Several documents at once (the invoice list's "Submit e-invoices"), each as `send` does, with its outcome. The
/// first provider that does not answer skips the rest (`skipped`): they are sent again later.
async fn submit_many(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<ManyIn>) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut seen = std::collections::HashSet::new();
    let ids: Vec<Uuid> = req.ids.into_iter().filter(|i| seen.insert(*i)).collect();
    let mut e = Errors::default();
    match ids.len() {
        0 => e.add("ids", "required"),
        101.. => e.add("ids", "too_long"),
        _ => {}
    }
    e.finish()?;
    let settings = load_asp(&st, &ctx).await?;
    if settings.provider == "none" {
        return Err(AppError::conflict("conflict", "No e-invoicing provider is configured (Settings → E-invoicing)"));
    }
    let mut results = Vec::new();
    let mut down: Option<String> = None;
    for id in ids {
        if let Some(why) = &down {
            results.push(json!({ "id": id, "error": "skipped", "message": why }));
            continue;
        }
        match send(&st, &ctx, id, &settings).await {
            Ok(s) => results.push(json!({ "id": id, "status": s.doc.einvoice.status })),
            Err(AppError::Api { code, message, .. }) => {
                if code == "asp_error" {
                    down = Some(message.clone());
                }
                results.push(json!({ "id": id, "error": code, "message": message }));
            }
            Err(AppError::Validation(fields)) => {
                let fields: serde_json::Map<String, Value> = fields.into_iter().map(|(k, v)| (k, json!(v))).collect();
                results.push(json!({ "id": id, "error": "validation_failed", "fields": fields }));
            }
            Err(e) => return Err(e),
        }
    }
    Ok(Json(json!({ "results": results })))
}

// ---------------------------------------------------------------------------
// Corrections
// ---------------------------------------------------------------------------

/// A refused document that neither the buyer nor the FTA has and the provider is done with: the provider rejected
/// it, or its transmission failed before the buyer's side accepted it or the FTA took its tax data and neither track
/// is still under way (Flick keeps a document, and its number, until both have ended). It may be corrected under its
/// number, or sent again as it is; anything the buyer or the FTA has is corrected by a credit note.
fn correctable(e: &EInvoiceState) -> bool {
    let has = |t: &Option<Track>, states: &[&str]| t.as_ref().is_some_and(|t| states.contains(&t.status.as_str()));
    let refused = e.status == "rejected" || e.status == "failed";
    let running = e.status == "failed" && (has(&e.exchange, &["pending"]) || has(&e.reporting, &["pending"]));
    refused && !running && e.accepted_at.is_none() && !has(&e.exchange, &["delivered", "accepted"]) && !e.reported()
}

/// Whether any answer in the archive says that the FTA took this version of the document: also where a later answer
/// was recorded over it.
async fn fta_has(st: &AppState, ctx: &CompanyCtx, s: &Stored) -> AppResult<bool> {
    let answers = entries(st, ctx, s.id, &["status"], None).await?;
    Ok(answers
        .iter()
        .any(|(.., e)| e.uuid == s.doc.uuid && e.state.as_ref().is_some_and(|x| x.env() == "live" && x.reported())))
}

/// What a correction may change: the e-invoice data that is not an amount, a rate or a date (docs/E-INVOICING.md
/// "Correcting a refused e-invoice").
#[derive(Deserialize, Default)]
#[serde(default)]
struct CorrectIn {
    /// The document's lines as they are, with only their name, item type, HS code, service accounting code and GTIN
    /// changed.
    lines: Option<Vec<Line>>,
    purchase_order: Option<String>,
    buyer_reference: Option<String>,
    payment_means: Option<String>,
}

/// The first field of `given` that differs from `issued` beyond the ones a correction may change.
fn locked_field(issued: &Line, given: &Line) -> Option<String> {
    let mut g = given.clone();
    (g.name, g.item_type, g.hs_code, g.gtin) =
        (issued.name.clone(), issued.item_type.clone(), issued.hs_code.clone(), issued.gtin.clone());
    g.service_code = issued.service_code.clone();
    let (a, b) = (json!(issued), json!(g));
    let (a, b) = (a.as_object()?, b.as_object()?);
    a.keys().chain(b.keys()).find(|k| a.get(*k) != b.get(*k)).cloned()
}

/// Correct and resubmit (MD 243/2025 Art. 6(2)(d) covers errors the buyer received; this is for those it did
/// not): a refused e-invoice takes the seller's, the buyer's and the principal's details again from their records,
/// and the company's PINT AE release, with the e-invoice fields given here, under the same number, date and amounts and
/// a new UUID (BTAE-07), and is handed over again. The previous version stays in the amendment history and its XML in
/// the archive.
async fn correct(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Patch(req, cleared): Patch<CorrectIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let Some(lease) = crate::try_lock(&st.db, &format!("einvoice:{id}")).await? else {
        return Err(AppError::conflict("einvoice_busy", "This document is being sent right now"));
    };
    let out = correct_held(&st, &ctx, id, req, &cleared).await;
    lease.release().await;
    Ok(Json(out?.to_json(None)))
}

async fn correct_held(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    req: CorrectIn,
    cleared: &[String],
) -> AppResult<Stored> {
    let mut s = invoices::load_any(st, ctx, id, true).await?;
    sendable(&s)?;
    let settings = load_asp(st, ctx).await?;
    let e = &s.doc.einvoice;
    // A hand-over went unanswered and the refusal names no document of the provider's: it may hold this version, and a
    // corrected one would file the number twice. The same version goes again first (the provider knows it by its
    // UUID or number); only what it refuses once more is corrected.
    if correctable(e)
        && e.attempts.iter().any(|a| a.outcome == "error")
        && e.asp_ref.as_deref().is_none_or(|r| r.trim().is_empty())
        && (same_service(e, &settings) || moved(e, &settings))
    {
        s = send_held(st, ctx, id, &settings, None).await?;
    }
    if !correctable(&s.doc.einvoice) || fta_has(st, ctx, &s).await? {
        return Err(AppError::conflict(
            "not_correctable",
            "Only an e-invoice the provider refused before the buyer had it, and is done with, is corrected; otherwise \
             wait for the provider, or issue a credit note",
        ));
    }
    let before = s.doc.totals();
    let input = &mut s.doc.input;
    if let Some(lines) = req.lines {
        if lines.len() != input.lines.len() {
            return Err(AppError::field("lines", "as_issued"));
        }
        for (i, (issued, given)) in input.lines.iter_mut().zip(lines).enumerate() {
            if let Some(field) = locked_field(issued, &given) {
                return Err(AppError::field(format!("lines.{i}.{field}"), "as_issued"));
            }
            issued.name = given.name;
            issued.item_type = given.item_type.to_ascii_uppercase();
            issued.hs_code = given.hs_code.map(|h| h.replace(['.', ' '], ""));
            issued.service_code = given.service_code.map(|c| c.trim().to_string()).filter(|c| !c.is_empty());
            issued.gtin = given.gtin;
        }
    }
    if req.purchase_order.is_some() || cleared.iter().any(|k| k == "purchase_order") {
        input.purchase_order = req.purchase_order;
    }
    if req.buyer_reference.is_some() || cleared.iter().any(|k| k == "buyer_reference") {
        input.buyer_reference = req.buyer_reference;
    }
    if let Some(means) = req.payment_means {
        input.payment_means = means;
    }
    invoices::payment_fields(input); // as on issue: a deemed supply is paid by no means, and the UAE list's codes
    invoices::validate(input)?;
    let mut customer = crate::customers::of_document(&st.db, ctx, input.customer_id.unwrap_or_default()).await?;
    s.doc.principal = invoices::load_principal(st, ctx, s.doc.input.principal_id).await?;
    let mut seller = invoices::seller(st, ctx, &s).await?;
    let group = crate::vat_group::load(st, ctx).await?;
    let original = invoices::linked_original(st, ctx, &mut s.doc.input, true).await?;
    if invoices::group_sale(group.as_ref(), &seller, ctx.id, &s.doc.input, original.as_ref(), &mut customer)?
        != s.doc.intra_group
    {
        return Err(AppError::conflict(
            "group_treatment_changed",
            "The VAT group treatment changed. Credit and reissue the invoice.",
        ));
    }
    let payee = invoices::pay_into_virtual_account(st, ctx, &s, &mut seller).await?;
    s.doc.seller = Some(Box::new(seller));
    s.doc.customer = Some(customer);
    s.doc.supplier_bank = invoices::supplier_bank(st, ctx, &s).await?;
    // The release the company now chooses: often why the provider refused it.
    s.doc.pint_version = Some(crate::mandate::pint_version(st, ctx).await?.into());
    invoices::rc_refused(st, ctx, &s).await?;
    pint_ae::check(&s.doc)?;
    if json!(s.doc.totals()) != json!(before) {
        return Err(AppError::internal(format!("correcting {id} changed its totals")));
    }
    s.doc.uuid = Some(Uuid::new_v4());
    let attempts = std::mem::take(&mut s.doc.einvoice.attempts);
    s.doc.einvoice = EInvoiceState { attempts, updated_at: Some(now()), ..Default::default() };
    let mut tx = ctx.begin(&st.db).await?;
    crate::virtual_accounts::hold_payee(&mut tx, ctx, payee).await?;
    let corrected = if s.kind == "self_billed" {
        let expense = s
            .doc
            .expense_id
            .ok_or_else(|| AppError::conflict("self_billed_purchase", "The linked purchase is missing"))?;
        let attachment = xml(st, ctx, &s).await?;
        crate::expenses::correct_self_billed(st, &mut tx, ctx, expense, &attachment).await?;
        Some(attachment)
    } else {
        None
    };
    invoices::save_in(&mut tx, ctx, &mut [&mut s]).await?;
    ctx.audit_tx(&mut tx, "einvoice.corrected", json!({ "invoice_id": id })).await?;
    tx.commit().await?;
    invoices::touch_portals(st, ctx, &[&mut s]).await;
    if settings.provider == "none" {
        return Ok(s);
    }
    match send_held(st, ctx, id, &settings, corrected).await {
        Ok(sent) => Ok(sent),
        // Queued, or refused again: the corrected document says which.
        Err(AppError::Api { code: "asp_error", .. }) => invoices::load_any(st, ctx, id, false).await,
        Err(e) => Err(e),
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ReissueIn {
    /// Art. 61(1) of the VAT law; default A: the supply as invoiced is cancelled and invoiced anew, so goods return
    /// to stock with the credit note. Issued with the same goods, the new invoice takes over their first dispatch
    /// (`lots::on_paper`); with others they leave again with it. Default C for goods that left on a delivery
    /// note: they stay with the customer.
    reason_code: Option<String>,
    reason: Option<String>,
}

/// Credit and re-issue, for an invoice the buyer has (an accepted e-invoice cannot be corrected under its number):
/// a credit note for all of it, issued at once, which settles what is still owed on it, and a draft copy dated today
/// for the corrected invoice, linked both ways.
async fn reissue(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<ReissueIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    // Under the document's lease (as `send` and `correct`): two at once would credit the invoice twice.
    let Some(lease) = crate::try_lock(&st.db, &format!("einvoice:{id}")).await? else {
        return Err(AppError::conflict("einvoice_busy", "This document is being sent or re-issued right now"));
    };
    let out = reissue_held(&st, &ctx, id, req).await;
    lease.release().await;
    Ok(Json(out?))
}

async fn reissue_held(st: &AppState, ctx: &CompanyCtx, id: Uuid, req: ReissueIn) -> AppResult<Value> {
    let orig = invoices::load(st, ctx, id).await?;
    if !orig.issued() || orig.kind != "invoice" || orig.doc.reissued_as.is_some() {
        return Err(AppError::conflict(
            "conflict",
            "Only an issued invoice not re-issued yet can be credited and re-issued",
        ));
    }
    if orig.doc.input.reissue_blocked() {
        return Err(AppError::conflict(
            "linked_invoice",
            "This invoice sells an asset. Issue a credit note for the actual adjustment.",
        ));
    }
    let delivered = orig.doc.input.bills_deliveries();
    let reason_code = req.reason_code.unwrap_or_else(|| if delivered { "DL8.61.1.C" } else { "DL8.61.1.A" }.into());
    // Goods of a delivery note that came back are not invoiced again.
    if delivered && ["DL8.61.1.A", "DL8.61.1.D"].contains(&reason_code.as_str()) {
        return Err(AppError::field("reason_code", "invalid"));
    }
    // The copy bills the goods the invoice itself took out of stock, so the credit note must bring them back:
    // beside goods of a delivery note, which stay with the customer, one credit note cannot do both.
    if !["DL8.61.1.A", "DL8.61.1.D"].contains(&reason_code.as_str())
        && (orig.doc.dispatched_by.is_some()
            || crate::lots::movement_day(&orig, &crate::items::load_items(st, ctx).await?).is_some())
    {
        return Err(if delivered {
            AppError::conflict(
                "mixed_goods",
                "This invoice bills goods of a delivery note together with goods it took out of stock itself. Credit the \
                 delivered goods (reason C) and the others as returned (reason A), then bill both again",
            )
        } else {
            AppError::field("reason_code", "invalid")
        });
    }
    // Its credit note is issued at once: where this member's credit notes wait for approval, they go that way instead.
    if crate::approvals::needed(st, ctx, "credit_note", orig.doc.totals().tax_inclusive_aed).await? {
        return Err(AppError::conflict(
            "approval_required",
            "Credit notes need approval: create the credit note and issue it for approval, or ask an admin",
        ));
    }
    // The copy first, and the invoice marked as re-issued with it, before the credit note: were either refused after
    // the credit note, a retry would credit the invoice a second time.
    let mut input = orig.doc.input.clone();
    // What issuing found by itself it finds again on the replacement's date, if it still holds (`mandate::on_issue`).
    let evidenced = input.exclusion_evidence.as_deref().is_some_and(|e| !e.trim().is_empty());
    if match input.einvoice_excluded.as_deref() {
        Some("tax_group") => true,
        Some("non_taxable_individual") => !evidenced,
        _ => false,
    } {
        input.einvoice_excluded = None;
    }
    let today = invoices::today();
    (input.issue_date, input.due_date, input.supply_date) = (today.to_string(), None, None);
    input.issue_date_reason = None; // dated today: no other date to explain
    let old = &orig.doc.input;
    let rated_on = old.supply_date.as_deref().unwrap_or(&old.issue_date);
    // It bills the same supply, so it states its day (Executive Regulation Art. 59(1)(f)). Not a day of an earlier VAT return:
    // the credit note counts in today's, and until then that VAT would be declared twice; nor one whose return is approved
    // or where nothing can be booked any more. The draft then says which day it left off.
    let supplied = crate::validate::parse_date(rated_on).filter(|d| *d < today);
    let returns = crate::filings::settings(&st.db, ctx.id).await?;
    let registered = orig.doc.seller.as_ref().is_some_and(|s| s.vat_registered);
    // Without a filing calendar each month counts as a return of its own.
    let end = |d| match &returns {
        Some(s) => crate::filings::vat_period(s, d).end,
        None => crate::filings::last_of(crate::filings::month_index(d)),
    };
    let earlier = registered && supplied.is_some_and(|d| end(d) < today);
    let closed = earlier
        || crate::filings::is_locked(&st.db, ctx.id, supplied).await?
        || crate::filings::in_vat_return(&st.db, ctx.id, supplied.as_slice()).await?;
    let dropped = supplied.filter(|_| closed).map(|d| d.to_string());
    input.supply_date = supplied.filter(|_| !closed).map(|d| d.to_string());
    if input.supply_date.is_none() {
        // A summary invoice states its date of supply; the period it was for stays on the copy, for the reader.
        input.set_flag(pint_ae::FLAG_SUMMARY, false);
    }
    // Its goods came back with today's credit note: other ones, where the day they first left is closed, leave today.
    let left = crate::validate::parse_date(invoices::stock_day(&orig));
    let shut = crate::filings::locked_until(&st.db, ctx.id).await?;
    if input.lines.iter().any(|l| l.item_id.is_some()) && left.is_some_and(|day| shut.is_some_and(|until| day <= until))
    {
        input.stock_release_date = Some(today.to_string());
    }
    // The supply's rate stays, also where its day is left off (VAT Law Art. 69): the credit note takes back that much.
    let unchecked = match dropped {
        Some(_) => orig.doc.rate_unchecked,
        None => invoices::generated_rate(st, ctx, &mut input, Some(rated_on)).await?.1,
    };
    // A new invoice: a value archived since (a branch closed) gives way to that dimension's defaults (docs/DIMENSIONS.md).
    let dims = crate::dimensions::load(st, ctx).await?;
    input.lines.iter_mut().for_each(|l| crate::dimensions::without_archived(&dims, &mut l.dims));
    let (mut copy, customer) = invoices::insert_draft(st, ctx, input, false, None).await?;
    (copy.doc.replaces, copy.doc.rate_unchecked, copy.doc.supply_dropped) = (Some(id), unchecked, dropped);
    // The same export; its excise was deducted with the goods' own release, if at all.
    copy.doc.export_evidence = orig.doc.export_evidence.clone();
    if let Some(e) = &mut copy.doc.export_evidence {
        e.excise_deducted = false;
    }
    let mut tx = ctx.begin(&st.db).await?;
    invoices::save_in(&mut tx, ctx, &mut [&mut copy]).await?;
    crate::projects::copy_links(&mut tx, ctx, id, copy.id).await?;
    tx.commit().await?;
    if let Err(e) = reissued_as(st, ctx, id, Some(copy.id)).await {
        let _ = crate::trash::move_to_trash(st, ctx, "invoice", copy.id).await;
        return Err(e);
    }
    let issued = match invoices::credit_note_draft(st, ctx, id, None, Some(reason_code), req.reason, None).await {
        Ok((draft, _)) => {
            let issued = invoices::issue_one(st, ctx, draft.id).await;
            if issued.is_err() {
                let _ = crate::trash::move_to_trash(st, ctx, "invoice", draft.id).await;
            }
            issued
        }
        Err(e) => Err(e),
    };
    let credit_note = match issued {
        Ok(c) => c,
        Err(e) => {
            // Nothing is half done: the mark goes, the drafts go to the trash, and the reason the credit note was not
            // issued back. (A mark that cannot go keeps its copy: the credit note is then made by hand.)
            if reissued_as(st, ctx, id, None).await.is_ok() {
                let _ = crate::trash::move_to_trash(st, ctx, "invoice", copy.id).await;
            }
            return Err(e);
        }
    };
    ctx.audit(
        &st.db,
        "invoice.reissued",
        json!({ "invoice_id": id, "credit_note_id": credit_note.id, "draft_id": copy.id }),
    )
    .await;
    Ok(json!({ "credit_note": credit_note.to_json(None), "draft": copy.to_json(Some(&customer)) }))
}

/// Invoice `id` as it stands after its re-issues: the last issued copy (`InvoiceDoc::reissued_as`), itself while there is
/// none. A debit note charging its VAT is no copy: a note of the invoice takes that back with it.
pub(crate) fn last_issued(docs: &[Stored], id: Uuid) -> Uuid {
    let get = |id: Uuid| docs.iter().find(move |d| d.id == id);
    let (mut at, mut last) = (id, id);
    for _ in 0..docs.len() {
        let copy = get(at).and_then(|s| s.doc.reissued_as).and_then(get);
        let Some(copy) = copy.filter(|c| c.doc.input.debit_note.is_none()) else { break };
        at = copy.id;
        if copy.issued() {
            last = at;
        }
    }
    last
}

/// Records (or clears) the invoice's replacement. The invoice may be written meanwhile (a payment, a status check):
/// each try reloads it, and the last one's refusal is the error.
pub(crate) async fn reissued_as(st: &AppState, ctx: &CompanyCtx, id: Uuid, copy: Option<Uuid>) -> AppResult<()> {
    let mut tries = 1;
    loop {
        let mut o = invoices::load(st, ctx, id).await?;
        o.doc.reissued_as = copy;
        match invoices::save(st, ctx, &mut o).await {
            Err(AppError::Api { code: "invoice_changed", .. }) if tries < 3 => tries += 1,
            done => return done,
        }
    }
}

// ---------------------------------------------------------------------------
// Providers' status webhooks: which document to check now, with the owner's grant
// ---------------------------------------------------------------------------

/// Providers whose status webhooks are taken in.
const HOOK_PROVIDERS: [&str; 2] = ["flick", "acube"];

/// What a provider's webhook is used for: the event's id, the same on every retry, and the provider's reference of
/// the document. Nothing else in the body is believed: the status is asked from the provider.
#[derive(Debug, PartialEq)]
pub struct HookEvent {
    pub id: String,
    pub document: String,
}

/// Reads a webhook body of `provider`. Flick (`UAEWebhookPayload` of its UAE API reference): `id`,
/// `data.document_id`; a received document (`data.direction: incoming`) is left to the inbound feed. A-Cube (UAE
/// "Webhook Event Types"): `eventId`, `invoiceUuid` or `creditNoteUuid` (`documentId` in webhooks made before 20
/// November 2026); `*.inbound`, `document.received` and `legal_entity.*` events are not about a document sent.
pub fn hook_event(provider: &str, body: &[u8]) -> Option<HookEvent> {
    fn short(x: &Value) -> Option<&str> {
        x.as_str().map(str::trim).filter(|t| !t.is_empty() && t.len() <= 100)
    }
    let v: Value = serde_json::from_slice(body).ok()?;
    let (id, document) = match provider {
        "flick" if v["data"]["direction"] != "incoming" => (short(&v["id"])?, short(&v["data"]["document_id"])?),
        "acube" => {
            let kind = v["eventType"].as_str().unwrap_or_default();
            if kind.ends_with(".inbound") || kind == "document.received" || kind.starts_with("legal_entity") {
                return None;
            }
            let document = short(&v["invoiceUuid"]).or(short(&v["creditNoteUuid"])).or(short(&v["documentId"]))?;
            (short(&v["eventId"])?, document)
        }
        _ => return None,
    };
    Some(HookEvent { id: id.into(), document: document.into() })
}

/// `invoices.einvoice_ref_hash` of a provider's reference (`EInvoiceState::ref_hash`), as a webhook names it.
pub fn hook_ref(reference: &str) -> [u8; 32] {
    crypto::sha256(reference.trim().to_ascii_lowercase().as_bytes())
}

/// Whether `header` (`sha256=<hex>`) is the HMAC-SHA256 of the raw `body` under Flick's signing secret, compared in
/// constant time. Flick's reference does not say whether the key is the secret as shown (`whsec_…`) or the 256 bits it
/// encodes: either is taken.
pub fn flick_signed(secret: &str, body: &[u8], header: Option<&str>) -> bool {
    use hmac::{Hmac, KeyInit, Mac};
    let sig = header.and_then(|h| h.trim().strip_prefix("sha256="));
    let Some(sig) = sig.and_then(|h| data_encoding::HEXLOWER_PERMISSIVE.decode(h.as_bytes()).ok()) else {
        return false;
    };
    let decoded = secret.strip_prefix("whsec_").and_then(|s| data_encoding::BASE64URL_NOPAD.decode(s.as_bytes()).ok());
    [Some(secret.as_bytes().to_vec()), decoded].into_iter().flatten().any(|key| {
        let mut mac = <Hmac<sha2::Sha256> as KeyInit>::new_from_slice(&key).expect("any key length");
        mac.update(body);
        mac.verify_slice(&sig).is_ok()
    })
}

/// The header A-Cube's event destinations are told to carry the token in (`authType: header`, `authKey`).
pub const ACUBE_TOKEN_HEADER: &str = "x-auth-token";

/// Whether the request is the provider's: Flick's signature of the body, or A-Cube's shared token (it signs nothing
/// for its UAE service), compared in constant time.
fn hook_authentic(provider: &str, secret: &str, headers: &axum::http::HeaderMap, body: &[u8]) -> bool {
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    match provider {
        "flick" => flick_signed(secret, body, header("x-flick-signature")),
        _ => header(ACUBE_TOKEN_HEADER)
            .is_some_and(|t| crypto::ct_eq(&crypto::sha256(t.trim().as_bytes()), &crypto::sha256(secret.as_bytes()))),
    }
}

/// The provider's webhook secret is kept under PLUGIN_KEY (as plugins' webhook secrets): it is checked before the
/// company is opened.
fn secret_key(key: &crypto::Secret32, company: Uuid) -> crypto::Secret32 {
    crypto::hkdf32(key.as_slice(), company.as_bytes(), b"fiscenvo e-invoice webhook secret")
}
fn secret_aad(company: Uuid) -> Vec<u8> {
    format!("einvoice-hook:{company}").into_bytes()
}
/// The secret segment of the provider's webhook address, from PLUGIN_KEY and the grant: a new grant has a new one.
fn hook_path(key: &crypto::Secret32, provider: &str, token: Uuid) -> String {
    crate::plugins::jobs::hook_secret(key, format!("einvoice:{provider}:{token}").as_bytes())
}

pub fn public_routes() -> Router<AppState> {
    use axum::{body::Bytes, http::HeaderMap};
    let limit = || axum::extract::DefaultBodyLimit::max(64 * 1024);
    Router::new()
        .route(
            "/api/einvoice-hooks/flick/{id}/{secret}",
            post(|st: State<AppState>, Path(p): Path<(Uuid, String)>, h: HeaderMap, b: Bytes| {
                receive(st, "flick", p, h, b)
            })
            .layer(limit()),
        )
        .route(
            "/api/einvoice-hooks/acube/{id}/{secret}",
            post(|st: State<AppState>, Path(p): Path<(Uuid, String)>, h: HeaderMap, b: Bytes| {
                receive(st, "acube", p, h, b)
            })
            .layer(limit()),
        )
}

/// `POST /api/einvoice-hooks/{provider}/{company}/{secret}`: the provider's webhook. The address (a secret derived from
/// PLUGIN_KEY and the grant), then the signature or token are checked before the body is read; unknown or revoked
/// addresses get 404, a bad signature or token 401. An event seen before is answered and dropped. The document it
/// names (by the provider's reference, in this company only) is marked for the next automation run and checked at
/// once with the grant; the answer does not wait for it.
async fn receive(
    State(st): State<AppState>,
    provider: &'static str,
    (company, secret): (Uuid, String),
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> AppResult<axum::http::StatusCode> {
    use axum::http::StatusCode;
    let key = st.cfg.plugins.key.clone().ok_or_else(AppError::not_found)?;
    let (token, sealed): (Uuid, Option<Vec<u8>>) =
        sqlx::query_as("SELECT token_id, webhook_secret FROM einvoice_grants WHERE company_id = $1")
            .bind(company)
            .fetch_optional(&st.db)
            .await?
            .ok_or_else(AppError::not_found)?;
    if !crypto::ct_eq(secret.as_bytes(), hook_path(&key, provider, token).as_bytes()) {
        return Err(AppError::not_found());
    }
    // Only calls to the secret address count: the company id alone must not use up the provider's limit.
    st.guard.hit(&format!("einvoice-hook:{company}"), 120, 60).await?;
    let stored = sealed.and_then(|s| crypto::decrypt(&secret_key(&key, company), &secret_aad(company), &s).ok());
    if !stored.is_some_and(|s| hook_authentic(provider, &String::from_utf8_lossy(&s), &headers, &body)) {
        tracing::warn!(target: "security", "{provider} webhook for company {company}: bad or missing signature");
        return Err(AppError::unauthorized("invalid_signature"));
    }
    let Some(ev) = hook_event(provider, &body) else {
        tracing::info!("{provider} webhook for company {company}: no document sent named");
        return Ok(StatusCode::ACCEPTED);
    };
    // The event is taken and its document marked together: a retry is dropped only once the mark is made.
    let mut tx = crate::db::begin(&st.db).await?;
    let fresh = sqlx::query(
        "INSERT INTO einvoice_webhook_events (company_id, event_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
    )
    .bind(company)
    .bind(&ev.id)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        == 1;
    if !fresh {
        return Ok(StatusCode::OK);
    }
    // The mark is what lasts: if the check below cannot run (another writer holds the document, the provider is down,
    // the granting owner left), the next automation run asks.
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE invoices SET einvoice_next_at = now() WHERE company_id = $1 AND einvoice_ref_hash = $2 \
         AND status = 'issued' AND deleted_at IS NULL RETURNING id",
    )
    .bind(company)
    .bind(hook_ref(&ev.document).as_slice())
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    if ids.is_empty() {
        tracing::info!("{provider} webhook for company {company}: no document of this company");
    }
    if crate::registry::paused(&st.db, company).await? {
        return Ok(StatusCode::ACCEPTED); // marked above: asked once the company's automatic work is resumed
    }
    for id in ids {
        tokio::spawn(apply_hook(st.clone(), provider, company, id, ev.document.clone()));
    }
    Ok(StatusCode::ACCEPTED)
}

/// Checks the document a webhook named with the owner's grant, through [`refresh`] (under its lease; a busy one is
/// waited for a little), and only while the company still uses that provider and the document is the one the
/// provider holds under that reference.
async fn apply_hook(st: AppState, provider: &str, company: Uuid, id: Uuid, document: String) {
    let done = async {
        let ctx = crate::plugins::jobs::company_ctx(&st, crate::plugins::jobs::Grant::Einvoice, company).await?;
        let settings = load_asp(&st, &ctx).await?;
        let s = invoices::load_any(&st, &ctx, id, false).await?;
        if settings.provider != provider || s.doc.einvoice.ref_hash() != Some(hook_ref(&document)) {
            return Err(AppError::conflict("not_this_document", "Another document of the provider"));
        }
        for _ in 0..3 {
            match refresh(&st, &ctx, id, &settings).await {
                Err(AppError::Api { code: "einvoice_busy", .. }) => {
                    tokio::time::sleep(std::time::Duration::from_secs(5)).await
                }
                other => return other.map(|_| ()),
            }
        }
        Err(AppError::conflict("einvoice_busy", "busy"))
    }
    .await;
    if let Err(e) = done {
        let code = if let AppError::Api { code, .. } = e { code } else { "error" };
        tracing::info!("{provider} webhook for invoice {id}: not applied at once ({code})");
    }
}

/// Documents handed over before webhooks were taken in have no `invoices.einvoice_ref_hash` until their next check:
/// the owner turning them on (a session holding the key) indexes them all, so a webhook finds them at once. A document
/// written meanwhile keeps the index its own save set.
async fn index_refs(st: &AppState, ctx: &CompanyCtx) -> AppResult<u64> {
    let rows = sqlx::query(
        "SELECT id, kind, status, number, data, imported_cutover, created_at, updated_at FROM invoices \
         WHERE company_id = $1 AND einvoice_status IS NOT NULL AND einvoice_ref_hash IS NULL AND deleted_at IS NULL",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    let mut n = 0;
    for r in &rows {
        let s = invoices::decode(ctx, r)?;
        let Some(hash) = s.doc.einvoice.ref_hash() else { continue };
        n += sqlx::query(
            "UPDATE invoices SET einvoice_ref_hash = $3 WHERE id = $1 AND company_id = $2 AND updated_at = $4 \
             AND einvoice_ref_hash IS NULL",
        )
        .bind(s.id)
        .bind(ctx.id)
        .bind(hash.as_slice())
        .bind(s.updated_at)
        .execute(&st.db)
        .await?
        .rows_affected();
    }
    Ok(n)
}

/// The e-invoice webhook grant of `user`, who is leaving the company or stops being an owner (`team.rs`): only an owner
/// grants it (`put_hook`), so it is revoked with its token and sealed copy of the key, as it would be by hand. True when
/// there was one: the caller audits it and rotates the company key (revoking a member rotates it anyway).
pub(crate) async fn grantor_left(tx: &mut sqlx::PgConnection, company: Uuid, user: Uuid) -> AppResult<bool> {
    Ok(sqlx::query(
        "DELETE FROM api_tokens WHERE user_id = $2 AND id IN (SELECT token_id FROM einvoice_grants WHERE company_id = $1)",
    )
    .bind(company)
    .bind(user)
    .execute(tx)
    .await?
    .rows_affected()
        > 0)
}

/// Settings → E-invoicing, "Apply provider status at once": whether the grant exists, the provider's secret is set,
/// and (to owners and admins) the address to give the provider.
async fn hook_out(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    let row: Option<(Uuid, bool)> =
        sqlx::query_as("SELECT token_id, webhook_secret IS NOT NULL FROM einvoice_grants WHERE company_id = $1")
            .bind(ctx.id)
            .fetch_optional(&st.db)
            .await?;
    let provider = load_asp(st, ctx).await?.provider;
    let url = match (&row, &st.cfg.plugins.key) {
        (Some((token, _)), Some(key)) if ctx.role >= Role::Admin && HOOK_PROVIDERS.contains(&provider.as_str()) => {
            Some(format!(
                "{}/api/einvoice-hooks/{provider}/{}/{}",
                st.cfg.public_url,
                ctx.id,
                hook_path(key, &provider, *token)
            ))
        }
        _ => None,
    };
    Ok(json!({ "available": st.cfg.plugins.key.is_some(), "on": row.is_some(),
               "has_secret": row.is_some_and(|r| r.1), "url": url, "token_header": ACUBE_TOKEN_HEADER }))
}

async fn get_hook(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    Ok(Json(hook_out(&st, &ctx).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct HookIn {
    on: bool,
    /// Flick's signing secret or A-Cube's token (write-only), kept while `on`.
    secret: Option<String>,
}

/// Grants (or revokes) the server the company key for applying the provider's status webhooks at once. The owner's own
/// decision in a session of their own: never an admin, never an API token.
async fn put_hook(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<HookIn>) -> AppResult<Json<Value>> {
    if ctx.auth.token.is_some() {
        return Err(AppError::forbidden());
    }
    ctx.require(Role::Owner)?;
    let secret = req.secret.as_deref().map(str::trim).filter(|s| !s.is_empty());
    if secret.is_some_and(|s| !(16..=256).contains(&s.len()) || !s.bytes().all(|b| b.is_ascii_graphic())) {
        return Err(AppError::field("secret", "invalid"));
    }
    if req.on && !HOOK_PROVIDERS.contains(&load_asp(&st, &ctx).await?.provider.as_str()) {
        return Err(AppError::conflict(
            "webhooks_unsupported",
            "Only Flick's and A-Cube's status webhooks are taken in",
        ));
    }
    let had: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM einvoice_grants WHERE company_id = $1)")
        .bind(ctx.id)
        .fetch_one(&st.db)
        .await?;
    // Exclusive: this may rotate the key, and upgrading `begin`'s shared lock to `team::rotate`'s would deadlock.
    let mut tx = ctx.begin_exclusive(&st.db).await?;
    let rotated =
        crate::plugins::jobs::sync_company_grant(&mut tx, &st, &ctx, crate::plugins::jobs::Grant::Einvoice, req.on)
            .await?;
    if let (true, Some(secret)) = (req.on, secret) {
        let key = crate::plugins::jobs::plugin_key(&st)?;
        sqlx::query("UPDATE einvoice_grants SET webhook_secret = $2 WHERE company_id = $1")
            .bind(ctx.id)
            .bind(crypto::encrypt(&secret_key(key, ctx.id), &secret_aad(ctx.id), secret.as_bytes()))
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    let ctx = if rotated { CompanyCtx::load(&st, ctx.auth.clone(), ctx.id).await? } else { ctx };
    let indexed = if !had && req.on { index_refs(&st, &ctx).await? } else { 0 };
    match (had, req.on) {
        (false, true) => {
            ctx.audit(&st.db, "einvoice.webhook_granted", json!({ "secret": secret.is_some(), "indexed": indexed }))
                .await
        }
        (true, false) => ctx.audit(&st.db, "einvoice.webhook_revoked", json!({ "reason": "owner" })).await,
        (true, true) if secret.is_some() => ctx.audit(&st.db, "einvoice.webhook_secret_updated", json!({})).await,
        _ => {}
    }
    Ok(Json(hook_out(&st, &ctx).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(provider: &str, url: Option<&str>) -> AspSettings {
        AspSettings { provider: provider.into(), endpoint_url: url.map(str::to_string), ..Default::default() }
    }

    fn answer(status: &str, asp_ref: Option<&str>) -> EInvoiceState {
        EInvoiceState { status: status.into(), asp_ref: asp_ref.map(str::to_string), ..Default::default() }
    }

    #[test]
    fn sandbox_and_test_answers_are_not_sent() {
        let live = settings("flick", Some("https://ae.flick.example"));
        let sandbox = merge(
            &EInvoiceState::default(),
            answer("accepted", Some("SANDBOX-1")),
            &settings("sandbox", None),
            true,
            false,
        );
        assert_eq!((sandbox.env(), sandbox.handed_over(), sandbox.sent()), ("sandbox", true, false));
        let test = settings("acube", Some(asp::ACUBE_SANDBOX));
        let tested = merge(&EInvoiceState::default(), answer("accepted", Some("ac-1")), &test, true, false);
        assert_eq!((tested.env(), tested.sent()), ("test", false));
        let sent = merge(&sandbox, answer("submitted", Some("F-1")), &live, true, false);
        assert_eq!((sent.env(), sent.sent(), sent.attempts.len()), ("live", true, 2));
        assert!(!same_service(&sent, &settings("flick", Some("https://other.example"))));
        let mut other = live.clone();
        other.account = Some("different".into());
        assert!(!same_service(&sent, &other));
        // A bridge's address: its last slash says nothing, another host is a bridge that moved.
        let mut bridge = settings("http", Some("https://bridge.example/v1"));
        let taken = merge(&EInvoiceState::default(), answer("submitted", Some("B-1")), &bridge, true, false);
        for (url, same) in [("https://bridge.example/v1/", true), ("https://new.example/v1", false)] {
            bridge.endpoint_url = Some(url.into());
            assert_eq!((same_service(&taken, &bridge), moved(&taken, &bridge)), (same, !same), "{url}");
            let done = merge(&taken, answer("accepted", Some("B-1")), &bridge, false, false);
            assert_eq!(done.sent_at, taken.sent_at, "the same transmission");
            assert!(taken.sent_at.is_some() && same_service(&done, &bridge));
        }
        assert!(!moved(&sent, &settings("flick", Some("https://other.example"))) && !moved(&sent, &bridge));
        // States written before the environment was kept: the simulator's reference says sandbox.
        let old = EInvoiceState { status: "accepted".into(), asp_ref: Some("SANDBOX-x".into()), ..Default::default() };
        assert_eq!((old.env(), old.sent()), ("sandbox", false));
        let old = EInvoiceState { status: "submitted".into(), asp_ref: Some("ASP-1".into()), ..Default::default() };
        assert!(old.sent());
        // Such a state is checked with the provider set up now (A-Cube's test host too), never with the simulator.
        assert!(
            same_service(&old, &test) && same_service(&old, &live) && !same_service(&old, &settings("sandbox", None))
        );
        let simulated = EInvoiceState { asp_ref: Some("SANDBOX-x".into()), ..old.clone() };
        assert!(same_service(&simulated, &settings("sandbox", None)) && !same_service(&simulated, &test));
        assert!(!same_service(&sent, &test) && same_service(&tested, &test), "kept: only the same environment");
    }

    #[test]
    fn tracks_keep_what_the_provider_said_before() {
        let live = settings("acube", Some(asp::ACUBE_PRODUCTION));
        let mut a = answer("submitted", Some("ac-1"));
        a.exchange = Some(Track { status: "pending".into(), ..Default::default() });
        let first = merge(&EInvoiceState::default(), a, &live, true, false);
        assert!(first.sent_at.is_some() && first.accepted_at.is_none());
        let mut b = answer("accepted", Some("ac-1"));
        b.exchange = Some(Track { status: "accepted".into(), ..Default::default() });
        b.reporting = Some(Track { status: "reported".into(), reference: Some("R1".into()), ..Default::default() });
        let second = merge(&first, b, &live, false, false);
        assert_eq!(second.sent_at, first.sent_at, "taken once");
        assert!(second.accepted_at.is_some() && second.reporting.as_ref().unwrap().at.is_some());
        assert_eq!(second.attempts.len(), 1, "a check is not a hand-over");
        // A later answer silent about reporting keeps it.
        let third = merge(&second, answer("accepted", Some("ac-1")), &live, false, false);
        assert_eq!(third.reporting.as_ref().map(|r| r.reference.as_deref()), Some(Some("R1")));
        assert!(!correctable(&EInvoiceState { status: "failed".into(), ..third }), "the buyer had it");
        // The FTA took it: a later failure changes neither that nor its reference, and is told as a contradiction.
        let mut c = answer("failed", Some("ac-1"));
        c.exchange = Some(Track { status: "rejected".into(), ..Default::default() });
        c.reporting = Some(Track { status: "failed".into(), ..Default::default() });
        let mut reported = second.clone();
        reported.accepted_at = None;
        let refused = merge(&reported, c, &live, false, false);
        let r = refused.reporting.clone().unwrap();
        assert_eq!(
            (r.status.as_str(), r.reference.as_deref(), r.at),
            ("reported", Some("R1"), reported.reporting.unwrap().at)
        );
        assert_eq!(r.contradicted.as_deref(), Some("failed"));
        assert!(refused.accepted_at.is_none() && !correctable(&refused) && refused.sent());
        let mut again = answer("accepted", Some("ac-1"));
        again.reporting = Some(Track { status: "reported".into(), ..Default::default() });
        let again = merge(&refused, again, &live, false, false).reporting.unwrap();
        assert_eq!((again.reference.as_deref(), again.contradicted), (Some("R1"), None));
        // A predefined endpoint has no buyer to deliver to.
        let reported_only = merge(&EInvoiceState::default(), answer("submitted", Some("ac-2")), &live, true, true);
        assert_eq!(reported_only.exchange.unwrap().status, "not_required");
    }

    #[test]
    fn retries_after_terminal_refusal_start_a_new_transmission() {
        let live = settings("acube", Some(asp::ACUBE_PRODUCTION));
        let mut first = merge(&EInvoiceState::default(), answer("submitted", Some("first")), &live, true, false);
        first.sent_at = Some("2025-01-01T10:00:00Z".into());
        let mut rejection = answer("failed", Some("first"));
        rejection.exchange = Some(Track { status: "rejected".into(), ..Default::default() });
        let failed = merge(&first, rejection, &live, false, false);
        assert!(correctable(&failed));
        assert_eq!(failed.sent_at, first.sent_at);
        for previous in [failed.clone(), queued(&failed, &live, "offline")] {
            let retry = merge(&previous, answer("submitted", Some("second")), &live, true, false);
            assert_ne!(retry.sent_at, first.sent_at);
            assert_eq!(retry.sent_at, retry.updated_at);
            assert!(retry.exchange.is_none());
            assert_eq!(retry.attempts.len(), previous.attempts.len() + 1);
            let accepted = merge(&retry, answer("accepted", Some("second")), &live, false, false);
            assert_eq!(accepted.sent_at, retry.sent_at);
        }
    }

    #[test]
    fn queued_documents_wait_longer_after_each_failure() {
        let live = settings("http", Some("https://asp.example"));
        let mut q = queued(&EInvoiceState::default(), &live, "down");
        let pause = |q: &EInvoiceState| {
            let at =
                OffsetDateTime::parse(&q.attempts.last().unwrap().at, &time::format_description::well_known::Rfc3339);
            (q.next_at().unwrap() - at.unwrap()).whole_minutes()
        };
        assert_eq!(pause(&q), 5);
        let mut pauses = Vec::new();
        for _ in 0..8 {
            q = queued(&q, &live, "down");
            pauses.push(pause(&q));
        }
        assert_eq!(pauses, [10, 20, 40, 80, 160, 320, 360, 360]);
        for _ in 0..30 {
            q = queued(&q, &live, "down");
        }
        assert_eq!(q.attempts.len(), ATTEMPTS, "only the latest are kept");
        // Answered: not queued any more, and checked while the provider has not finished.
        let sent = merge(&q, answer("submitted", Some("A-1")), &live, true, false);
        let wait = (sent.next_at().unwrap() - OffsetDateTime::now_utc()).whole_minutes();
        assert!((9..=10).contains(&wait), "{wait}");
        assert_eq!(merge(&sent, answer("accepted", Some("A-1")), &live, false, false).next_at(), None);
        assert_eq!(merge(&q, answer("rejected", None), &live, true, false).next_at(), None);
        let sandbox = merge(&q, answer("submitted", Some("SANDBOX-1")), &settings("sandbox", None), true, false);
        assert_eq!(sandbox.next_at(), None, "the simulator is never asked again");
    }

    #[test]
    fn checks_space_out_and_stop_after_thirty_days() {
        let at = |days: i64, hours: i64| {
            rfc3339(OffsetDateTime::now_utc() - time::Duration::days(days) - time::Duration::hours(hours))
        };
        let state = |sent: String| EInvoiceState {
            status: "submitted".into(),
            asp_ref: Some("A-1".into()),
            updated_at: Some(at(0, 0)),
            sent_at: Some(sent),
            ..Default::default()
        };
        let wait = |s: &EInvoiceState| {
            let checked =
                OffsetDateTime::parse(s.updated_at.as_deref().unwrap(), &time::format_description::well_known::Rfc3339);
            s.next_at().map(|n| (n - checked.unwrap()).whole_minutes())
        };
        assert_eq!(wait(&state(at(0, 4))), Some(60), "a quarter of its age");
        assert_eq!(wait(&state(at(10, 0))), Some(720), "at most 12 hours");
        assert_eq!(wait(&state(at(30, 1))), None, "given up after 30 days");
    }

    #[test]
    fn a_correction_changes_only_the_einvoice_fields() {
        let issued = Line {
            description: "Work".into(),
            item_type: "G".into(),
            quantity: rust_decimal::Decimal::ONE,
            unit_price: rust_decimal::Decimal::TEN,
            tax_category: "S".into(),
            ..Default::default()
        };
        let fixed = Line {
            hs_code: Some("847130".into()),
            gtin: Some("12345678".into()),
            name: Some("PC".into()),
            ..issued.clone()
        };
        assert_eq!(locked_field(&issued, &fixed), None);
        let pricier = Line { unit_price: rust_decimal::Decimal::ONE_HUNDRED, ..fixed.clone() };
        assert_eq!(locked_field(&issued, &pricier).as_deref(), Some("unit_price"));
        let other_rate = Line { tax_category: "Z".into(), ..fixed };
        assert_eq!(locked_field(&issued, &other_rate).as_deref(), Some("tax_category"));
        let rejected = EInvoiceState { status: "rejected".into(), ..Default::default() };
        assert!(correctable(&rejected));
        assert!(!correctable(&EInvoiceState { accepted_at: Some(now()), ..rejected.clone() }));
        assert!(!correctable(&EInvoiceState { status: "accepted".into(), ..Default::default() }));
        let reported = Some(Track { status: "reported".into(), ..Default::default() });
        assert!(!correctable(&EInvoiceState { reporting: reported, ..rejected.clone() }), "the FTA has it");
        assert!(!correctable(&EInvoiceState::default()), "not sent: nothing was refused");
        // Flick: the FTA refused the tax data while the delivery still runs: the provider keeps the document (and its
        // number), and the buyer may yet have it. Once both tracks have ended without success it is done with.
        let track = |status: &str| Some(Track { status: status.into(), ..Default::default() });
        let failed = EInvoiceState { status: "failed".into(), reporting: track("failed"), ..Default::default() };
        assert!(!correctable(&EInvoiceState { exchange: track("pending"), ..failed.clone() }));
        assert!(!correctable(&EInvoiceState {
            exchange: track("rejected"),
            reporting: track("pending"),
            ..failed.clone()
        }));
        assert!(correctable(&EInvoiceState { exchange: track("rejected"), ..failed.clone() }));
        assert!(correctable(&EInvoiceState { exchange: track("not_required"), ..failed.clone() }));
        assert!(!correctable(&EInvoiceState { exchange: track("accepted"), ..failed }), "the buyer has it");
        // A rejection is final whatever a track said before it.
        assert!(correctable(&EInvoiceState { reporting: track("pending"), ..rejected }));
    }

    #[test]
    fn webhooks_name_a_document_and_nothing_else() {
        // Flick's documented payload: the event id and Flick's document id; the status in it is not used.
        let flick = br#"{"id":"evt_019534a1b7be72128c77685aafd41e2b","event":"document.completed","attempt":2,
            "data":{"document_id":"01A02885-b49b-7e49-a972-f76ed024bf03","document_identifier":"INV-1","direction":"outgoing","status":"completed"}}"#;
        let ev = hook_event("flick", flick).unwrap();
        assert_eq!(
            (ev.id.as_str(), ev.document.as_str()),
            ("evt_019534a1b7be72128c77685aafd41e2b", "01A02885-b49b-7e49-a972-f76ed024bf03")
        );
        // Matched however the provider writes it.
        assert_eq!(hook_ref(&ev.document), hook_ref(" 01a02885-B49B-7e49-a972-f76ed024bf03 "));
        let state =
            EInvoiceState { asp_ref: Some("01a02885-b49b-7e49-a972-f76ed024bf03".into()), ..Default::default() };
        assert_eq!(state.ref_hash(), Some(hook_ref(&ev.document)));
        assert_eq!(EInvoiceState { asp_ref: Some(" ".into()), ..Default::default() }.ref_hash(), None);
        let incoming = br#"{"id":"evt_1","data":{"document_id":"d","direction":"incoming"}}"#;
        assert_eq!(hook_event("flick", incoming), None, "received documents come through the inbound feed");
        // A-Cube: the current events, a credit note's, and the deprecated one; received documents and onboarding are not.
        let acube = |b: &str| hook_event("acube", b.as_bytes()).map(|e| (e.id, e.document));
        let pair = |a: &str, b: &str| Some((a.to_string(), b.to_string()));
        assert_eq!(
            acube(r#"{"eventId":"e1","eventType":"invoice.outbound","status":"accepted","invoiceUuid":"u1"}"#),
            pair("e1", "u1")
        );
        assert_eq!(
            acube(r#"{"eventId":"e2","eventType":"credit_note.outbound","status":"rejected","creditNoteUuid":"c1"}"#),
            pair("e2", "c1")
        );
        assert_eq!(
            acube(r#"{"eventId":"e3","eventType":"document.delivered","documentId":"d1","documentNumber":"INV-1"}"#),
            pair("e3", "d1")
        );
        for skipped in [
            r#"{"eventId":"e4","eventType":"invoice.inbound","status":"received","invoiceUuid":"u2"}"#,
            r#"{"eventId":"e5","eventType":"document.received","documentId":"d2"}"#,
            r#"{"eventId":"e6","eventType":"legal_entity.synchronized","legalEntityUuid":"l1"}"#,
            r#"{"eventType":"invoice.outbound","invoiceUuid":"u3"}"#,
            r#"{"eventId":"e7","eventType":"invoice.outbound"}"#,
            "not json",
        ] {
            assert_eq!(acube(skipped), None, "{skipped}");
        }
        assert_eq!(hook_event("http", flick), None, "the bridge sends no webhooks");
        let long = format!(r#"{{"id":"{}","data":{{"document_id":"d"}}}}"#, "x".repeat(101));
        assert_eq!(hook_event("flick", long.as_bytes()), None);
    }

    #[test]
    fn flick_signatures_cover_the_raw_body() {
        use hmac::{Hmac, KeyInit, Mac};
        let sign = |key: &[u8], body: &[u8]| {
            let mut mac = <Hmac<sha2::Sha256> as KeyInit>::new_from_slice(key).unwrap();
            mac.update(body);
            format!("sha256={}", crypto::hex(&mac.finalize().into_bytes()))
        };
        let secret = "whsec_3pQ7rTfWm2XkL9vNc5BdYh8JgZaE4sUw6yKnQxRtM1o";
        let body = br#"{"id":"evt_1","data":{"document_id":"d"}}"#;
        let as_shown = sign(secret.as_bytes(), body);
        assert!(flick_signed(secret, body, Some(&as_shown)));
        assert!(flick_signed(secret, body, Some(&as_shown.to_uppercase().replace("SHA256=", "sha256="))));
        let decoded = data_encoding::BASE64URL_NOPAD.decode(&secret.as_bytes()[6..]).unwrap();
        assert!(flick_signed(secret, body, Some(&sign(&decoded, body))), "the secret's 256 bits");
        assert!(!flick_signed(secret, br#"{"id":"evt_1","data":{"document_id":"e"}}"#, Some(&as_shown)), "tampered");
        assert!(!flick_signed("whsec_other", body, Some(&as_shown)), "another secret");
        assert!(!flick_signed(secret, body, None));
        assert!(!flick_signed(secret, body, Some(as_shown.trim_start_matches("sha256="))), "no scheme");
        assert!(!flick_signed(secret, body, Some("sha256=zz")));
    }
}
