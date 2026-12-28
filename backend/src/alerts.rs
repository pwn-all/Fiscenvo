//! Security alerts and the user's security events.
//!
//! `audit()` flags rows whose action is listed in [`ALERTS`]; [`worker`] takes them (one instance at a time, a
//! lease; no transaction is open while a letter is sent) and emails the affected user or the company's owners and
//! admins through the instance mailer. Alerts are rate-limited per recipient and action.
//! To alert on a new audit action, add one line to [`ALERTS`].

use axum::extract::State;
use axum::{Json, Router, routing::get};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

use crate::auth::Auth;
use crate::error::AppResult;
use crate::{AppState, audit, crypto, mail, rfc3339};

/// Who receives the email for an alert.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum To {
    /// The user the event is about (`audit_log.user_id`).
    User,
    /// The account named by `details.email`, once failed sign-ins reach [`FAILED_LOGINS`].
    UserByEmail,
    /// Owners and admins of the company (`audit_log.company_id`).
    Admins,
}

pub struct Alert {
    pub action: &'static str,
    pub to: To,
    pub en: &'static str,
    pub ar: &'static str,
}

const fn alert(action: &'static str, to: To, en: &'static str, ar: &'static str) -> Alert {
    Alert { action, to, en, ar }
}

/// Audit action → recipients and message. One line per action.
pub const ALERTS: &[Alert] = &[
    alert(
        "user.new_sign_in",
        To::User,
        "New sign-in to your account from a new device or network.",
        "تسجيل دخول جديد إلى حسابك من جهاز أو شبكة جديدة.",
    ),
    alert(
        "user.login_failed",
        To::UserByEmail,
        "Several failed sign-in attempts on your account.",
        "عدة محاولات فاشلة لتسجيل الدخول إلى حسابك.",
    ),
    alert("user.password_changed", To::User, "Your password was changed.", "تم تغيير كلمة المرور."),
    alert("user.password_reset", To::User, "Your password was reset.", "تمت إعادة تعيين كلمة المرور."),
    alert(
        "user.totp_enabled",
        To::User,
        "Two-step verification (authenticator app) was turned on.",
        "تم تفعيل التحقق بخطوتين (تطبيق المصادقة).",
    ),
    alert(
        "user.totp_disabled",
        To::User,
        "Two-step verification (authenticator app) was turned off.",
        "تم إيقاف التحقق بخطوتين (تطبيق المصادقة).",
    ),
    alert("user.passkey_added", To::User, "A passkey was added to your account.", "تمت إضافة مفتاح مرور إلى حسابك."),
    alert(
        "user.passkey_removed",
        To::User,
        "A passkey was removed from your account.",
        "تمت إزالة مفتاح مرور من حسابك.",
    ),
    alert(
        "user.recovered",
        To::User,
        "Your account was recovered with a company recovery key.",
        "تمت استعادة حسابك باستخدام مفتاح استرداد الشركة.",
    ),
    alert(
        "session.revoked_suspicious",
        To::User,
        "A session was ended because it was used from another device or network.",
        "تم إنهاء جلسة لأنها استُخدمت من جهاز أو شبكة أخرى.",
    ),
    alert(
        "oauth.refresh_reused",
        To::User,
        "A connected app's token was used twice, so its access was revoked.",
        "استُخدم رمز تطبيق متصل مرتين، لذلك أُلغي وصوله.",
    ),
    alert("token.created", To::User, "A new API token was created.", "تم إنشاء رمز API جديد."),
    alert("member.invited", To::Admins, "A person was invited to the company.", "تمت دعوة شخص إلى الشركة."),
    alert("member.joined", To::Admins, "A new member joined the company.", "انضم عضو جديد إلى الشركة."),
    alert(
        "member.revoked",
        To::Admins,
        "A member's access was revoked and the company key rotated.",
        "تم إلغاء وصول عضو وتدوير مفتاح الشركة.",
    ),
    alert("member.role_changed", To::Admins, "A member's role was changed.", "تم تغيير دور أحد الأعضاء."),
    alert(
        "member.until_changed",
        To::Admins,
        "The end date of a member's access was changed.",
        "تم تغيير تاريخ انتهاء وصول أحد الأعضاء.",
    ),
    alert("company.key_rotated", To::Admins, "The company encryption key was rotated.", "تم تدوير مفتاح تشفير الشركة."),
    alert("bankfeed.connected", To::Admins, "A bank feed was connected to the company.", "تم ربط حساب بنكي بالشركة."),
    alert("bankfeed.disconnected", To::Admins, "A bank feed was disconnected.", "تم فصل ربط الحساب البنكي."),
    alert(
        "webhook.paused",
        To::Admins,
        "A webhook endpoint kept failing and was paused. Check it in Settings → Integrations.",
        "توقفت نقطة ويب هوك مؤقتًا بعد فشل متكرر. تحقّق منها في الإعدادات ← التكاملات.",
    ),
    alert(
        "smtp.settings_updated",
        To::Admins,
        "The company email server settings were changed.",
        "تم تغيير إعدادات خادم البريد للشركة.",
    ),
    alert(
        "smtp.settings_removed",
        To::Admins,
        "The company email server was removed.",
        "تمت إزالة خادم البريد للشركة.",
    ),
    alert("ai.enabled", To::Admins, "AI was switched on for the company.", "تم تفعيل الذكاء الاصطناعي للشركة."),
    alert(
        "ai.key_rejected",
        To::Admins,
        "The AI provider rejected the company's AI key: it may have expired or been revoked. AI features stop until an owner or admin replaces it in Settings → AI.",
        "رفض مزوّد الذكاء الاصطناعي مفتاح الشركة: ربما انتهت صلاحيته أو أُلغي. تتوقف ميزات الذكاء الاصطناعي حتى يستبدله المالك أو المسؤول في الإعدادات ← الذكاء الاصطناعي.",
    ),
    alert(
        "ai.no_credit",
        To::Admins,
        "The AI provider refused requests: no credit or quota is left on the company's AI key. Top up with the provider, then check the key in Settings → AI.",
        "رفض مزوّد الذكاء الاصطناعي الطلبات: لم يتبقَّ رصيد أو حصة على مفتاح الشركة. اشحن الرصيد لدى المزوّد ثم تحقّق من المفتاح في الإعدادات ← الذكاء الاصطناعي.",
    ),
    alert(
        "payments.overpayment_skipped",
        To::Admins,
        "A payment provider reported a payment above the amount still due on an invoice. It was not recorded or captured: check it in the provider's dashboard and cancel or refund the excess.",
        "أبلغ مزود خدمة الدفع عن دفعة تزيد قيمتها عن المبلغ المتبقي المستحق على إحدى الفواتير. ولم يتم تسجيل هذه الدفعة أو تحصيلها: يرجى التحقق من ذلك في لوحة التحكم الخاصة بالمزود وإلغاء المبلغ الزائد أو ردّه.",
    ),
    alert(
        "payments.overpaid",
        To::Admins,
        "A customer paid an invoice online beyond its total (for example a payment link paid after a manual payment). The payment was recorded and the excess is a credit on the customer: refund it to the original payment from the invoice (Refund overpayment).",
        "دفع أحد العملاء فاتورة عبر الإنترنت بمبلغ يتجاوز إجماليها (مثل رابط دفع سُدِّد بعد دفعة يدوية). سُجّلت الدفعة، والمبلغ الزائد رصيد دائن للعميل: ردّه إلى الدفعة الأصلية من الفاتورة (استرداد المبلغ الزائد).",
    ),
    alert(
        "payments.misdated_skipped",
        To::Admins,
        "A payment provider reported a payment dated outside the invoice's dates. It was not recorded: check it in the provider's dashboard and record it by hand if it is genuine.",
        "أبلغ أحد مزودي خدمات الدفع عن دفعة تاريخها خارج نطاق تواريخ الفاتورة. ولم يتم تسجيلها: يرجى التحقق منها في لوحة التحكم الخاصة بالمزود وتسجيلها يدويًّا إذا كانت صحيحة.",
    ),
    alert(
        "payments.refund_returned",
        To::Admins,
        "A card refund that had been confirmed failed afterwards: the payment provider returned the money to your balance and the customer was not paid. Open the invoice or credit note, reverse the recorded refund and pay the customer another way.",
        "فشل ردّ مبلغ إلى بطاقة بعد تأكيده: أعاد مزود خدمة الدفع المبلغ إلى رصيدكم ولم يستلمه العميل. افتح الفاتورة أو الإشعار الدائن، واعكس الاسترداد المسجَّل، ثم ادفع للعميل بطريقة أخرى.",
    ),
    alert(
        "messenger.enabled",
        To::Admins,
        "The messenger assistant (Telegram, WhatsApp) was switched on for the company.",
        "تم تفعيل مساعد المراسلة (تيليجرام، واتساب) للشركة.",
    ),
    alert(
        "messenger.disabled",
        To::Admins,
        "The messenger assistant was switched off; every linked chat was disconnected and the key rotated.",
        "تم إيقاف مساعد المراسلة، وفُصلت جميع المحادثات المرتبطة وتم تدوير المفتاح.",
    ),
    alert(
        "messenger.linked",
        To::User,
        "A Telegram or WhatsApp chat was linked to your account.",
        "تم ربط محادثة تيليجرام أو واتساب بحسابك.",
    ),
    alert(
        "agent.enabled",
        To::Admins,
        "The autonomous assistant was switched on: AI outreach campaigns can now email and call customers.",
        "تم تفعيل المساعد المستقل: يمكن لحملات التواصل بالذكاء الاصطناعي الآن مراسلة العملاء والاتصال بهم.",
    ),
    alert(
        "agent.disabled",
        To::Admins,
        "The autonomous assistant was switched off; its access was revoked and the key rotated.",
        "تم إيقاف المساعد المستقل، وأُلغي وصوله وتم تدوير المفتاح.",
    ),
    alert(
        "outreach.failed",
        To::Admins,
        "An AI outreach campaign stopped contacting a customer after repeated errors. Open CRM → Campaigns.",
        "توقفت حملة تواصل بالذكاء الاصطناعي عن التواصل مع أحد العملاء بعد أخطاء متكررة. افتح إدارة العملاء ← الحملات.",
    ),
    alert(
        "outreach.escalated",
        To::Admins,
        "A customer's reply to an AI outreach campaign needs a person. Open CRM → Campaigns.",
        "يحتاج رد أحد العملاء على حملة تواصل بالذكاء الاصطناعي إلى متابعة شخصية. افتح إدارة العملاء ← الحملات.",
    ),
    alert(
        "ai.disabled",
        To::Admins,
        "AI was switched off for the company; AI access was revoked and the key rotated.",
        "تم إيقاف الذكاء الاصطناعي للشركة، وأُلغي وصوله وتم تدوير المفتاح.",
    ),
    alert(
        "user.totp_failed",
        To::User,
        "Your password was entered correctly, followed by a wrong authenticator code. If this was not you, change your password now.",
        "تم إدخال كلمة مرورك بشكل صحيح، ولكن تم إدخال رمز المصادقة الخاطئ بعد ذلك. إذا لم تكن أنت من قام بذلك، فقم بتغيير كلمة مرورك الآن.",
    ),
    alert(
        "user.totp_replayed",
        To::User,
        "An authenticator code that had just signed in to your account was entered again, with your password, from another device or network. Someone may have seen both: if this was not you, change your password now.",
        "تم إدخال رمز المصادقة الذي استخدمته للتو لتسجيل الدخول إلى حسابك مرة أخرى، مع كلمة مرورك، من جهاز أو شبكة أخرى. ربما شاهد شخص ما كلاهما: إذا لم تكن أنت من قام بذلك، فقم بتغيير كلمة مرورك الآن.",
    ),
    alert(
        "user.email_code_failed",
        To::User,
        "A wrong sign-in code from your email was entered.",
        "تم إدخال رمز دخول خاطئ من بريدك الإلكتروني.",
    ),
    alert(
        "plugin.installed",
        To::Admins,
        "A plugin was installed in the company. Check what it may do in Settings → Plugins.",
        "تم تثبيت إضافة في الشركة. تحقّق مما يمكنها فعله في الإعدادات ← الإضافات.",
    ),
    alert(
        "plugin.update_pending",
        To::Admins,
        "A plugin was updated and asks for new permissions; they stay off until an owner or admin accepts them in Settings → Plugins.",
        "تم تحديث إضافة وتطلب صلاحيات جديدة؛ تبقى معطّلة حتى يوافق عليها المالك أو المسؤول في الإعدادات ← الإضافات.",
    ),
    alert(
        "plugin.permissions_granted",
        To::Admins,
        "A plugin was granted new permissions. Check them in Settings → Plugins.",
        "مُنحت إضافة صلاحيات جديدة. تحقّق منها في الإعدادات ← الإضافات.",
    ),
    alert(
        "einvoice.rejected",
        To::Admins,
        "The e-invoicing provider refused an e-invoice, or its transmission or reporting failed. In Invoices, filter on refused e-invoices, then correct and resubmit them.",
        "رفض مزود خدمة الفواتير الإلكترونية إحدى الفواتير الإلكترونية، أو فشل إرسالها أو الإبلاغ عنها. في قسم «الفواتير»، قم بتصفية الفواتير الإلكترونية المرفوضة، ثم قم بتصحيحها وإعادة إرسالها.",
    ),
    alert(
        "supplier.bank_details_changed",
        To::Admins,
        "A supplier's bank details (IBAN or BIC) were changed, so supplier payments now go to another account. Confirm the change with the supplier through a contact you already know.",
        "تم تغيير التفاصيل المصرفية لأحد الموردين (رقم IBAN أو رمز BIC)، لذا تُحوّل مدفوعات المورد الآن إلى حساب آخر. قم بتأكيد التغيير مع المورد من خلال جهة اتصال تعرفها مسبقًا.",
    ),
    alert(
        "company.recovery_key_replaced",
        To::Admins,
        "The company recovery key was replaced.",
        "تم استبدال مفتاح استرداد الشركة.",
    ),
];

