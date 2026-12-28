//! Outgoing email over SMTP.
//!
//! Two transports. The instance server (`SMTP_URL`) carries system mail: registration, email
//! verification, password reset, invitations, security notices and the tax deadline reminders sent
//! with nobody logged in. A company's own server (`smtp.rs`), when an owner or admin configured one,
//! carries everything sent on behalf of the company while its key is available: documents to
//! customers, payment reminders, purchase orders, review requests and team notifications.
//! System messages are bilingual plain text and never contain business data from encrypted records.

use std::sync::Arc;

use lettre::Message;
use lettre::message::{Attachment, Mailbox, MultiPart, SinglePart, header::ContentType};
use lettre::transport::smtp::authentication::Credentials;
use lettre::transport::smtp::client::{Tls, TlsParameters};
use lettre::transport::smtp::extension::ClientId;
use std::time::Duration;

use crate::AppState;
use crate::company::{CompanyCtx, CompanyProfile};
use crate::error::{AppError, AppResult};
use crate::smtp::{LATER, UNANSWERED};
use uuid::Uuid;

enum Transport {
    Instance(InstanceServer),
    Company(crate::smtp::Server),
}

/// `SMTP_URL`: `scheme://user:password@host:port/ehlo-name?tls=required|opportunistic`.
struct InstanceServer {
    host: String,
    port: u16,
    hello: ClientId,
    tls: Tls,
    login: Option<Credentials>,
}

impl InstanceServer {
    fn parse(url: &str) -> Result<Self, String> {
        let u = reqwest::Url::parse(url).map_err(|e| e.to_string())?;
        let host = u.host_str().ok_or("no host")?.trim_matches(['[', ']']).to_string();
        if u.query_pairs().any(|(k, _)| k != "tls") {
            return Err("the only parameter is tls".into());
        }
        let mode = u.query_pairs().next().map(|(_, v)| v.into_owned());
        let params = || TlsParameters::new(host.clone()).map_err(|e| e.to_string());
        let (port, tls) = match (u.scheme(), mode.as_deref()) {
            ("smtps", _) => (465, Tls::Wrapper(params()?)),
            ("smtp", Some("required")) => (587, Tls::Required(params()?)),
            ("smtp", Some("opportunistic")) => (587, Tls::Opportunistic(params()?)),
            ("smtp", None) => (25, Tls::None),
            _ => return Err("use smtps://, or smtp:// with tls=required".into()),
        };
        // Form decoding gives `+`, `&` and `=` a meaning they do not have here.
        let plain = |s: &str| {
            let s = s.replace('+', "%2B").replace('&', "%26").replace('=', "%3D");
            url::form_urlencoded::parse(s.as_bytes()).next().map(|(k, _)| k.into_owned()).unwrap_or_default()
        };
        let name = u.path().trim_matches('/');
        Ok(Self {
            port: u.port().unwrap_or(port),
            hello: if name.is_empty() { ClientId::default() } else { ClientId::Domain(name.into()) },
            tls,
            login: u.password().map(|p| Credentials::new(plain(u.username()), plain(p))),
            host,
        })
    }
}

/// When a letter the server asked to repeat later, or could not be reached for, goes again: over about an hour, as
/// greylisting asks for.
const AGAIN: &[Duration] =
    &[Duration::from_secs(60), Duration::from_secs(5 * 60), Duration::from_secs(15 * 60), Duration::from_secs(40 * 60)];

pub struct Mailer {
    transport: Transport,
    from: Mailbox,
    /// The company's reply-to setting; wins over the one a message asks for.
    reply_to: Option<Mailbox>,
    /// The waits before each repeat of a letter sent in the background (`AGAIN`; tests shorten them).
    pub again: &'static [Duration],
}

