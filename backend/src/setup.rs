//! The first-setup checklist (docs/OPERATIONS.md "First setup"). After creating a company its owner switches
//! each service on or skips it; skipped and unfinished steps stay on the dashboard until dismissed, and every
//! service stays in Settings. A step is done once its service is configured (read here from the service's own
//! data) or when an owner or admin marked it done (phone calls on the server's Twilio account, for one, need
//! nothing set). Owners and admins only; API tokens never reach it (`integrations::SESSION_ONLY`). Not
//! audited: it changes nothing but this list.
use std::collections::BTreeMap;

use axum::extract::State;
use axum::{Json, Router, routing::get};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;

use crate::AppState;
use crate::company::{CompanyCtx, Role, load_asp};
use crate::error::AppResult;
use crate::validate::{Errors, Input};

/// In the order the wizard shows them; `web/src/lib/setup.ts` keeps the same list.
pub const STEPS: &[&str] = &[
    "email",
    "einvoicing",
    "corrections",
    "ai",
    "payments",
    "phone",
    "messengers",
    "bank",
    "fx",
    "migrate",
    "crm",
    "uaepass",
    "team",
];
const MARKS: &[&str] = &["done", "skipped"];

/// `companies.setup`: what owners and admins marked, by step, and the dashboard reminder dismissed.
#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct Marks {
    steps: BTreeMap<String, String>,
    dismissed: bool,
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/setup", get(get_setup).put(put_setup))
        .route("/api/companies/{cid}/certification", get(certification))
}

/// Steps whose service is configured, read from the service's own data.
async fn configured(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<&'static str>> {
    let r = sqlx::query(
        "SELECT c.smtp_enc IS NOT NULL AS email, c.ai_enabled AS ai, c.calls_enc IS NOT NULL AS phone, \
                c.adjusting_entries_only AS corrections, \
                EXISTS (SELECT 1 FROM plugin_installs p WHERE p.company_id = c.id AND p.enabled \
                        AND 'payments.provider' = ANY(p.granted)) AS pay_plugin, \
                c.messenger_enabled OR EXISTS (SELECT 1 FROM messenger_bots b WHERE b.company_id = c.id) AS messengers, \
                EXISTS (SELECT 1 FROM bank_accounts a WHERE a.company_id = c.id) AS bank, c.fx_enc IS NOT NULL AS fx, \
                EXISTS (SELECT 1 FROM migration_records m WHERE m.company_id = c.id \
                        AND m.source IN ('zoho', 'qbo', 'xero', 'tally')) AS migrate, \
                EXISTS (SELECT 1 FROM customers k WHERE k.company_id = c.id AND k.deleted_at IS NULL) AS crm, \
                EXISTS (SELECT 1 FROM invitations i WHERE i.company_id = c.id) \
                  OR (SELECT count(*) FROM memberships m WHERE m.company_id = c.id) > 1 AS team \
         FROM companies c WHERE c.id = $1",
    )
    .bind(ctx.id)
    .fetch_one(&st.db)
    .await?;
    let pay = crate::payments::load_settings(st, ctx).await?;
    // A provider's live service only: the sandbox and test services transmit nothing (asp::environment).
    let asp = load_asp(st, ctx).await?;
    let on = [
        ("email", r.get("email")),
        ("einvoicing", asp.provider != "none" && crate::asp::environment(&asp) == "live"),
        // Corrections by adjusting entries only (FTA checklist 2.23): what the onboarding recommends a registrant.
        ("corrections", r.get("corrections")),
        ("ai", r.get("ai")),
        ("payments", (pay.provider == "stripe" && pay.secret_key.is_some()) || r.get::<bool, _>("pay_plugin")),
        ("phone", r.get("phone")),
        ("messengers", r.get("messengers")),
        ("bank", r.get("bank")),
        ("fx", r.get("fx")),
        ("migrate", r.get("migrate")),
        ("crm", r.get("crm")),
        ("uaepass", crate::uaepass::configured(st, ctx.id).await?),
        ("team", r.get("team")),
    ];
    Ok(on.into_iter().filter(|(_, yes)| *yes).map(|(step, _)| step).collect())
}

/// Each step's state: `done` (configured, or marked so), `skipped` or `todo`.
fn states(marks: &Marks, configured: &[&str]) -> Value {
    let state = |s: &str| {
        if configured.contains(&s) { "done" } else { marks.steps.get(s).map_or("todo", String::as_str) }
    };
    let steps: serde_json::Map<String, Value> = STEPS.iter().map(|s| (s.to_string(), json!(state(s)))).collect();
    json!({ "steps": steps, "dismissed": marks.dismissed })
}

fn parse(text: &str) -> Marks {
    serde_json::from_str(text).unwrap_or_default()
}