/// Failed sign-ins within 15 minutes that trigger an alert to the account owner.
pub const FAILED_LOGINS: i64 = 5;

pub fn find(action: &str) -> Option<&'static Alert> {
    ALERTS.iter().find(|a| a.action == action)
}

/// `failure` for refused or suspicious events, for filtering in a SIEM.
pub fn outcome(action: &str) -> &'static str {
    if ["failed", "_reused", "_replayed", "_suspicious"].iter().any(|s| action.ends_with(s)) {
        "failure"
    } else {
        "success"
    }
}

// ---------------------------------------------------------------------------
// Sign-ins from a new device or network
// ---------------------------------------------------------------------------

/// The device (a hash of the browser fingerprint) and network (/24 or /48) of a sign-in.
pub fn device(fingerprint: &str, ip: &str) -> Value {
    let hash = crypto::hex(&crypto::sha256(fingerprint.to_ascii_lowercase().as_bytes()));
    json!({ "device": &hash[..16], "network": network(ip) })
}

fn network(ip: &str) -> String {
    match ip.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(a)) => format!("{}.{}.{}.0/24", a.octets()[0], a.octets()[1], a.octets()[2]),
        Ok(std::net::IpAddr::V6(a)) => {
            let s = a.segments();
            format!("{:x}:{:x}:{:x}::/48", s[0], s[1], s[2])
        }
        Err(_) => ip.to_string(),
    }
}