/// In production `SMTP_URL` must not carry mail in clear text over a network: `smtps://`, or
/// `smtp://` with `tls=required`. A loopback host (local relay or mail catcher) is exempt.
pub fn check_instance_url(url: &str, production: bool) -> Result<(), String> {
    let u = reqwest::Url::parse(url).map_err(|e| format!("SMTP_URL is invalid: {e}"))?;
    let tls = u.scheme() == "smtps" || u.query_pairs().any(|(k, v)| k == "tls" && v == "required");
    let loopback = match u.host_str() {
        Some("localhost") => true,
        Some(h) => h.trim_matches(['[', ']']).parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback()),
        None => false,
    };
    if production && !tls && !loopback {
        return Err("SMTP_URL would send mail without TLS: use smtps://host:465 or smtp://host:587?tls=required".into());
    }
    Ok(())
}

impl Mailer {
    /// `None` when `SMTP_URL` is not set: email features are then hidden in the UI. An invalid or (in
    /// production) plaintext URL stops the server at start-up.
    pub fn from_config(smtp_url: Option<&str>, from: &str, production: bool) -> Option<Self> {
        let url = smtp_url?;
        if let Err(e) = check_instance_url(url, production) {
            panic!("{e}");
        }
        let transport = InstanceServer::parse(url).unwrap_or_else(|e| panic!("SMTP_URL is invalid: {e}"));
        let from = from.parse().unwrap_or_else(|e| panic!("MAIL_FROM is invalid: {e}"));
        Some(Self { transport: Transport::Instance(transport), from, reply_to: None, again: AGAIN })
    }

    pub fn company(server: crate::smtp::Server, from: Mailbox, reply_to: Option<Mailbox>) -> Self {
        Self { transport: Transport::Company(server), from, reply_to, again: AGAIN }
    }

    /// Failures come back as a category (`connect_failed`, `tls_failed`, `auth_failed`, `rejected`, `try_later`,
    /// `unanswered`), never as the server's own text: it can name the recipient, and the caller logs it.
    async fn deliver(&self, message: Message) -> Result<(), String> {
        match &self.transport {
            Transport::Instance(s) => {
                crate::smtp::deliver((s.host.as_str(), s.port), &s.hello, &s.tls, s.login.as_ref(), &message).await
            }
            Transport::Company(s) => s.send(message).await,
        }
        .map_err(String::from)
    }

    /// The sender: a company server's configured name wins, else the name the message asks for.
    fn sender(&self, name: Option<&String>) -> Mailbox {
        match (&self.transport, name) {
            (Transport::Company(_), _) if self.from.name.is_some() => self.from.clone(),
            (_, Some(name)) => Mailbox::new(Some(name.clone()), self.from.email.clone()),
            _ => self.from.clone(),
        }
    }

    pub async fn send(&self, to: &str, subject: &str, body: String) -> Result<(), String> {
        let to: Mailbox = to.parse().map_err(|e| format!("bad recipient: {e}"))?;
        let mut b = Message::builder().from(self.from.clone()).to(to).subject(subject);
        if let Some(r) = &self.reply_to {
            b = b.reply_to(r.clone());
        }
        let message = b.header(ContentType::TEXT_PLAIN).body(body).map_err(|e| e.to_string())?;
        self.deliver(message).await
    }
}

/// A message to customers (invoices, quotes, reminders): several recipients, a reply-to address,
/// the company as sender name and optional attachments `(filename, content type, bytes)`.
pub struct Outgoing {
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub reply_to: Option<String>,
    pub from_name: Option<String>,
    pub subject: String,
    pub body: String,
    pub attachments: Vec<(String, String, Vec<u8>)>,
}

impl Outgoing {
    /// A letter from a company to someone outside it: its name is the sender, and an answer goes to the company's address,
    /// else to whoever sends it, never to the server's operator.
    pub(crate) fn from_company(
        ctx: &CompanyCtx,
        company: &CompanyProfile,
        to: String,
        subject: String,
        body: String,
    ) -> Self {
        Self {
            to: vec![to],
            cc: Vec::new(),
            reply_to: company.email.clone().or_else(|| Some(ctx.auth.email.clone())),
            from_name: Some(company.display_name().to_string()),
            subject,
            body,
            attachments: Vec::new(),
        }
    }
}

