//! Outgoing email over SMTP (invitations, password reset, filing reviews, deadline reminders).
//!
//! Messages are bilingual plain text (English, then Arabic). They never contain business data from
//! encrypted records, only dates, roles and links, because reminders are sent with nobody logged in.

use lettre::message::{Attachment, Mailbox, MultiPart, SinglePart, header::ContentType};
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};

use crate::AppState;

pub struct Mailer {
    transport: AsyncSmtpTransport<Tokio1Executor>,
    from: Mailbox,
}

impl Mailer {
    /// `None` when `SMTP_URL` is not set: email features are then hidden in the UI.
    pub fn from_config(smtp_url: Option<&str>, from: &str) -> Option<Self> {
        let url = smtp_url?;
        let transport = match AsyncSmtpTransport::<Tokio1Executor>::from_url(url) {
            Ok(t) => t.build(),
            Err(e) => panic!("SMTP_URL is invalid: {e}"),
        };
        let from = from.parse().unwrap_or_else(|e| panic!("MAIL_FROM is invalid: {e}"));
        Some(Self { transport, from })
    }

    pub async fn send(&self, to: &str, subject: &str, body: String) -> Result<(), String> {
        let to: Mailbox = to.parse().map_err(|e| format!("bad recipient: {e}"))?;
        let message = Message::builder()
            .from(self.from.clone())
            .to(to)
            .subject(subject)
            .header(ContentType::TEXT_PLAIN)
            .body(body)
            .map_err(|e| e.to_string())?;
        self.transport.send(message).await.map(|_| ()).map_err(|e| e.to_string())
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

impl Mailer {
    pub async fn send_full(&self, m: &Outgoing) -> Result<(), String> {
        let bad = |e: String| format!("bad address: {e}");
        let from = match &m.from_name {
            Some(name) => Mailbox::new(Some(name.clone()), self.from.email.clone()),
            None => self.from.clone(),
        };
        let mut b = Message::builder().from(from).subject(&m.subject);
        for to in &m.to {
            b = b.to(to.parse().map_err(|e: lettre::address::AddressError| bad(e.to_string()))?);
        }
        for cc in &m.cc {
            b = b.cc(cc.parse().map_err(|e: lettre::address::AddressError| bad(e.to_string()))?);
        }
        if let Some(r) = &m.reply_to {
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
        self.transport.send(message).await.map(|_| ()).map_err(|e| e.to_string())
    }
}

/// Sends in the background; failures are logged, never block the request that triggered them.
pub fn send_later(st: &AppState, to: Vec<String>, subject: String, body: String) -> bool {
    let Some(mailer) = st.mailer.clone() else { return false };
    tokio::spawn(async move {
        for addr in to {
            if let Err(e) = mailer.send(&addr, &subject, body.clone()).await {
                tracing::warn!("email to {addr} failed: {e}");
            }
        }
    });
    true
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
    if kind == "vat" {
        ("VAT return", "إقرار ضريبة القيمة المضافة")
    } else {
        ("Corporate Tax return", "إقرار ضريبة الشركات")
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