/// Records `user.login` with the device and network, plus `user.new_sign_in` (alerted) when this
/// pair was not seen in the last 180 days. Accounts with no recorded device yet are not alerted.
pub async fn signed_in(st: &AppState, user: Uuid, fingerprint: &str, ip: &str, mut details: Value) {
    let d = device(fingerprint, ip);
    if let (Some(out), Some(add)) = (details.as_object_mut(), d.as_object()) {
        out.extend(add.clone());
    }
    let seen: Result<(Option<bool>, Option<bool>), _> = sqlx::query_as(
        "SELECT bool_or(details->>'device' = $2 AND details->>'network' = $3), bool_or(details ? 'device') \
         FROM audit_log WHERE user_id = $1 AND action IN ('user.login', 'user.registered') \
         AND created_at > now() - interval '180 days'",
    )
    .bind(user)
    .bind(d["device"].as_str())
    .bind(d["network"].as_str())
    .fetch_one(&st.db)
    .await;
    audit(&st.db, None, Some(user), "user.login", details.clone(), ip).await;
    if let Ok((Some(false), Some(true))) = seen {
        audit(&st.db, None, Some(user), "user.new_sign_in", details, ip).await;
    }
}

// ---------------------------------------------------------------------------
// Delivery
// ---------------------------------------------------------------------------