impl Mailer {
    pub async fn send_full(&self, m: &Outgoing) -> Result<(), String> {
        self.send_with(m, None).await
    }

    /// One email of a conversation: its own Message-ID, and In-Reply-To / References pointing at the
    /// previous one, so the customer's mail client threads it and their reply can be matched.
    pub async fn send_threaded(&self, m: &Outgoing, message_id: &str, previous: Option<&str>) -> Result<(), String> {
        self.send_with(m, Some((message_id, previous))).await
    }

    async fn send_with(&self, m: &Outgoing, thread: Option<(&str, Option<&str>)>) -> Result<(), String> {
        let bad = |e: String| format!("bad address: {e}");
        let mut b = Message::builder().from(self.sender(m.from_name.as_ref())).subject(&m.subject);
        if let Some((id, previous)) = thread {
            b = b.message_id(Some(id.to_string()));
            if let Some(p) = previous {
                b = b.in_reply_to(p.to_string()).references(p.to_string());
            }
        }
        for to in &m.to {
            b = b.to(to.parse().map_err(|e: lettre::address::AddressError| bad(e.to_string()))?);
        }
        for cc in &m.cc {
            b = b.cc(cc.parse().map_err(|e: lettre::address::AddressError| bad(e.to_string()))?);
        }
        if let Some(r) = &self.reply_to {
            b = b.reply_to(r.clone());
        } else if let Some(r) = &m.reply_to {
            b = b.reply_to(r.parse().map_err(|e: lettre::address::AddressError| bad(e.to_string()))?);
        }
        let text = SinglePart::plain(m.body.clone());
        let message = if m.attachments.is_empty() {
            b.singlepart(text)
        } else {
            let mut parts = MultiPart::mixed().singlepart(text);
            for (name, content_type, bytes) in &m.attachments {
                let ct = ContentType::parse(content_type).map_err(|e| e.to_string())?;
                parts = parts.singlepart(Attachment::new(name.clone()).body(bytes.clone(), ct));
            }
            b.multipart(parts)
        }
        .map_err(|e| e.to_string())?;
        self.deliver(message).await
    }
}

/// Where a letter to one person goes: the address of a current member. Whoever has left the company gets none.
pub(crate) async fn member_email(db: &sqlx::PgPool, company: Uuid, user: Uuid) -> AppResult<Option<String>> {
    Ok(sqlx::query_scalar(
        "SELECT u.email FROM memberships m JOIN users u ON u.id = m.user_id WHERE m.company_id = $1 \
         AND (m.valid_until IS NULL OR m.valid_until > now()) AND m.user_id = $2",
    )
    .bind(company)
    .bind(user)
    .fetch_optional(db)
    .await?)
}

/// Owners and admins handle FTA payments, registration and e-invoicing. Accountants
/// also get filing reminders and requests to review a return.
pub(crate) async fn tax_recipients(
    db: &sqlx::PgPool,
    company: Uuid,
    accountants: bool,
) -> AppResult<Vec<(Uuid, String)>> {
    Ok(sqlx::query_as(
        "SELECT u.id, u.email FROM memberships m JOIN users u ON u.id = m.user_id \
         WHERE m.company_id = $1 \
         AND (m.valid_until IS NULL OR m.valid_until > now()) \
         AND (m.role IN ('owner','admin') OR ($2 AND m.role='accountant'))",
    )
    .bind(company)
    .bind(accountants)
    .fetch_all(db)
    .await?)
}

