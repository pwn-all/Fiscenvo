//! Team access: invitations, revocation, re-grants, key rotation, recovery keys and the audit log.
//!
//! Access is cryptographic: a member can read company data only if the company key is sealed to
//! their public key. Revoking a member deletes their sealed copy and rotates the company key, so
//! even a copy kept from an old backup stops matching current data.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::delete, routing::get, routing::post};
use futures_util::TryStreamExt;
use serde::Deserialize;
use serde_json::json;
use sqlx::{PgConnection, Row};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::auth::{self, Auth, ReqMeta};
use crate::company::{CompanyCtx, CompanyProfile, Role, member_aad, open_doc, recovery_aad, token_aad};
use crate::crypto::{self, Secret32};
use crate::error::{AppError, AppResult};
use crate::validate::{Errors, Input, is_email};
use crate::{AppState, rfc3339};

const INVITE_DAYS: i64 = 7;
/// Invitations of one company a day.
const INVITES_A_DAY: u32 = 200;
/// Invitation letters to one mailbox a day, from all companies together.
const INVITES_TO_ONE_A_DAY: u32 = 10;

fn invite_aad(id: Uuid, version: i32) -> Vec<u8> {
    format!("invite:{id}:{version}").into_bytes()
}

fn invite_key(token: &[u8]) -> Secret32 {
    crypto::hkdf32(token, b"", b"einv/invite/v1")
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/members", get(list))
        .route("/api/companies/{cid}/members/{uid}", delete(revoke))
        .route("/api/companies/{cid}/members/{uid}/role", axum::routing::put(change_role))
        .route("/api/companies/{cid}/members/{uid}/until", axum::routing::put(set_until))
        .route("/api/companies/{cid}/members/{uid}/regrant", post(regrant))
        .route("/api/companies/{cid}/members/{uid}/require-password-change", post(require_password_change))
        .route("/api/companies/{cid}/invitations", post(invite))
        .route("/api/companies/{cid}/invitations/{id}", delete(cancel_invite))
        .route("/api/invitations/accept", post(accept))
        .route("/api/companies/{cid}/rotate-key", post(rotate_key))
        .route("/api/companies/{cid}/recovery-key", post(new_recovery_key))
        .route("/api/companies/{cid}/audit", get(audit_log))
        .route("/api/companies/{cid}/audit/export", get(audit_export))
        .route("/api/companies/{cid}/audit/amendments", get(crate::revisions::amendments))
}

/// Unauthenticated: lets an invitee see what they are joining before signing up.
pub fn public_routes() -> Router<AppState> {
    Router::new().route("/api/invitations/preview", post(preview))
}