/// Sends pending alerts every 20 seconds. Safe to run on every instance.
pub async fn worker(st: AppState) {
    let mut life = st.work();
    loop {
        if let Some(Err(e)) = crate::round(deliver_pending(&st)).await {
            tracing::warn!("security alerts failed: {e:?}");
        }
        if crate::rest(&mut life, std::time::Duration::from_secs(20)).await {
            return;
        }
    }
}

/// How long one round goes on taking alerts: with the slowest last one (`smtp::deliver`) within the lease's ten minutes.
const ROUND: std::time::Duration = std::time::Duration::from_secs(7 * 60);

/// Sends every pending alert, oldest first; returns the number of emails sent. An alert stays pending until its letters
/// were handled, and the per-recipient limits count those handled, so a crash part-way sends it again rather than losing
/// it. A letter the mail server asks to repeat later goes again in the background (`mail::send_later_with`).
pub async fn deliver_pending(st: &AppState) -> AppResult<usize> {
    crate::with_lease(&st.db, "security-alerts", send_pending(st)).await?.unwrap_or(Ok(0))
}

async fn send_pending(st: &AppState) -> AppResult<usize> {
    // No SMTP: the events stay visible in the app.
    let Some(mailer) = &st.mailer else {
        sqlx::query("UPDATE audit_log SET alert_pending = false WHERE alert_pending").execute(&st.db).await?;
        return Ok(0);
    };
    let (started, mut sent) = (std::time::Instant::now(), 0);
    while started.elapsed() < ROUND && !st.stopping() {
        let next = sqlx::query(
            "SELECT id, company_id, user_id, action, details::text AS details, ip, created_at FROM audit_log \
             WHERE alert_pending ORDER BY id LIMIT 1",
        )
        .fetch_optional(&st.db)
        .await?;
        let Some(r) = next else { break };
        sent += send_one(st, mailer, &r).await?;
        sqlx::query("UPDATE audit_log SET alert_pending = false WHERE id = $1")
            .bind(r.get::<i64, _>("id"))
            .execute(&st.db)
            .await?;
    }
    Ok(sent)
}