async fn get_setup(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let text: String =
        sqlx::query_scalar("SELECT setup::text FROM companies WHERE id = $1").bind(ctx.id).fetch_one(&st.db).await?;
    Ok(Json(states(&parse(&text), &configured(&st, &ctx).await?)))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SetupIn {
    step: Option<String>,
    /// `done`, `skipped`, or `todo` to clear the mark.
    state: Option<String>,
    dismissed: Option<bool>,
}

async fn put_setup(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<SetupIn>) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let mut e = Errors::default();
    if req.step.is_none() && req.dismissed.is_none() {
        e.add("step", "required");
    }
    if let Some(step) = &req.step {
        if !STEPS.contains(&step.as_str()) {
            e.add("step", "invalid");
        }
        match req.state.as_deref() {
            None => e.add("state", "required"),
            Some(s) if s != "todo" && !MARKS.contains(&s) => e.add("state", "invalid"),
            _ => {}
        }
    }
    e.finish()?;
    // Read, change and write under the row lock, so two admins marking steps at once both count.
    let mut tx = crate::db::begin(&st.db).await?;
    let text: String = sqlx::query_scalar("SELECT setup::text FROM companies WHERE id = $1 FOR UPDATE")
        .bind(ctx.id)
        .fetch_one(&mut *tx)
        .await?;
    let mut marks = parse(&text);
    if let (Some(step), Some(state)) = (req.step, req.state) {
        if state == "todo" {
            marks.steps.remove(&step);
        } else {
            marks.steps.insert(step, state);
        }
    }
    if let Some(d) = req.dismissed {
        marks.dismissed = d;
    }
    sqlx::query("UPDATE companies SET setup = $2::jsonb WHERE id = $1")
        .bind(ctx.id)
        .bind(json!(marks).to_string())
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Json(states(&marks, &configured(&st, &ctx).await?)))
}

/// What the running configuration shows of the FTA's software requirements (docs/fta/checklist.md; B100): each item
/// met or not, with what to do. `conforming` only when every item is met: corrections by adjusting entries off can never
/// show a conforming configuration (checklist 2.23).
async fn certification(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let r = sqlx::query(
        "SELECT c.adjusting_entries_only, c.vat_period_months IS NOT NULL AS calendar, c.books_closed_until, \
                EXISTS (SELECT 1 FROM audit_log a WHERE a.company_id = c.id AND a.action = 'data.exported' \
                        AND a.details->>'format' = 'full' AND a.created_at > now() - interval '31 days') AS backup \
         FROM companies c WHERE c.id = $1",
    )
    .bind(ctx.id)
    .fetch_one(&st.db)
    .await?;
    let profile = ctx.profile(&st.db).await?;
    let sha = tokio::task::spawn_blocking(crate::version::binary_sha256).await.ok().flatten();
    let vendor = st.cfg.fta_vendor_name.is_some() && st.cfg.fta_registration.is_some();
    let closed: Option<time::Date> = r.get("books_closed_until");
    let items = [
        ("adjusting_entries_only", r.get::<bool, _>("adjusting_entries_only"), "/accounting?tab=settings"),
        // Settings → Preferences shows which build runs (About) and the key that signs return files.
        ("official_build", crate::version::official() && sha.is_some(), "/settings?tab=preferences"),
        ("vendor_metadata", vendor, "/settings?tab=preferences"),
        ("tax_calendar", r.get::<bool, _>("calendar"), "/settings?tab=tax"),
        ("trn", !profile.vat_registered || profile.trn.is_some(), "/settings?tab=company"),
        ("recent_backup", r.get::<bool, _>("backup"), "/settings?tab=data"),
        ("books_closed", closed.is_some(), "/accounting?tab=close"),
    ];
    let out: Vec<Value> = items
        .iter()
        .map(|(key, ok, href)| json!({ "key": key, "ok": ok, "href": format!("/c/{}{href}", ctx.id) }))
        .collect();
    Ok(Json(json!({
        "items": out, "conforming": items.iter().all(|(_, ok, _)| *ok),
        "build": { "product": crate::version::product(), "official": crate::version::official(), "binary_sha256": sha },
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_wins_over_marks_and_unknown_marks_are_todo() {
        let marks = parse(r#"{"steps": {"phone": "skipped", "email": "skipped", "team": "done"}, "dismissed": true}"#);
        let out = states(&marks, &["email"]);
        assert_eq!(out["steps"]["email"], "done", "configured since it was skipped");
        assert_eq!((out["steps"]["phone"].as_str(), out["steps"]["team"].as_str()), (Some("skipped"), Some("done")));
        assert_eq!(out["steps"]["ai"], "todo");
        assert_eq!(out["steps"].as_object().unwrap().len(), STEPS.len());
        assert_eq!(out["dismissed"], true);
        assert!(!parse("not json").dismissed && parse("{}").steps.is_empty());
    }
}