/// [`send_reminder`] to those who handle the company's tax ([`tax_recipients`]).
pub(crate) async fn send_tax_reminder(
    st: &AppState,
    company: Uuid,
    kind: &str,
    start: time::Date,
    stage: &str,
    accountants: bool,
    message: (String, String),
) -> AppResult<bool> {
    let recipients = tax_recipients(&st.db, company, accountants).await?;
    send_reminder(st, company, kind, start, stage, recipients, message).await
}

/// True only on completion of a stage. Record each SMTP acceptance immediately,
/// so a retry after a transient failure only goes to members still waiting. Never
/// hold a transaction open across SMTP or store addresses in the reminder log.
pub(crate) async fn send_reminder(
    st: &AppState,
    company: Uuid,
    kind: &str,
    start: time::Date,
    stage: &str,
    recipients: Vec<(Uuid, String)>,
    (subject, body): (String, String),
) -> AppResult<bool> {
    let Some(mailer) = &st.mailer else { return Ok(false) };
    let key = format!("tax-reminder:{company}:{kind}:{start}:{stage}");
    let deliver = async {
        let delivered: Option<Vec<Uuid>> = sqlx::query_scalar(
            "INSERT INTO reminder_log (company_id,kind,period_start,stage,sent_at) VALUES ($1,$2,$3,$4,NULL) \
             ON CONFLICT (company_id,kind,period_start,stage) DO UPDATE SET sent_at=NULL \
             WHERE reminder_log.sent_at IS NULL RETURNING delivered_to",
        )
        .bind(company)
        .bind(kind)
        .bind(start)
        .bind(stage)
        .fetch_optional(&st.db)
        .await?;
        let Some(delivered) = delivered else { return Ok(false) };
        let mut complete = !recipients.is_empty();
        for (user, address) in recipients {
            if delivered.contains(&user) {
                continue;
            }
            if st.stopping() {
                return Ok(false); // the next round goes on with the others
            }
            match mailer.send(&address, &subject, body.clone()).await {
                Ok(()) => {}
                // It may have arrived: not sent every hour for as long as the server confirms nothing.
                Err(e) if e == UNANSWERED => tracing::warn!(%company, %user, "a reminder was not confirmed"),
                Err(_) => {
                    tracing::warn!(%company, %user, "SMTP declined a reminder, will retry");
                    complete = false;
                    continue;
                }
            }
            sqlx::query(
                "UPDATE reminder_log SET delivered_to=array_append(delivered_to,$5) \
                         WHERE company_id=$1 AND kind=$2 AND period_start=$3 AND stage=$4",
            )
            .bind(company)
            .bind(kind)
            .bind(start)
            .bind(stage)
            .bind(user)
            .execute(&st.db)
            .await?;
        }
        if complete {
            sqlx::query(
                "UPDATE reminder_log SET sent_at=now(), delivered_to='{}' \
                         WHERE company_id=$1 AND kind=$2 AND period_start=$3 AND stage=$4",
            )
            .bind(company)
            .bind(kind)
            .bind(start)
            .bind(stage)
            .execute(&st.db)
            .await?;
        }
        Ok(complete)
    };
    // Finish within the ten-minute lease, even with many slow destinations.
    crate::with_lease(&st.db, &key, async {
        tokio::time::timeout(std::time::Duration::from_secs(8 * 60), deliver).await.unwrap_or(Ok(false))
    })
    .await?
    .unwrap_or(Ok(false))
}

/// Why a letter a person asked to send did not go, or may not have: `424`.
pub(crate) fn not_sent(e: &str) -> AppError {
    let (code, message) = match e {
        UNANSWERED => (
            "email_unconfirmed",
            "The mail server took the letter but did not confirm it: it may have arrived. Ask the recipient before \
             sending it again"
                .into(),
        ),
        LATER => ("email_try_later", "The mail server asks to send the letter later; it was not sent".into()),
        e => ("email_failed", format!("The email was not sent: {e}")),
    };
    AppError::new(axum::http::StatusCode::FAILED_DEPENDENCY, code, message)
}