async fn send_one(st: &AppState, mailer: &std::sync::Arc<mail::Mailer>, r: &sqlx::postgres::PgRow) -> AppResult<usize> {
    const SUBJECT: &str = "Fiscenvo security alert / تنبيه أمني";
    let action: String = r.get("action");
    let Some(alert) = find(&action) else { return Ok(0) };
    let company: Option<Uuid> = r.get("company_id");
    let details: Value = serde_json::from_str(&r.get::<String, _>("details")).unwrap_or_default();
    let body = body(st, alert, company, r.get("user_id"), r.get("ip"), r.get("created_at")).await?;
    let scope = company.map(|c| c.to_string()).unwrap_or_default();
    let limits =
        |email: &str| [(format!("alert:{action}:{scope}:{email}"), 1, 900), (format!("alert:{email}"), 20, 3600)];
    let mut to = Vec::new();
    for email in recipients(st, alert.to, company, r.get("user_id"), &details).await? {
        let [(event, once, _), (all, many, _)] = limits(&email);
        if !st.guard.spent(&event, once).await? && !st.guard.spent(&all, many).await? {
            to.push(email);
        }
    }
    // Side by side: a server that hangs costs one letter's time, however many the recipients.
    let letters =
        futures_util::future::join_all(to.iter().map(|email| mailer.send(email, SUBJECT, body.clone()))).await;
    // Counted after the letters: a server that stops in between sends one twice, never none.
    for (key, max, window) in to.iter().flat_map(|email| limits(email)) {
        let _ = st.guard.hit(&key, max, window).await;
    }
    let (mut sent, mut again) = (0, Vec::new());
    for (email, letter) in to.into_iter().zip(letters) {
        match letter {
            Ok(()) => {
                sent += 1;
                tracing::info!(target: "security", action = "security.alert_sent", alert = action.as_str(), outcome = "success");
            }
            Err(e) => {
                tracing::warn!(target: "security", action = "security.alert_sent", alert = action.as_str(), outcome = "failure", "{e}");
                if mail::passing(&e) {
                    again.push(email);
                }
            }
        }
    }
    mail::send_again(mailer.clone(), again, SUBJECT.into(), body);
    Ok(sent)
}

async fn recipients(
    st: &AppState,
    to: To,
    company: Option<Uuid>,
    user: Option<Uuid>,
    details: &Value,
) -> AppResult<Vec<String>> {
    Ok(match to {
        To::User => sqlx::query_scalar("SELECT email FROM users WHERE id = $1").bind(user).fetch_all(&st.db).await?,
        To::UserByEmail => {
            let email = details["email"].as_str().unwrap_or_default();
            let failures: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM audit_log WHERE action = 'user.login_failed' AND details->>'email' = $1 \
                 AND created_at > now() - interval '15 minutes'",
            )
            .bind(email)
            .fetch_one(&st.db)
            .await?;
            if failures < FAILED_LOGINS {
                return Ok(vec![]);
            }
            sqlx::query_scalar("SELECT email FROM users WHERE email = $1").bind(email).fetch_all(&st.db).await?
        }
        To::Admins => {
            sqlx::query_scalar(
                "SELECT u.email FROM memberships m JOIN users u ON u.id = m.user_id \
                 WHERE m.company_id = $1 \
                 AND (m.valid_until IS NULL OR m.valid_until > now()) AND m.role IN ('owner', 'admin')",
            )
            .bind(company)
            .fetch_all(&st.db)
            .await?
        }
    })
}