async fn list(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<serde_json::Value>> {
    let members = sqlx::query(
        "SELECT u.id, u.name, u.email, m.role, m.created_at, m.wrapped_dek IS NOT NULL AS has_key, m.access::text AS access, \
                u.password_change_required, m.valid_until, m.auditor FROM memberships m JOIN users u ON u.id = m.user_id \
         WHERE m.company_id = $1 AND (m.valid_until IS NULL OR m.valid_until > now()) ORDER BY m.created_at",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    // Pickers everywhere need the names; the rest is the team area's (`access.rs`).
    if !ctx.reaches(crate::access::Area::Team, false) {
        let names =
            members.iter().map(|r| json!({ "user_id": r.get::<Uuid, _>("id"), "name": r.get::<String, _>("name") }));
        return Ok(Json(json!({ "members": names.collect::<Vec<_>>(), "invitations": [] })));
    }
    let invitations = if ctx.role >= Role::Admin {
        sqlx::query(
            "SELECT i.id, i.email, i.role, i.expires_at, i.valid_until, i.auditor, u.name AS invited_by FROM invitations i \
             JOIN users u ON u.id = i.invited_by WHERE i.company_id = $1 AND i.expires_at > now() ORDER BY i.created_at",
        )
        .bind(ctx.id)
        .fetch_all(&st.db)
        .await?
    } else {
        Vec::new()
    };
    Ok(Json(json!({
        "members": members.iter().map(|r| json!({
            "user_id": r.get::<Uuid, _>("id"), "name": r.get::<String, _>("name"), "email": r.get::<String, _>("email"),
            "role": r.get::<String, _>("role"), "joined_at": rfc3339(r.get("created_at")), "has_key": r.get::<bool, _>("has_key"),
            "access": Role::parse(r.get("role")).and_then(|role| crate::access::limits(role, r.get("access")).ok()),
            "password_change_required": r.get::<bool, _>("password_change_required"),
            "valid_until": r.get::<Option<OffsetDateTime>, _>("valid_until").map(rfc3339), "auditor": r.get::<bool, _>("auditor"),
        })).collect::<Vec<_>>(),
        "invitations": invitations.iter().map(|r| json!({
            "id": r.get::<Uuid, _>("id"), "email": r.get::<String, _>("email"), "role": r.get::<String, _>("role"),
            "invited_by": r.get::<String, _>("invited_by"), "expires_at": rfc3339(r.get("expires_at")),
            "valid_until": r.get::<Option<OffsetDateTime>, _>("valid_until").map(rfc3339), "auditor": r.get::<bool, _>("auditor"),
        })).collect::<Vec<_>>(),
    })))
}

/// Owners manage everyone; admins manage accountants and viewers only.
pub(crate) fn can_manage(actor: Role, target: Role) -> bool {
    actor == Role::Owner || (actor == Role::Admin && target < Role::Admin)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct InviteIn {
    email: String,
    role: String,
    /// The last day (UAE time) of the membership, `YYYY-MM-DD`; none: until revoked (B161).
    valid_until: Option<String>,
    /// An auditor: an accountant who reads every area and the audit log and changes nothing; needs `valid_until`.
    auditor: bool,
}

/// The most a membership's end date may lie ahead.
const MEMBERSHIP_MAX_DAYS: i64 = 5 * 366;

/// The end of the UAE day `last`: when a membership valid until then ends.
fn end_of_day(last: time::Date) -> OffsetDateTime {
    last.next_day().unwrap_or(last).midnight().assume_offset(time::macros::offset!(+4)).to_offset(time::UtcOffset::UTC)
}

/// When a membership with this last day ends; none: when it is revoked.
fn ends(last: Option<&str>, auditor: bool, e: &mut Errors) -> Option<OffsetDateTime> {
    let today = crate::invoices::today();
    let Some(last) = last.map(str::trim).filter(|d| !d.is_empty()) else {
        if auditor {
            e.add("valid_until", "required"); // an auditor's access is always for a time
        }
        return None;
    };
    match crate::validate::parse_date(last) {
        None => e.add("valid_until", "invalid_date"),
        Some(d) if d < today || d > today + Duration::days(MEMBERSHIP_MAX_DAYS) => e.add("valid_until", "out_of_range"),
        Some(d) => return Some(end_of_day(d)),
    }
    None
}

/// The limit key of the letters to one mailbox over all companies: `name+anything@` reaches `name@`. A hash, as an address
/// invited is nobody's account yet.
fn invite_mailbox(email: &str) -> String {
    let (name, domain) = email.rsplit_once('@').unwrap_or((email, ""));
    let name = name.split('+').next().unwrap_or(name);
    format!("invite-to:{}", crypto::hex(&crypto::sha256(format!("{name}@{domain}").as_bytes())))
}

/// The company key is encrypted with a key derived from a random token. Only the token's hash is
/// stored; the token itself travels in the invite link's URL fragment.
async fn invite(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<InviteIn>) -> AppResult<Response> {
    ctx.require(Role::Admin)?;
    let email = req.email.to_lowercase();
    let mut e = Errors::default();
    if !is_email(&email) {
        e.add("email", "invalid_email");
    }
    let role = Role::parse(&req.role).filter(|r| *r != Role::Owner);
    if role.is_none() || (req.auditor && role != Some(Role::Accountant)) {
        e.add("role", "invalid"); // an auditor is an accountant that only reads
    }
    let valid_until = ends(req.valid_until.as_deref(), req.auditor, &mut e);
    e.finish()?;
    let role = role.unwrap();
    if !can_manage(ctx.role, role) {
        return Err(AppError::forbidden());
    }
    let already: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM memberships m JOIN users u ON u.id = m.user_id WHERE m.company_id = $1 AND u.email = $2)",
    )
    .bind(ctx.id)
    .bind(&email)
    .fetch_one(&st.db)
    .await?;
    if already {
        return Err(AppError::conflict("conflict", "This person is already a member"));
    }
    // The letter goes out through the operator's server, whose reputation every company shares: no bulk mail.
    st.guard.hit(&format!("invite-email:{}", ctx.id), INVITES_A_DAY, 86_400).await?;

    let token: [u8; 32] = crypto::random_bytes();
    let id = Uuid::now_v7();
    let expires_at = OffsetDateTime::now_utc() + Duration::days(INVITE_DAYS);
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query(
        "INSERT INTO invitations (id, company_id, email, role, token_hash, wrapped_dek, key_version, invited_by, expires_at, \
         valid_until, auditor) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(&email)
    .bind(role.as_str())
    .bind(crypto::sha256(&token).as_slice())
    .bind(crypto::encrypt(&invite_key(&token), &invite_aad(id, ctx.key_version), ctx.dek.as_ref()))
    .bind(ctx.key_version)
    .bind(ctx.auth.user_id)
    .bind(expires_at)
    .bind(valid_until)
    .bind(req.auditor)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let until = valid_until.map(rfc3339);
    let details = json!({ "email": email, "role": role.as_str(), "auditor": req.auditor, "valid_until": until });
    ctx.audit(&st.db, "member.invited", details).await;
    // Above the address's own limit the invitation stands without its letter: whoever fills an address up from other
    // companies floods nobody and keeps nobody from being invited (the inviter passes the link on).
    let emailed =
        st.mailer.is_some() && st.guard.hit(&invite_mailbox(&email), INVITES_TO_ONE_A_DAY, 86_400).await.is_ok() && {
            let company = ctx.profile(&st.db).await?;
            let link = format!("{}/invite#{}", st.cfg.public_url, crypto::b64u(&token));
            let (subject, body) = crate::mail::invitation(company.display_name(), &ctx.auth.name, role.as_str(), &link);
            let letter = crate::mail::Outgoing::from_company(&ctx, &company, email.clone(), subject, body);
            crate::mail::send_later_full(st.mailer.clone(), letter)
        };
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "invitation": { "id": id, "email": email, "role": role.as_str(), "invited_by": ctx.auth.name, "expires_at": rfc3339(expires_at),
                            "valid_until": until, "auditor": req.auditor },
            "token": crypto::b64u(&token),
            "emailed": emailed,
        })),
    )
        .into_response())
}

async fn cancel_invite(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Admin)?;
    let mut tx = crate::db::begin(&st.db).await?;
    let role: Option<String> =
        sqlx::query_scalar("DELETE FROM invitations WHERE id = $1 AND company_id = $2 RETURNING role")
            .bind(id)
            .bind(ctx.id)
            .fetch_optional(&mut *tx)
            .await?;
    let role = role.and_then(|r| Role::parse(&r)).ok_or_else(AppError::not_found)?;
    if !can_manage(ctx.role, role) {
        return Err(AppError::forbidden()); // dropping `tx` rolls the delete back
    }
    tx.commit().await?;
    ctx.audit(&st.db, "member.invitation_cancelled", json!({ "role": role.as_str() })).await;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct TokenIn {
    token: String,
}

struct OpenInvite {
    id: Uuid,
    company_id: Uuid,
    email: String,
    role: String,
    key_version: i32,
    invited_by: String,
    expires_at: OffsetDateTime,
    valid_until: Option<OffsetDateTime>,
    auditor: bool,
    dek: Secret32,
}