/// Sends system mail in the background through the instance server; failures are logged, never
/// block the request that triggered them. `true`: queued (there is a mail server), not yet sent.
#[track_caller]
pub fn send_later(st: &AppState, to: Vec<String>, subject: String, body: String) -> bool {
    send_later_with(st.mailer.clone(), to, subject, body)
}

/// Like `send_later`, through a given mailer (a company's: see `smtp::mailer`). A failure is logged by the letter's
/// place in the code: the address can be that of an employee, an applicant or a customer, which the database keeps sealed.
#[track_caller]
pub fn send_later_with(mailer: Option<Arc<Mailer>>, to: Vec<String>, subject: String, body: String) -> bool {
    send_later_full(mailer, plain(to, subject, body))
}

/// `send_later_with` for a letter with its own sender's name and reply-to ([`Outgoing::from_company`]).
#[track_caller]
pub(crate) fn send_later_full(mailer: Option<Arc<Mailer>>, letter: Outgoing) -> bool {
    let Some(mailer) = mailer else { return false };
    let now = std::iter::once(Duration::ZERO).chain(mailer.again.iter().copied()).collect();
    background(mailer, now, letter, std::panic::Location::caller());
    true
}

/// A letter in the mailer's own name.
fn plain(to: Vec<String>, subject: String, body: String) -> Outgoing {
    Outgoing { to, cc: Vec::new(), reply_to: None, from_name: None, subject, body, attachments: Vec::new() }
}

/// `send_later_with` for a letter just refused for now ([`passing`]): only its repeats.
#[track_caller]
pub(crate) fn send_again(mailer: Arc<Mailer>, to: Vec<String>, subject: String, body: String) {
    let waits = mailer.again.to_vec();
    if !to.is_empty() {
        background(mailer, waits, plain(to, subject, body), std::panic::Location::caller());
    }
}

/// One letter per recipient after each of `waits`, until it is taken or refused for good.
// shortcut: letters waiting to go again are kept in memory only (their links are secrets, not to be stored), so a
// restart within the hour drops them; keep them sealed under a server key if that ever loses letters that matter.
fn background(
    mailer: Arc<Mailer>,
    waits: Vec<Duration>,
    mut m: Outgoing,
    letter: &'static std::panic::Location<'static>,
) {
    tokio::spawn(async move {
        let total = m.to.len();
        let mut left: Vec<(usize, String)> = std::mem::take(&mut m.to).into_iter().enumerate().collect();
        for wait in waits {
            tokio::time::sleep(wait).await;
            let mut again = Vec::new();
            for (n, addr) in left {
                m.to = vec![addr.clone()];
                if let Err(e) = mailer.send_full(&m).await {
                    tracing::warn!("email from {letter} to recipient {} of {total} failed: {e}", n + 1);
                    if passing(&e) {
                        again.push((n, addr));
                    }
                }
            }
            left = again;
            if left.is_empty() {
                return;
            }
        }
        tracing::warn!("email from {letter} given up for {} of {total} recipient(s)", left.len());
    });
}

/// A failure that may be over in a few minutes, the letter surely not taken.
pub(crate) fn passing(e: &str) -> bool {
    [LATER, "connect_failed"].contains(&e)
}

pub const FOOTER: &str = "\n\n—\nFiscenvo · This is an automated message. / هذه رسالة آلية.";

pub fn invitation(company: &str, inviter: &str, role: &str, link: &str) -> (String, String) {
    (
        format!("Invitation to {company} on Fiscenvo / دعوة للانضمام"),
        format!(
            "{inviter} invited you to join {company} as {role}.\n\
             Open this link to accept (valid for 7 days, single use):\n{link}\n\n\
             دعاك {inviter} للانضمام إلى {company}.\nافتح الرابط لقبول الدعوة (صالح لمدة 7 أيام ولمرة واحدة):\n{link}{FOOTER}"
        ),
    )
}