async fn body(
    st: &AppState,
    alert: &Alert,
    company: Option<Uuid>,
    user: Option<Uuid>,
    ip: Option<String>,
    at: time::OffsetDateTime,
) -> AppResult<String> {
    let when = rfc3339(at);
    let ip = ip.unwrap_or_default();
    let (advice_en, advice_ar) = match (alert.to, company) {
        (To::Admins, Some(cid)) => {
            let link = format!("{}/c/{cid}/team", st.cfg.public_url);
            (format!("Review the team and the audit log: {link}"), format!("راجع الفريق وسجل التدقيق: {link}"))
        }
        _ => {
            let link = &st.cfg.public_url;
            (
                format!(
                    "If this was not you, change your password and end unknown sessions in Settings → Security: {link}"
                ),
                format!("إذا لم تكن أنت، غيّر كلمة المرور وأنهِ الجلسات غير المعروفة من الإعدادات ← الأمان: {link}"),
            )
        }
    };
    let actor: Option<String> = match alert.to {
        To::Admins => {
            sqlx::query_scalar("SELECT name || ' <' || email || '>' FROM users WHERE id = $1")
                .bind(user)
                .fetch_optional(&st.db)
                .await?
        }
        _ => None,
    };
    let by = actor.map(|a| format!("By / بواسطة: {a}\n")).unwrap_or_default();
    Ok(format!(
        "{en}\nTime (UTC): {when} · IP: {ip}\n{by}{advice_en}\n\n{ar}\nالوقت (UTC): {when} · IP: {ip}\n{advice_ar}{footer}",
        en = alert.en,
        ar = alert.ar,
        footer = mail::FOOTER
    ))
}

// ---------------------------------------------------------------------------
// The user's own security events (Settings → Security)
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/auth/security-events", get(events))
}

async fn events(State(st): State<AppState>, auth: Auth) -> AppResult<Json<Vec<Value>>> {
    let rows = sqlx::query(
        "SELECT id, created_at, action, ip, details->>'method' AS method FROM audit_log \
         WHERE (user_id = $1 AND split_part(action, '.', 1) IN ('user', 'session', 'token', 'oauth')) \
            OR (action = 'user.login_failed' AND details->>'email' = $2) \
         ORDER BY id DESC LIMIT 50",
    )
    .bind(auth.user_id)
    .bind(&auth.email)
    .fetch_all(&st.db)
    .await?;
    Ok(Json(
        rows.iter()
            .map(|r| {
                json!({
                    "id": r.get::<i64, _>("id"),
                    "at": rfc3339(r.get("created_at")),
                    "action": r.get::<String, _>("action"),
                    "ip": r.get::<Option<String>, _>("ip"),
                    "method": r.get::<Option<String>, _>("method"),
                })
            })
            .collect(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alert_table_is_consistent() {
        let mut seen = std::collections::HashSet::new();
        let arabic = |s: &str| s.chars().any(|c| ('\u{0600}'..='\u{06FF}').contains(&c));
        for a in ALERTS {
            assert!(seen.insert(a.action), "duplicate alert {}", a.action);
            assert!(!a.en.is_empty() && !a.ar.is_empty(), "{} needs both languages", a.action);
            assert!(a.en != a.ar && arabic(a.ar) && !arabic(a.en), "{}: English and Arabic text", a.action);
        }
        assert_eq!(outcome("user.login_failed"), "failure");
        assert_eq!(outcome("user.totp_failed"), "failure");
        assert_eq!(outcome("user.totp_replayed"), "failure");
        assert_eq!(outcome("session.revoked_suspicious"), "failure");
        assert_eq!(outcome("user.login"), "success");
    }

    #[test]
    fn device_and_network() {
        assert_eq!(device("ABC", "10.1.2.3"), device("abc", "10.1.2.200"));
        assert_ne!(device("abc", "10.1.2.3")["network"], device("abc", "10.1.3.3")["network"]);
        assert_eq!(network("2001:db8:1::1"), "2001:db8:1::/48");
    }
}