async fn open_invite(st: &AppState, token: &str) -> AppResult<OpenInvite> {
    let token = crypto::b64u_decode(token).filter(|t| t.len() == 32).ok_or_else(AppError::not_found)?;
    let r = sqlx::query(
        "SELECT i.id, i.company_id, i.email, i.role, i.wrapped_dek, i.key_version, i.expires_at, i.valid_until, i.auditor, \
                u.name AS invited_by \
         FROM invitations i JOIN users u ON u.id = i.invited_by WHERE i.token_hash = $1 AND i.expires_at > now() \
         AND (i.valid_until IS NULL OR i.valid_until > now())", // the access it offers has ended already
    )
    .bind(crypto::sha256(&token).as_slice())
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(AppError::not_found)?;
    let id: Uuid = r.get("id");
    let key_version: i32 = r.get("key_version");
    let dek = crypto::decrypt_key(
        &invite_key(&token),
        &invite_aad(id, key_version),
        r.get::<Vec<u8>, _>("wrapped_dek").as_slice(),
    )?;
    Ok(OpenInvite {
        id,
        company_id: r.get("company_id"),
        email: r.get("email"),
        role: r.get("role"),
        key_version,
        invited_by: r.get("invited_by"),
        expires_at: r.get("expires_at"),
        valid_until: r.get("valid_until"),
        auditor: r.get("auditor"),
        dek,
    })
}

/// Whether `token` opens a pending invitation sent to `email`.
pub(crate) async fn invited(st: &AppState, token: Option<&str>, email: &str) -> bool {
    let Some(token) = token else { return false };
    open_invite(st, token).await.is_ok_and(|i| i.email == email)
}

async fn preview(
    State(st): State<AppState>,
    meta: ReqMeta,
    Input(req): Input<TokenIn>,
) -> AppResult<Json<serde_json::Value>> {
    st.guard.hit(&format!("invite:{}", meta.network()), 30, 900).await?;
    let inv = open_invite(&st, &req.token).await?;
    let data: Vec<u8> =
        sqlx::query_scalar("SELECT data FROM companies WHERE id = $1").bind(inv.company_id).fetch_one(&st.db).await?;
    let profile: CompanyProfile = open_doc(&inv.dek, "companies", inv.company_id, &data)?;
    Ok(Json(json!({
        "company_name": profile.display_name(), "email": inv.email, "role": inv.role,
        "invited_by": inv.invited_by, "expires_at": rfc3339(inv.expires_at),
        "valid_until": inv.valid_until.map(rfc3339), "auditor": inv.auditor,
    })))
}

async fn accept(
    State(st): State<AppState>,
    auth: Auth,
    Input(req): Input<TokenIn>,
) -> AppResult<Json<serde_json::Value>> {
    st.guard.hit(&format!("invite-accept:{}", auth.user_id), 20, 900).await?;
    crate::passkeys::require_verified_email(&st, auth.user_id).await?;
    let inv = open_invite(&st, &req.token).await?;
    if inv.email != auth.email {
        return Err(AppError::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "This invitation was sent to a different email address",
        ));
    }
    let mut tx = crate::db::begin(&st.db).await?;
    // Claim the invitation in this transaction: one cancelled since it was read grants nothing.
    sqlx::query("DELETE FROM invitations WHERE id = $1 AND expires_at > now() RETURNING id")
        .bind(inv.id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(AppError::not_found)?;
    let version: i32 = sqlx::query_scalar("SELECT key_version FROM companies WHERE id = $1 FOR KEY SHARE")
        .bind(inv.company_id)
        .fetch_one(&mut *tx)
        .await?;
    if version != inv.key_version {
        return Err(AppError::conflict("conflict", "This invitation is no longer valid, ask for a new one"));
    }
    let wrapped = crypto::seal(&auth.public_key, &member_aad(inv.company_id, auth.user_id, version), inv.dek.as_ref())?;
    let added = sqlx::query(
        "INSERT INTO memberships (company_id, user_id, role, wrapped_dek, valid_until, auditor) \
         VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT DO NOTHING",
    )
    .bind(inv.company_id)
    .bind(auth.user_id)
    .bind(&inv.role)
    .bind(wrapped)
    .bind(inv.valid_until)
    .bind(inv.auditor)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    if added.rows_affected() == 0 {
        return Err(AppError::conflict("conflict", "You are already a member of this company"));
    }
    crate::audit(
        &st.db,
        Some(inv.company_id),
        Some(auth.user_id),
        "member.joined",
        json!({ "role": inv.role, "auditor": inv.auditor, "valid_until": inv.valid_until.map(rfc3339) }),
        &auth.ip,
    )
    .await;
    Ok(Json(json!({ "company_id": inv.company_id })))
}

#[derive(Deserialize)]
struct RoleIn {
    role: String,
    password: String,
}