pub fn email_code(code: &str) -> (String, String) {
    (
        format!("{code} is your Fiscenvo code / رمز التحقق"),
        format!(
            "Your one-time code is {code}. It is valid for 10 minutes.\n\
             We ask for it to recover your account or to set up two-step sign-in. If you did not ask for it,\n\
             someone knows your password or recovery key: change them now.\n\n\
             رمز التحقق لمرة واحدة هو {code}، وهو صالح لمدة 10 دقائق.\n\
             نطلبه لاستعادة حسابك أو لإعداد تسجيل الدخول بخطوتين. إذا لم تطلبه، فهناك من يعرف كلمة مرورك أو مفتاح الاسترداد: غيّرهما الآن.{FOOTER}"
        ),
    )
}

pub fn password_reset(link: &str) -> (String, String) {
    (
        "Reset your Fiscenvo password / إعادة تعيين كلمة المرور".into(),
        format!(
            "Someone asked to reset the password of this account. If it was you, open this link within 1 hour:\n{link}\n\n\
             After the reset, an owner or admin of each company must restore your access to its encrypted data.\n\
             If you did not ask for this, ignore this email.\n\n\
             طلب أحدهم إعادة تعيين كلمة مرور هذا الحساب. إذا كنت أنت، افتح الرابط خلال ساعة:\n{link}\n\
             بعد إعادة التعيين، يجب على مالك أو مسؤول كل شركة استعادة وصولك إلى بياناتها المشفرة.{FOOTER}"
        ),
    )
}

pub fn verify_email(link: &str) -> (String, String) {
    (
        "Confirm your email for Fiscenvo / تأكيد بريدك الإلكتروني".into(),
        format!(
            "Confirm this email address to create a company or join a team. The link is valid for 48 hours and works once:\n{link}\n\n\
             If you did not create an account, ignore this email.\n\n\
             أكّد عنوان بريدك الإلكتروني لإنشاء شركة أو الانضمام إلى فريق. الرابط صالح لمدة 48 ساعة ولمرة واحدة:\n{link}{FOOTER}"
        ),
    )
}

pub fn access_lost(user: &str, link: &str) -> (String, String) {
    (
        format!("{user} reset their password — restore access? / إعادة الوصول"),
        format!(
            "{user} reset their password, so their access to a company's encrypted data is paused.\n\
             Verify the request with them directly (phone or in person), then use \"Restore access\" on the Team page:\n{link}\n\n\
             أعاد {user} تعيين كلمة المرور، لذلك تم إيقاف وصوله إلى البيانات المشفرة مؤقتًا.\n\
             تحقق من الطلب معه مباشرة، ثم استخدم \"استعادة الوصول\" في صفحة الفريق.{FOOTER}"
        ),
    )
}

fn kind_label(kind: &str) -> (&'static str, &'static str) {
    match kind {
        "vat" => ("VAT return", "إقرار ضريبة القيمة المضافة"),
        "excise" => ("Excise Tax return", "إقرار الضريبة الانتقائية"),
        _ => ("Corporate Tax return", "إقرار ضريبة الشركات"),
    }
}

pub fn review_request(kind: &str, start: &str, end: &str, by: &str, link: &str) -> (String, String) {
    let (en, ar) = kind_label(kind);
    (
        format!("Please confirm the {en} {start} – {end} / يرجى التأكيد"),
        format!(
            "{by} prepared the {en} for {start} – {end} and asks you to confirm that everything is in place:\n\
             sales, purchases, imports and adjustments. Review and tick the checklist here:\n{link}\n\n\
             أعدّ {by} {ar} للفترة {start} – {end} ويطلب منك التأكد من اكتمال كل شيء.\nراجع قائمة التحقق هنا:\n{link}{FOOTER}"
        ),
    )
}

