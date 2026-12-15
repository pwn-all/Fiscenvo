//! Outgoing email over SMTP.
//!
//! Two transports. The instance server (`SMTP_URL`) carries system mail: registration, email
//! verification, password reset, invitations, security notices and the tax deadline reminders sent
//! with nobody logged in. A company's own server (`smtp.rs`), when an owner or admin configured one,
//! carries everything sent on behalf of the company while its key is available: documents to
//! customers, payment reminders, purchase orders, review requests and team notifications.
//! System messages are bilingual plain text and never contain business data from encrypted records.

use std::sync::Arc;

use lettre::message::{Attachment, Mailbox, MultiPart, SinglePart, header::ContentType};
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};

use crate::AppState;

enum Transport {
    Instance(AsyncSmtpTransport<Tokio1Executor>),
    Company(crate::smtp::Server),
}

pub struct Mailer {
    transport: Transport,
    from: Mailbox,
    /// The company's reply-to setting; wins over the one a message asks for.
    reply_to: Option<Mailbox>,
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
        let transport = match AsyncSmtpTransport::<Tokio1Executor>::from_url(url) {
            Ok(t) => t.build(),
            Err(e) => panic!("SMTP_URL is invalid: {e}"),
        };
        let from = from.parse().unwrap_or_else(|e| panic!("MAIL_FROM is invalid: {e}"));
        Some(Self { transport: Transport::Instance(transport), from, reply_to: None })
    }

    pub fn company(server: crate::smtp::Server, from: Mailbox, reply_to: Option<Mailbox>) -> Self {
        Self { transport: Transport::Company(server), from, reply_to }
    }

    /// A company server's failures come back as a category (`connect_failed`, `tls_failed`,
    /// `auth_failed`, `rejected`), never as the server's own text.
    async fn deliver(&self, message: Message) -> Result<(), String> {
        match &self.transport {
            Transport::Instance(t) => t.send(message).await.map(|_| ()).map_err(|e| e.to_string()),
            Transport::Company(s) => s.send(message).await.map_err(String::from),
        }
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

/// Sends system mail in the background through the instance server; failures are logged, never
/// block the request that triggered them.
pub fn send_later(st: &AppState, to: Vec<String>, subject: String, body: String) -> bool {
    send_later_with(st.mailer.clone(), to, subject, body)
}

/// Like `send_later`, through a given mailer (a company's: see `smtp::mailer`).
pub fn send_later_with(mailer: Option<Arc<Mailer>>, to: Vec<String>, subject: String, body: String) -> bool {
    let Some(mailer) = mailer else { return false };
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
pub fn tax_unpaid(
    kind: &str,
    period_end: time::Date,
    due: time::Date,
    outstanding: rust_decimal::Decimal,
) -> (String, String) {
    let (en, ar) = kind_label(kind);
    (
        format!("UNPAID: {en} for the period ending {period_end} / غير مدفوعة"),
        format!(
            "AED {outstanding} of the {en} for the period ending {period_end} was due on {due} and is not paid. Late payment \
             is charged at 14% a year, monthly. Record the payment in the FTA account once made.\n\n\
             كان مبلغ {outstanding} درهم إماراتي من {ar} للفترة المنتهية في {period_end} مستحقًا في {due} ولم يتم سداده. يُفرض على المدفوعات المتأخرة فائدة بنسبة 14% سنويًا، تُحتسب شهريًّا. قم بتسجيل الدفعة في حساب FTA فور سدادها."
        ),
    )
}

/// A credit (excess recoverable tax) that lapses soon (Decree-Law 8/2017 Art. 74(3)).
pub fn credit_lapses(
    kind: &str,
    origin_end: time::Date,
    expires: time::Date,
    remaining: rust_decimal::Decimal,
) -> (String, String) {
    let (en, ar) = kind_label(kind);
    (
        format!("Tax credit lapses on {expires} / انقضاء مدة سريان الائتمان الضريبي"),
        format!(
            "AED {remaining} of credit from the {en} for the period ending {period} can be refunded or used until {expires}; \
             after that day the right to it lapses. Apply for a refund on EmaraTax before then.\n\n\
             يمكن استرداد أو استخدام رصيد بقيمة {remaining} درهم إماراتي من {ar} للفترة المنتهية في {period} حتى {expires}؛ وبعد ذلك التاريخ يسقط الحق في ذلك. تقدم بطلب استرداد المبلغ على EmaraTax قبل ذلك التاريخ.",
            period = origin_end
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
}