/// Owners change a member's role. No self-promotion. The last owner cannot be demoted (`409 last_owner`). The
/// member's area restrictions that still lower the new role stay (`access::revalidate`); nothing is granted by a
/// role change. The company key is not rotated (the member already holds it); revoking a member still rotates it.
async fn change_role(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, uid)): Path<(Uuid, Uuid)>,
    Input(req): Input<RoleIn>,
) -> AppResult<Json<serde_json::Value>> {
    ctx.require(Role::Owner)?;
    auth::confirm_password(&st, ctx.auth.user_id, &req.password).await?;
    let new = Role::parse(&req.role).ok_or_else(|| AppError::field("role", "invalid"))?;
    let mut tx = crate::db::begin(&st.db).await?;
    // Locked first, as revocation does: two owners stepping down at once are counted one after the other.
    sqlx::query("SELECT 1 FROM companies WHERE id = $1 FOR UPDATE").bind(ctx.id).execute(&mut *tx).await?;
    let current: Option<(String, String)> =
        sqlx::query_as("SELECT role, access::text FROM memberships WHERE company_id = $1 AND user_id = $2")
            .bind(ctx.id)
            .bind(uid)
            .fetch_optional(&mut *tx)
            .await?;
    let (current, stored) = current.ok_or_else(AppError::not_found)?;
    let current = Role::parse(&current).ok_or_else(AppError::not_found)?;
    if uid == ctx.auth.user_id && new > current {
        return Err(AppError::forbidden());
    }
    if current == Role::Owner && new != Role::Owner {
        let owners: i64 =
            sqlx::query_scalar("SELECT count(*) FROM memberships WHERE company_id = $1 AND role = 'owner'")
                .bind(ctx.id)
                .fetch_one(&mut *tx)
                .await?;
        if owners <= 1 {
            return Err(AppError::conflict(
                "last_owner",
                "The company needs another owner before this one can step down",
            ));
        }
    }
    let access = crate::access::revalidate(new, crate::access::limits(current, &stored)?);
    // A new role makes an auditor a member like any other of that role; their end date stays, except for an owner, whose
    // access never ends on its own (a company must not lose its last owner to a date).
    sqlx::query(
        "UPDATE memberships SET role = $3, access = $4::jsonb, auditor = false, \
         valid_until = CASE WHEN $3 = 'owner' THEN NULL ELSE valid_until END WHERE company_id = $1 AND user_id = $2",
    )
    .bind(ctx.id)
    .bind(uid)
    .bind(new.as_str())
    .bind(json!(access).to_string())
    .execute(&mut *tx)
    .await?;
    // An owner's own grants go when they stop being one: the e-invoice webhook grant is an owner's decision.
    let revoked = new != Role::Owner && crate::einvoices::grantor_left(&mut tx, ctx.id, uid).await?;
    if revoked {
        rotate(&mut tx, &ctx).await?;
    }
    tx.commit().await?;
    ctx.audit(&st.db, "member.role_changed", json!({ "user_id": uid, "role": new.as_str() })).await;
    if revoked {
        ctx.audit(&st.db, "einvoice.webhook_revoked", json!({ "reason": "owner_left", "user_id": uid })).await;
    }
    Ok(Json(json!({ "user_id": uid, "role": new.as_str() })))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct UntilIn {
    /// As in `InviteIn`.
    valid_until: Option<String>,
}

/// Moves the day a member's access ends, or lifts it (B161): by whoever could invite them, never for oneself or an owner.
async fn set_until(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, uid)): Path<(Uuid, Uuid)>,
    Input(req): Input<UntilIn>,
) -> AppResult<Json<serde_json::Value>> {
    ctx.require(Role::Admin)?;
    let mut tx = crate::db::begin(&st.db).await?;
    // A membership past its end is no longer one (`expire`): it is invited again.
    let member: Option<(String, bool)> = sqlx::query_as(
        "SELECT role, auditor FROM memberships WHERE company_id = $1 AND user_id = $2 \
         AND (valid_until IS NULL OR valid_until > now()) FOR UPDATE",
    )
    .bind(ctx.id)
    .bind(uid)
    .fetch_optional(&mut *tx)
    .await?;
    let (role, auditor) = member.ok_or_else(AppError::not_found)?;
    let role = Role::parse(&role).ok_or_else(AppError::not_found)?;
    if uid == ctx.auth.user_id || role == Role::Owner || !can_manage(ctx.role, role) {
        return Err(AppError::forbidden());
    }
    let mut e = Errors::default();
    let until = ends(req.valid_until.as_deref(), auditor, &mut e);
    e.finish()?;
    sqlx::query("UPDATE memberships SET valid_until = $3 WHERE company_id = $1 AND user_id = $2")
        .bind(ctx.id)
        .bind(uid)
        .bind(until)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let out = json!({ "user_id": uid, "valid_until": until.map(rfc3339) });
    ctx.audit(&st.db, "member.until_changed", out.clone()).await;
    Ok(Json(out))
}