pub fn reminder(kind: &str, stage: &str, start: &str, end: &str, due: &str, link: &str) -> (String, String) {
    let (en, ar) = kind_label(kind);
    let (subject, lead_en, lead_ar) = match stage {
        "closed" => (
            format!("{en} period closed — prepare the return (due {due})"),
            format!(
                "The period {start} – {end} has ended. The return is prefilled from your invoices and expenses; please check that every document is recorded and confirm the checklist."
            ),
            format!(
                "انتهت الفترة {start} – {end}. تم تعبئة الإقرار مسبقًا من الفواتير والمصروفات؛ يرجى التأكد من تسجيل كل المستندات وتأكيد قائمة التحقق."
            ),
        ),
        "overdue" => (
            format!("OVERDUE: {en} for {start} – {end} was due {due}"),
            format!(
                "The {en} for {start} – {end} was due on {due} and is not marked as filed. Late filing and late payment attract FTA penalties."
            ),
            format!(
                "كان موعد {ar} للفترة {start} – {end} في {due} ولم يتم تسجيله كمقدَّم. يترتب على التأخير غرامات من الهيئة الاتحادية للضرائب."
            ),
        ),
        _ => {
            let days = stage.trim_start_matches("due_");
            (
                format!("{en} due in {days} days ({due})"),
                format!("The {en} for {start} – {end} is due on {due} ({days} days left)."),
                format!("موعد {ar} للفترة {start} – {end} هو {due} (متبقٍ {days} يوم)."),
            )
        }
    };
    (format!("{subject} / {ar}"), format!("{lead_en}\n{link}\n\n{lead_ar}\n{link}{FOOTER}"))
}

/// A filed return or a disclosure still unpaid after its due date (`tax_account::send_reminders`).
pub fn tax_unpaid(kind: &str, period_end: time::Date, due: time::Date) -> (String, String) {
    let (en, ar) = kind_label(kind);
    (
        format!("UNPAID: {en} for the period ending {period_end} / غير مدفوعة"),
        format!(
            "The {en} for the period ending {period_end} was due on {due} and is not paid in full. The FTA account shows \
             what is outstanding. Late payment is charged at 14% a year, monthly. Record the payment in the FTA account \
             once made.\n\n\
             كان {ar} للفترة المنتهية في {period_end} مستحقًا في {due} ولم يتم سداده بالكامل. يعرض حساب الهيئة الاتحادية للضرائب المبلغ المتبقي. تُفرض على السداد المتأخر غرامة بنسبة 14% سنويًا تُحتسب شهريًا. سجّل الدفعة في حساب الهيئة فور سدادها."
        ),
    )
}

/// A credit (excess recoverable tax) that lapses soon (Decree-Law 8/2017 Art. 74(3)).
pub fn credit_lapses(kind: &str, origin_end: time::Date, expires: time::Date) -> (String, String) {
    let (en, ar) = kind_label(kind);
    (
        format!("Tax credit lapses on {expires} / انقضاء مدة سريان الائتمان الضريبي"),
        format!(
            "What is left of the credit from the {en} for the period ending {origin_end} can be claimed for refund until \
             {expires}; the FTA account shows the amount. After that day the right to it lapses. Apply for a refund on \
             EmaraTax before then.\n\n\
             يمكن طلب استرداد ما تبقى من الرصيد الناشئ عن {ar} للفترة المنتهية في {origin_end} حتى {expires}، ويعرض حساب الهيئة الاتحادية للضرائب المبلغ. بعد ذلك التاريخ يسقط الحق فيه. قدّم طلب الاسترداد عبر EmaraTax قبل ذلك."
        ),
    )
}