async fn revoke(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, uid)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Admin)?;
    if uid == ctx.auth.user_id {
        return Err(AppError::bad_request("You cannot revoke your own access"));
    }
    let mut tx = crate::db::begin(&st.db).await?;
    // Locked first, as the rotation below does: a token the member creates meanwhile either commits before
    // its grant is deleted here or waits and finds the key rotated, never gets the new key.
    sqlx::query("SELECT 1 FROM companies WHERE id = $1 FOR UPDATE").bind(ctx.id).execute(&mut *tx).await?;
    let role: Option<String> =
        sqlx::query_scalar("DELETE FROM memberships WHERE company_id = $1 AND user_id = $2 RETURNING role")
            .bind(ctx.id)
            .bind(uid)
            .fetch_optional(&mut *tx)
            .await?;
    let role = role.and_then(|r| Role::parse(&r)).ok_or_else(AppError::not_found)?;
    if !can_manage(ctx.role, role) {
        return Err(AppError::forbidden()); // dropping `tx` rolls the delete back
    }
    // Their tokens lose this company too (and disappear when it was the last one).
    sqlx::query(
        "DELETE FROM token_company_keys WHERE company_id = $1 \
         AND token_id IN (SELECT id FROM api_tokens WHERE user_id = $2)",
    )
    .bind(ctx.id)
    .bind(uid)
    .execute(&mut *tx)
    .await?;
    // Nor their employee record: self-service (people.rs, attendance.rs) does not come back with a new invitation.
    sqlx::query("UPDATE employees SET user_id = NULL WHERE company_id = $1 AND user_id = $2")
        .bind(ctx.id)
        .bind(uid)
        .execute(&mut *tx)
        .await?;
    let webhooks = crate::einvoices::grantor_left(&mut tx, ctx.id, uid).await?;
    crate::integrations::drop_orphans(&mut tx).await?;
    let version = rotate(&mut tx, &ctx).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "member.revoked", json!({ "user_id": uid, "role": role.as_str(), "key_version": version })).await;
    if webhooks {
        ctx.audit(&st.db, "einvoice.webhook_revoked", json!({ "reason": "owner_left", "user_id": uid })).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Makes a member change their password at their next sign-in, e.g. after a suspected compromise (FTA checklist
/// 2.14). The password is the account's: their sessions end now, and until they choose a new password their
/// sessions reach only the password change and sign-out (`auth::authenticate`). Their API tokens, connectors,
/// messenger links and plugin grants lose this company for good, as when a member is revoked; those of other
/// companies are those companies' admins' to judge (docs/SECURITY-MODEL.md "Passwords"). The change itself
/// re-wraps their key material as any password change does.
async fn require_password_change(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, uid)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Admin)?;
    if uid == ctx.auth.user_id {
        return Err(AppError::bad_request("Change your own password in Settings → Security"));
    }
    let role: Option<String> =
        sqlx::query_scalar("SELECT role FROM memberships WHERE company_id = $1 AND user_id = $2")
            .bind(ctx.id)
            .bind(uid)
            .fetch_optional(&st.db)
            .await?;
    let role = role.and_then(|r| Role::parse(&r)).ok_or_else(AppError::not_found)?;
    if !can_manage(ctx.role, role) {
        return Err(AppError::forbidden());
    }
    let mut tx = crate::db::begin(&st.db).await?;
    // Locked first, as `revoke` does: a token the member grants this company meanwhile commits first, or waits.
    sqlx::query("SELECT 1 FROM companies WHERE id = $1 FOR UPDATE").bind(ctx.id).execute(&mut *tx).await?;
    sqlx::query("UPDATE users SET password_change_required = true WHERE id = $1").bind(uid).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM sessions WHERE user_id = $1").bind(uid).execute(&mut *tx).await?;
    sqlx::query(
        "DELETE FROM token_company_keys WHERE company_id = $1 \
         AND token_id IN (SELECT id FROM api_tokens WHERE user_id = $2)",
    )
    .bind(ctx.id)
    .bind(uid)
    .execute(&mut *tx)
    .await?;
    let webhooks = crate::einvoices::grantor_left(&mut tx, ctx.id, uid).await?;
    crate::integrations::drop_orphans(&mut tx).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "member.password_change_required", json!({ "user_id": uid, "role": role.as_str() })).await;
    if webhooks {
        ctx.audit(&st.db, "einvoice.webhook_revoked", json!({ "reason": "password_change", "user_id": uid })).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Seals the company key to a member's current public key (e.g. after they recovered their account).
async fn regrant(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, uid)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Admin)?;
    let mut tx = ctx.begin(&st.db).await?;
    // FOR SHARE: a reset or recovery of the member waits, so the key is sealed to their current public key.
    let public: Vec<u8> = sqlx::query_scalar(
        "SELECT u.public_key FROM memberships m JOIN users u ON u.id = m.user_id \
         WHERE m.company_id = $1 AND m.user_id = $2 FOR SHARE OF u",
    )
    .bind(ctx.id)
    .bind(uid)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(AppError::not_found)?;
    let public: [u8; 32] = public.try_into().map_err(|_| AppError::internal("bad public key length"))?;
    sqlx::query("UPDATE memberships SET wrapped_dek = $3 WHERE company_id = $1 AND user_id = $2")
        .bind(ctx.id)
        .bind(uid)
        .bind(crypto::seal(&public, &member_aad(ctx.id, uid, ctx.key_version), ctx.dek.as_ref())?)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "member.regranted", json!({ "user_id": uid })).await;
    Ok(StatusCode::NO_CONTENT)
}

/// Ends the memberships past their `valid_until` (B161; `only`: that member of that company, when their request found
/// it ended): as a revocation, their tokens and their employee link go with it, and since the server holds no company
/// key, the key rotates at the next owner's or admin's visit (`companies.rotate_requested`, `automation/run`).
pub async fn expire(db: &sqlx::PgPool, only: Option<(Uuid, Uuid)>) -> AppResult<u64> {
    let due: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT company_id, user_id FROM memberships WHERE valid_until <= now() \
         AND ($1::uuid IS NULL OR (company_id = $1 AND user_id = $2)) ORDER BY company_id",
    )
    .bind(only.map(|o| o.0))
    .bind(only.map(|o| o.1))
    .fetch_all(db)
    .await?;
    let mut ended = 0;
    for (company, user) in due {
        let mut tx = crate::db::begin(db).await?;
        // Locked first, as `revoke` does: a token the member creates meanwhile commits before its grant goes, or waits.
        sqlx::query("SELECT 1 FROM companies WHERE id = $1 FOR UPDATE").bind(company).execute(&mut *tx).await?;
        let role: Option<String> = sqlx::query_scalar(
            "DELETE FROM memberships WHERE company_id = $1 AND user_id = $2 AND valid_until <= now() RETURNING role",
        )
        .bind(company)
        .bind(user)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(role) = role else { continue }; // ended by another request meanwhile
        sqlx::query(
            "DELETE FROM token_company_keys WHERE company_id = $1 \
             AND token_id IN (SELECT id FROM api_tokens WHERE user_id = $2)",
        )
        .bind(company)
        .bind(user)
        .execute(&mut *tx)
        .await?;
        sqlx::query("UPDATE employees SET user_id = NULL WHERE company_id = $1 AND user_id = $2")
            .bind(company)
            .bind(user)
            .execute(&mut *tx)
            .await?;
        crate::integrations::drop_orphans(&mut tx).await?;
        sqlx::query("UPDATE companies SET rotate_requested = true WHERE id = $1")
            .bind(company)
            .execute(&mut *tx)
            .await?;
        crate::audit_tx(
            &mut tx,
            Some(company),
            Some(user),
            "member.expired",
            json!({ "user_id": user, "role": role }),
            "",
        )
        .await?;
        tx.commit().await?;
        ended += 1;
    }
    Ok(ended)
}

fn reencrypt(old: &[u8; 32], new: &[u8; 32], aad: &str, data: &[u8]) -> AppResult<Vec<u8>> {
    Ok(crypto::encrypt(new, aad.as_bytes(), &crypto::decrypt(old, aad.as_bytes(), data)?))
}

/// Bytes of sealed values a rotation holds at a time.
const ROTATE_BATCH: i64 = 8 << 20;

/// How many of the next values (id, size) a rotation reads at once: up to `ROTATE_BATCH` bytes, and at least one.
fn batch_len(sizes: &[(Uuid, i32)]) -> usize {
    let mut bytes = 0;
    let fits = sizes.iter().take_while(|(_, size)| {
        bytes += i64::from(*size);
        bytes <= ROTATE_BATCH
    });
    fits.count().max(1)
}

/// Replaces the company key: re-encrypts every record, re-seals it to the remaining members, their
/// tokens and the recovery key, and drops pending invitations (they carry the old key).
// shortcut: re-encrypts everything in one transaction; fine for SME volumes, batch it for very large tenants.
pub(crate) async fn rotate(tx: &mut PgConnection, ctx: &CompanyCtx) -> AppResult<i32> {
    crate::db::may_rest(tx, "10min").await?;
    let row = sqlx::query(
        "SELECT key_version, data, logo_enc, asp_enc, filing_enc, ai_enc, payments_enc, recovery_public_key FROM companies \
         WHERE id = $1 FOR UPDATE",
    )
    .bind(ctx.id)
    .fetch_one(&mut *tx)
    .await?;
    if row.get::<i32, _>("key_version") != ctx.key_version {
        return Err(AppError::conflict("key_rotated", "The company key was rotated, please retry"));
    }
    let (old, new, version) = (&ctx.dek, crypto::random_key(), ctx.key_version + 1);
    let cid = ctx.id;

    let re_opt = |aad: String, data: Option<Vec<u8>>| data.map(|d| reencrypt(old, &new, &aad, &d)).transpose();
    let data = reencrypt(old, &new, &format!("companies:{cid}"), row.get::<Vec<u8>, _>("data").as_slice())?;
    let logo = re_opt(format!("companies-logo:{cid}"), row.get("logo_enc"))?;
    let asp = re_opt(format!("companies-asp:{cid}"), row.get("asp_enc"))?;
    let filing = re_opt(format!("companies-filing:{cid}"), row.get("filing_enc"))?;
    let ai = re_opt(format!("companies-ai:{cid}"), row.get("ai_enc"))?;
    let pay = re_opt(format!("companies-payments:{cid}"), row.get("payments_enc"))?;
    let recovery_public: [u8; 32] = row
        .get::<Vec<u8>, _>("recovery_public_key")
        .try_into()
        .map_err(|_| AppError::internal("bad recovery key length"))?;

    // Every encrypted column is listed in `registry` (a test checks the schema against it).
    for r in crate::registry::rotated() {
        // The ids and sizes first, then the values a batch at a time: a company's files never fit in memory at once.
        let sizes: Vec<(Uuid, i32)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT q.id, coalesce(octet_length(q.data), 0) FROM ({}) q",
            r.select
        )))
        .bind(cid)
        .fetch_all(&mut *tx)
        .await?;
        let batch = format!("SELECT q.id, q.data FROM ({}) q WHERE q.id = ANY($2)", r.select);
        let mut left = sizes.as_slice();
        while !left.is_empty() {
            let (now, later) = left.split_at(batch_len(left));
            left = later;
            let ids: Vec<Uuid> = now.iter().map(|(id, _)| *id).collect();
            let rows = sqlx::query(sqlx::AssertSqlSafe(batch.as_str())).bind(cid).bind(ids).fetch_all(&mut *tx).await?;
            for row in rows {
                let id: Uuid = row.get("id");
                let data = reencrypt(old, &new, &format!("{}:{id}", r.aad), row.get::<Vec<u8>, _>("data").as_slice())?;
                sqlx::query(r.update).bind(id).bind(data).execute(&mut *tx).await?;
            }
        }
    }
    // The returns too, one at a time: they have no id to batch by.
    let filings: Vec<(String, time::Date)> =
        sqlx::query_as("SELECT kind, period_start FROM filings WHERE company_id = $1")
            .bind(cid)
            .fetch_all(&mut *tx)
            .await?;
    for (kind, start) in filings {
        let aad = crate::filings::aad_for(cid, &kind, start);
        let sealed: Vec<u8> =
            sqlx::query_scalar("SELECT data FROM filings WHERE company_id = $1 AND kind = $2 AND period_start = $3")
                .bind(cid)
                .bind(&kind)
                .bind(start)
                .fetch_one(&mut *tx)
                .await?;
        let data = reencrypt(old, &new, &aad, &sealed)?;
        sqlx::query("UPDATE filings SET data = $4 WHERE company_id = $1 AND kind = $2 AND period_start = $3")
            .bind(cid)
            .bind(&kind)
            .bind(start)
            .bind(data)
            .execute(&mut *tx)
            .await?;
    }

    let members = sqlx::query(
        "SELECT m.user_id, u.public_key FROM memberships m JOIN users u ON u.id = m.user_id \
         WHERE m.company_id = $1 AND m.wrapped_dek IS NOT NULL",
    )
    .bind(cid)
    .fetch_all(&mut *tx)
    .await?;
    for m in members {
        let uid: Uuid = m.get("user_id");
        let pk: [u8; 32] =
            m.get::<Vec<u8>, _>("public_key").try_into().map_err(|_| AppError::internal("bad public key"))?;
        // A reset or recovery of the member meanwhile cleared their key: it stays cleared (wrong public key).
        sqlx::query(
            "UPDATE memberships SET wrapped_dek = $3 \
             WHERE company_id = $1 AND user_id = $2 AND wrapped_dek IS NOT NULL",
        )
        .bind(cid)
        .bind(uid)
        .bind(crypto::seal(&pk, &member_aad(cid, uid, version), new.as_ref())?)
        .execute(&mut *tx)
        .await?;
    }
    let tokens = sqlx::query(
        "SELECT k.token_id, t.public_key FROM token_company_keys k JOIN api_tokens t ON t.id = k.token_id \
         WHERE k.company_id = $1",
    )
    .bind(cid)
    .fetch_all(&mut *tx)
    .await?;
    for t in tokens {
        let tid: Uuid = t.get("token_id");
        let pk: [u8; 32] =
            t.get::<Vec<u8>, _>("public_key").try_into().map_err(|_| AppError::internal("bad token public key"))?;
        sqlx::query("UPDATE token_company_keys SET sealed_dek = $3 WHERE token_id = $1 AND company_id = $2")
            .bind(tid)
            .bind(cid)
            .bind(crypto::seal(&pk, &token_aad(cid, tid, version), new.as_ref())?)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("DELETE FROM invitations WHERE company_id = $1").bind(cid).execute(&mut *tx).await?;
    sqlx::query(
        "UPDATE companies SET key_version = $2, data = $3, logo_enc = $4, asp_enc = $5, recovery_wrapped_dek = $6, \
         filing_enc = $7, ai_enc = $8, payments_enc = $9 WHERE id = $1",
    )
    .bind(cid)
    .bind(version)
    .bind(data)
    .bind(logo)
    .bind(asp)
    .bind(crypto::seal(&recovery_public, &recovery_aad(cid, version), new.as_ref())?)
    .bind(filing)
    .bind(ai)
    .bind(pay)
    .execute(&mut *tx)
    .await?;
    Ok(version)
}