/// One notice, in English and Arabic, with its link: the subject and the body.
/// An e-invoicing date of the company's phase ahead (`mandate::automate`; MD 244/2025 Art. 5(1) as amended by MD
/// 66/2026): appointing a provider (`einvoicing_asp_deadline*`) or the go-live (`einvoicing_golive`).
pub fn einvoicing_deadline(code: &str, due: &str, link: &str) -> (String, String) {
    let (who_en, who_ar) = match code {
        "einvoicing_asp_deadline_large" => ("Revenue of AED 50 million or more", "إيرادات تبلغ 50 مليون درهم أو أكثر"),
        "einvoicing_asp_deadline_government" => ("Government Entities", "الهيئات الحكومية"),
        _ => ("Revenue under AED 50 million", "إيرادات أقل من 50 مليون درهم إماراتي"),
    };
    let (en, ar) = if code == "einvoicing_golive" {
        (
            format!(
                "E-invoicing becomes mandatory for your business on {due}: from then on every invoice and credit note to a business goes through your service provider."
            ),
            format!(
                "تصبح الفواتير الإلكترونية إلزامية لشركتك اعتبارًا من {due}: ومنذ ذلك الحين فصاعدًا، تمر كل فاتورة وإشعار دائن موجهة إلى شركة عبر مزود الخدمة الخاص بك."
            ),
        )
    } else {
        (
            format!(
                "Appoint an accredited e-invoicing service provider (ASP) by {due} ({who_en}). Record the date in Settings → E-invoicing once done."
            ),
            format!(
                "قم بتعيين مزود خدمة الفواتير الإلكترونية (ASP) معتمد من قبل {due} ({who_ar}). قم بتسجيل التاريخ في «الإعدادات» → «الفواتير الإلكترونية» بمجرد الانتهاء من ذلك."
            ),
        )
    };
    notice(&format!("E-invoicing deadline {due} / الموعد النهائي للفواتير الإلكترونية"), &en, &ar, link)
}

pub fn notice(subject: &str, en: &str, ar: &str, link: &str) -> (String, String) {
    (subject.to_string(), format!("{en}\n{link}\n\n{ar}\n{link}{FOOTER}"))
}

#[cfg(test)]
mod tests {
    use super::check_instance_url as check;

    #[test]
    fn instance_smtp_needs_tls_in_production() {
        assert!(check("smtps://u:p@mail.example.ae:465", true).is_ok());
        assert!(check("smtp://u:p@mail.example.ae:587?tls=required", true).is_ok());
        assert!(check("smtp://mail.example.ae:587", true).is_err());
        assert!(check("smtp://mail.example.ae:587?tls=opportunistic", true).is_err());
        assert!(check("smtp://127.0.0.1:1025", true).is_ok(), "local mail catcher");
        assert!(check("smtp://localhost:25", true).is_ok());
        assert!(check("smtp://[::1]:25", true).is_ok());
        assert!(check("smtp://mail.example.ae:587", false).is_ok(), "development");
        assert!(check("not a url", false).is_err());
    }

    #[test]
    fn the_instance_server_is_read_from_its_url() {
        use super::{ClientId, Credentials, InstanceServer, Tls};
        let s = InstanceServer::parse("smtps://ops%40x.ae:p+%2Bs=%26&%C3%A9@mail.example.ae/books.example.ae").unwrap();
        assert_eq!((s.host.as_str(), s.port), ("mail.example.ae", 465));
        assert!(matches!(s.tls, Tls::Wrapper(_)) && s.hello == ClientId::Domain("books.example.ae".into()));
        assert!(s.login == Some(Credentials::new("ops@x.ae".into(), "p++s=&&\u{e9}".into())));
        let s = InstanceServer::parse("smtp://mail.example.ae?tls=required").unwrap();
        assert!(matches!(s.tls, Tls::Required(_)) && s.port == 587 && s.login.is_none());
        let s = InstanceServer::parse("smtp://127.0.0.1:1025").unwrap();
        assert!(matches!(s.tls, Tls::None) && s.port == 1025);
        for bad in ["smtp://mail.example.ae?TLS=required", "smtp://mail.example.ae?tls=yes", "http://mail.example.ae"] {
            assert!(InstanceServer::parse(bad).is_err(), "{bad}");
        }
    }
}