async fn rotate_key(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<serde_json::Value>> {
    ctx.require(Role::Owner)?;
    let mut tx = crate::db::begin(&st.db).await?;
    let version = rotate(&mut tx, &ctx).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "company.key_rotated", json!({ "key_version": version })).await;
    Ok(Json(json!({ "key_version": version })))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct PasswordIn {
    password: String,
}

async fn new_recovery_key(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<PasswordIn>,
) -> AppResult<Json<serde_json::Value>> {
    ctx.require(Role::Owner)?;
    auth::confirm_password(&st, ctx.auth.user_id, &req.password).await?;
    let raw = crypto::random_key();
    let public = crypto::public_key(&crypto::recovery_secret(&raw));
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query("UPDATE companies SET recovery_public_key = $2, recovery_wrapped_dek = $3 WHERE id = $1")
        .bind(ctx.id)
        .bind(public.as_slice())
        .bind(crypto::seal(&public, &recovery_aad(ctx.id, ctx.key_version), ctx.dek.as_ref())?)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "company.recovery_key_replaced", json!({})).await;
    Ok(Json(json!({ "recovery_key": crypto::format_recovery_key(&raw) })))
}

/// Filters of the audit trail and of the amendments (`revisions::amendments`): dates in UAE time, both included.
#[derive(Deserialize, Default)]
#[serde(default)]
pub(crate) struct AuditQuery {
    pub from: Option<String>,
    pub to: Option<String>,
    pub user_id: Option<String>,
    /// An action (`invoice.issued`), or every action of a kind of record when it ends with a dot (`invoice.`).
    pub action: Option<String>,
    /// Entries naming this record id.
    pub record: Option<String>,
    /// Amendments of one kind of record (`revisions::KINDS`).
    pub kind: Option<String>,
    /// Keyset paging: entries older than this one (the last `id` of the page before).
    pub before: Option<String>,
    pub limit: Option<i64>,
    pub format: Option<String>,
}

/// [`AuditQuery`] checked: the instants `[from, to)` and the ids.
pub(crate) struct AuditFilter {
    /// The dates as given.
    pub days: (Option<time::Date>, Option<time::Date>),
    pub from: Option<OffsetDateTime>,
    pub to: Option<OffsetDateTime>,
    pub user: Option<Uuid>,
    pub action: Option<String>,
    pub record: Option<Uuid>,
    pub limit: i64,
}

impl AuditQuery {
    pub(crate) fn filter(&self) -> AppResult<AuditFilter> {
        let mut e = Errors::default();
        let day = |field: &str, raw: &Option<String>, e: &mut Errors| {
            let raw = raw.as_deref().map(str::trim).filter(|x| !x.is_empty())?;
            let d = crate::validate::parse_date(raw);
            if d.is_none() {
                e.add(field, "invalid_date");
            }
            d
        };
        let id = |field: &str, raw: &Option<String>, e: &mut Errors| {
            let raw = raw.as_deref().map(str::trim).filter(|x| !x.is_empty())?;
            let id = raw.parse::<Uuid>().ok();
            if id.is_none() {
                e.add(field, "invalid");
            }
            id
        };
        let uae = time::macros::offset!(+4);
        let days = (day("from", &self.from, &mut e), day("to", &self.to, &mut e));
        let from = days.0.map(|d| d.midnight().assume_offset(uae));
        let to = days.1.and_then(|d| d.next_day()).map(|d| d.midnight().assume_offset(uae));
        if from.zip(to).is_some_and(|(f, t)| t <= f) {
            e.add("to", "out_of_range");
        }
        let (user, record) = (id("user_id", &self.user_id, &mut e), id("record", &self.record, &mut e));
        let action = self.action.as_deref().map(str::trim).filter(|x| !x.is_empty());
        if action.is_some_and(|a| a.len() > 80 || !a.chars().all(|c| c.is_ascii_lowercase() || c == '.' || c == '_')) {
            e.add("action", "invalid");
        }
        let limit = self.limit.unwrap_or(100);
        if !(1..=500).contains(&limit) {
            e.add("limit", "out_of_range");
        }
        e.finish()?;
        Ok(AuditFilter { days, from, to, user, action: action.map(str::to_string), record, limit })
    }
}

/// One query keeps a consistent snapshot while the archive writes each part.
/// Browsing and manual export take a limited page from the newest end instead.
fn audit_rows<'a>(
    st: &'a AppState,
    ctx: &CompanyCtx,
    f: &'a AuditFilter,
    before: Option<i64>,
    limit: Option<i64>,
) -> impl futures_util::Stream<Item = Result<serde_json::Value, sqlx::Error>> + Unpin + 'a {
    let order = if limit.is_some() { "DESC" } else { "ASC" };
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT a.id, a.created_at, a.action, a.ip, a.details::text AS details, u.name, u.email FROM audit_log a \
         LEFT JOIN users u ON u.id = a.user_id WHERE a.company_id = $1 \
         AND ($2::timestamptz IS NULL OR a.created_at >= $2) AND ($3::timestamptz IS NULL OR a.created_at < $3) \
         AND ($4::uuid IS NULL OR a.user_id = $4) \
         AND ($5::text IS NULL OR a.action = $5 OR (right($5, 1) = '.' AND starts_with(a.action, $5))) \
         AND ($6::text IS NULL OR strpos(a.details::text, $6) > 0) AND ($7::bigint IS NULL OR a.id < $7) \
         ORDER BY a.id {order} LIMIT $8",
    )))
    .bind(ctx.id)
    .bind(f.from)
    .bind(f.to)
    .bind(f.user)
    .bind(&f.action)
    .bind(f.record.map(|r| r.to_string()))
    .bind(before)
    .bind(limit)
    .map(|r: sqlx::postgres::PgRow| {
        let details: String = r.get("details");
        json!({
            "id": r.get::<i64, _>("id"),
            "at": rfc3339(r.get("created_at")),
            "actor": r.get::<Option<String>, _>("name").map(|n| format!("{n} <{}>", r.get::<String, _>("email"))),
            "action": r.get::<String, _>("action"),
            "ip": r.get::<Option<String>, _>("ip"),
            "details": serde_json::from_str::<serde_json::Value>(&details).unwrap_or_default(),
        })
    })
    .fetch(&st.db)
}

/// The audit trail, newest first: `limit` entries (100 by default, at most 500) older than `before`, filtered by
/// dates, member, action and record (FTA Requirements Document 3.2.3; checklist 2.24). Owners, admins and auditors.
async fn audit_log(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Query(q): Query<AuditQuery>,
) -> AppResult<Json<Vec<serde_json::Value>>> {
    ctx.require_audit_reader()?;
    let f = q.filter()?;
    let before = q.before.as_deref().map(|b| b.parse::<i64>().map_err(|_| AppError::field("before", "invalid")));
    Ok(Json(audit_rows(&st, &ctx, &f, before.transpose()?, Some(f.limit)).try_collect().await?))
}

/// The file name of an export of `what` and its dates as text.
pub(crate) fn export_name(what: &str, f: &AuditFilter) -> (String, (Option<String>, Option<String>)) {
    let (from, to) = (f.days.0.map(|d| d.to_string()), f.days.1.map(|d| d.to_string()));
    (format!("{what}-{}-{}", from.as_deref().unwrap_or("start"), to.as_deref().unwrap_or("now")), (from, to))
}

/// The most entries one export holds: narrow the dates beyond it.
pub(crate) const EXPORT_MAX: i64 = 100_000;

const AUDIT_COLUMNS: &[&str] = &["id", "at", "actor", "action", "ip", "details"];

/// Keep all entries of the UAE days `[from, to]` in order, even when a manual export would be too large.
/// Each part has its own header and seal and fits in the return-file checker.
pub(crate) async fn archive_audit(
    st: &AppState,
    ctx: &CompanyCtx,
    folder: Uuid,
    from: time::Date,
    to: time::Date,
) -> AppResult<Vec<Uuid>> {
    use crate::return_file::{list_header, list_row, seal_csv};
    let q = AuditQuery { from: Some(from.to_string()), to: Some(to.to_string()), ..Default::default() };
    let f = q.filter()?;
    let key = crate::return_file::key(&st.db).await?;
    let limit = crate::files::FILE_MAX - seal_csv(&key, String::new()).len();
    // The query keeps its connection while each part is written on others.
    let _turn = ctx.turns.turn(Some(ctx.id)).await?;
    let mut entries = audit_rows(st, ctx, &f, None, None);
    let mut ids = Vec::new();
    let header = list_header(AUDIT_COLUMNS);
    let mut body = header.clone();
    let mut count = 0;
    loop {
        let line = entries.try_next().await?.map(|row| list_row(AUDIT_COLUMNS, &row));
        if line.as_ref().is_some_and(|s| header.len() + s.len() > limit) {
            return Err(AppError::conflict("too_large", "An audit entry exceeds the file size limit"));
        }
        if line.as_ref().is_none_or(|s| count == EXPORT_MAX || body.len() + s.len() > limit) {
            let suffix = if ids.is_empty() { String::new() } else { format!("_part-{:04}", ids.len() + 1) };
            let name = format!("audit-trail-{from}-{to}{suffix}.csv");
            let csv = seal_csv(&key, body);
            ids.push(crate::files::archive_file(st, ctx, folder, &name, csv.as_bytes(), "text/csv").await?);
            body = header.clone();
            count = 0;
        }
        let Some(line) = line else { break };
        body += &line;
        count += 1;
    }
    Ok(ids)
}

/// The audit trail of `[from, to]` as a file sealed like the return files (CSV or JSON, oldest first): an auditor's
/// copy that "Check a return file" tells apart from an edited one. Owners, admins and auditors.
async fn audit_export(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<AuditQuery>) -> AppResult<Response> {
    ctx.require_audit_reader()?;
    let f = q.filter()?;
    let mut rows: Vec<_> = audit_rows(&st, &ctx, &f, None, Some(EXPORT_MAX + 1)).try_collect().await?;
    if rows.len() as i64 > EXPORT_MAX {
        return Err(AppError::conflict("too_many", "More than 100,000 entries: export a shorter period"));
    }
    rows.reverse();
    let format = q.format.as_deref().unwrap_or("csv");
    let (name, dates) = export_name("audit-log", &f);
    let dates = (dates.0.as_deref(), dates.1.as_deref());
    let file =
        crate::return_file::sealed_list(&st, &ctx, (format, &name, "audit_log"), dates, AUDIT_COLUMNS, rows).await?;
    ctx.audit(&st.db, "audit.exported", json!({ "format": format })).await;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A rotation holds at most 8 MiB of sealed values at a time, or one value larger than that.
    #[test]
    fn a_rotation_reads_a_few_values_at_a_time() {
        const MIB: i32 = 1 << 20;
        let of = |sizes: &[i32]| batch_len(&sizes.iter().map(|s| (Uuid::nil(), *s)).collect::<Vec<_>>());
        assert_eq!(of(&[4 * MIB, 4 * MIB, 1]), 2);
        assert_eq!(of(&[5 * MIB, 5 * MIB]), 1);
        assert_eq!(of(&[64 * MIB, 1]), 1, "a file larger than a batch goes alone");
        assert_eq!(of(&[100; 1000]), 1000);
    }
}
