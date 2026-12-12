// Strings for Settings → Services: the company's own accounts with outside services (Twilio, its own
// Telegram and WhatsApp bots, OAuth apps for moving from other apps, a bank bridge). `ar` must cover every
// key of `en`.
export const en = {
  "svc.tab": "Services",
  "svc.intro":
    "Accounts this company uses with outside services. Each is optional: without one, the company uses what the server operator set up, if anything.",
  "svc.admin_only": "Only owners and admins can see and change these services.",
  "svc.secure_note":
    "Stored encrypted. Secrets are never shown again, and API tokens cannot read or change these settings.",
  "svc.secret_kept": "A secret is stored. Leave empty to keep it.",
  "svc.test": "Test connection",
  "svc.test_ok": "The connection works",
  "svc.saved": "Saved",
  "svc.remove": "Remove",
  "svc.removed": "Removed",
  "svc.step_check": "Check",
  "svc.default": "Default: {value}",
  "svc.server_default": "Server default",
  "svc.residency":
    "This service is not on this server’s approved in-country list (data residency): it cannot be used.",

  "svc.phone.title": "Phone calls (Twilio)",
  "svc.phone.status_own": "Your own Twilio account {sid}",
  "svc.phone.status_server": "The server’s Twilio account",
  "svc.phone.status_none": "Not set up: only test calls in the browser",
  "svc.phone.step_account": "Account",
  "svc.phone.step_rules": "Calling rules",
  "svc.phone.account": "Twilio account",
  "svc.phone.own": "Our own Twilio account",
  "svc.phone.own_hint":
    "Calls come from your numbers and are billed to your account",
  "svc.phone.server": "The server’s account",
  "svc.phone.server_hint": "Set up by the server operator",
  "svc.phone.server_none": "None on this server",
  "svc.phone.sid": "Account SID",
  "svc.phone.sid_hint": "Starts with AC. Twilio console → Account info.",
  "svc.phone.token": "Auth token",
  "svc.phone.token_hint":
    "Twilio console → Account info. It also verifies Twilio’s status reports.",
  "svc.phone.numbers": "Caller numbers",
  "svc.phone.numbers_hint":
    "Numbers of this Twilio account in international format, one per line. Each call uses the one closest to the number called (a UAE number for UAE calls).",
  "svc.phone.hours": "Calling hours (UAE time)",
  "svc.phone.from": "From",
  "svc.phone.until": "Until",
  "svc.phone.hours_hint":
    "UAE telemarketing rules allow marketing calls between 9:00 and 18:00 (Cabinet Resolution 56 of 2024). Your company is responsible for its calls.",
  "svc.phone.max": "Longest call (minutes)",
  "svc.phone.max_hint":
    "1 to 60. On the server’s account, the server’s limit of {n} minutes is the most.",
  "svc.phone.remove_title": "Remove the company’s phone settings?",
  "svc.phone.remove_body":
    "Calls go back to the server’s account and rules, if any. The stored auth token is deleted.",

  "svc.bots.title": "Telegram and WhatsApp bots",
  "svc.bots.intro":
    "Your own bot answers your members under your company’s name. Without one, members use the server’s bot, if any. The assistant itself is switched on in Settings → Integrations.",
  "svc.bots.status_own": "Your own: {names}",
  "svc.bots.status_server": "The server’s bots",
  "svc.bots.status_none": "No bot",
  "svc.bots.no_key":
    "The server operator must set MESSENGER_KEY on the server before companies can add their own bots (docs/MESSENGERS.md).",
  "svc.bots.platform": "Messenger",
  "svc.bots.own": "Your own bot",
  "svc.bots.server": "The server’s bot",
  "svc.bots.none": "No bot",
  "svc.bots.tg_token": "Bot token",
  "svc.bots.tg_token_hint":
    "From @BotFather: send /newbot, choose a name, then copy the token.",
  "svc.bots.tg_webhook_hint":
    "Registered with Telegram automatically. If the server’s address changes, press Test connection.",
  "svc.bots.wa_phone_id": "Phone number ID",
  "svc.bots.wa_phone_id_hint": "Your Meta app → WhatsApp → API setup.",
  "svc.bots.wa_token": "Permanent access token",
  "svc.bots.wa_token_hint":
    "A system user with the whatsapp_business_messaging permission (Business settings → System users).",
  "svc.bots.wa_secret": "App secret",
  "svc.bots.wa_secret_hint": "Your Meta app → App settings → Basic.",
  "svc.bots.webhook": "Webhook URL",
  "svc.bots.verify_token": "Verify token",
  "svc.bots.wa_webhook_hint":
    "In your Meta app: WhatsApp → Configuration → Webhook. Enter this callback URL and verify token, then subscribe to messages.",
  "svc.bots.unusable":
    "Stored under a server key that was replaced: enter it again.",
  "svc.bots.remove_title": "Remove this bot?",
  "svc.bots.remove_body":
    "Chats linked through it are disconnected. Members can link again through the server’s bot, if there is one.",

  "svc.mig.title": "Apps for moving from Zoho Books, QuickBooks and Xero",
  "svc.mig.intro":
    "Register an OAuth app with the provider and enter its client ID and secret. It is only used to read your data when you move to Fiscenvo (Settings → Data).",
  "svc.mig.status_own": "Your own: {names}",
  "svc.mig.status_server": "The server’s apps",
  "svc.mig.status_none": "Not set up: Tally import only",
  "svc.mig.source": "Provider",
  "svc.mig.own": "Your own app",
  "svc.mig.server": "The server’s app",
  "svc.mig.none": "Not set up",
  "svc.mig.redirect": "Redirect URI",
  "svc.mig.redirect_hint": "Register exactly this address in the app.",
  "svc.mig.client_id": "Client ID",
  "svc.mig.client_secret": "Client secret",
  "svc.mig.no_test":
    "These apps cannot be tested without signing in at the provider: the move checks them when it starts.",
  "svc.mig.remove_title": "Remove this app?",
  "svc.mig.remove_body":
    "Moves from this provider use the server’s app again, if there is one. The stored secret is deleted.",

  "svc.bridge.title": "Bank bridge",
  "svc.bridge.intro":
    "Bank feeds reach banks through a bank bridge, a separate service (docs/BANK-CONNECTORS.md). Enter your own, or leave it to the server operator.",
  "svc.bridge.status_own": "Your own bridge {host}",
  "svc.bridge.status_server": "The server’s bridge",
  "svc.bridge.status_none": "Not set up: bank statement files only",
  "svc.bridge.url": "Bridge URL",
  "svc.bridge.url_hint": "A public https address.",
  "svc.bridge.token": "Access token",
  "svc.bridge.token_hint":
    "The bearer token the bridge expects from this server.",
  "svc.bridge.connected_note":
    "The bridge cannot change while banks are connected through it: disconnect them on the Bank page first.",
  "svc.bridge.test_ok": "Bridge reached: {n} bank providers",
  "svc.bridge.remove_title": "Remove the company’s bridge?",
  "svc.bridge.remove_body":
    "Bank feeds use the server’s bridge again, if there is one. The stored token is deleted.",

  "err.messenger_key_missing":
    "The server operator must set MESSENGER_KEY first.",
  "err.bot_not_configured": "Save the bot first.",
  "err.messenger_rejected": "The messenger refused the bot’s credentials.",
  "err.bridge_not_configured": "Save the bridge first.",
  "err.bank_feeds_connected":
    "Disconnect the bank feeds before changing the bridge.",
  "err.bridge_changed":
    "The bank bridge changed while you were connecting. Connect again.",
  "err.telephony_failed":
    "Twilio refused the request. Check the account SID and auth token.",
  "err.telephony_unavailable": "Twilio could not be reached. Try again later.",
  "v.public_https": "Use a public https address",
  "v.rejected": "Refused by the provider: check it and try again",
};

export const ar: Record<keyof typeof en, string> = {
  "svc.tab": "الخدمات",
  "svc.intro":
    "الحسابات التي تستخدمها هذه الشركة مع الخدمات الخارجية. كل منها اختياري: في حالة عدم وجود حساب، تستخدم الشركة ما قام مشغل الخادم بإعداده، إن وجد.",
  "svc.admin_only": "لا يمكن إلا للمالكين والمسؤولين عرض هذه الخدمات وتغييرها.",
  "svc.secure_note":
    "يتم تخزينها مشفرة. لا يتم عرض الأسرار أبدًا مرة أخرى، ولا يمكن لرموز API قراءة هذه الإعدادات أو تغييرها.",
  "svc.secret_kept": "يتم تخزين سر. اترك الحقل فارغًا للاحتفاظ به.",
  "svc.test": "اختبار الاتصال",
  "svc.test_ok": "الاتصال يعمل",
  "svc.saved": "تم الحفظ",
  "svc.remove": "إزالة",
  "svc.removed": "تمت الإزالة",
  "svc.step_check": "المراجعة",
  "svc.default": "الافتراضي: {value}",
  "svc.server_default": "افتراضي الخادم",
  "svc.residency":
    "هذه الخدمة غير مدرجة في قائمة الخدمات المحلية المعتمدة لهذا الخادم (موقع تخزين البيانات): ولا يمكن استخدامها.",

  "svc.phone.title": "المكالمات الهاتفية (Twilio)",
  "svc.phone.status_own": "حساب Twilio الخاص بك {sid}",
  "svc.phone.status_server": "حساب Twilio الخاص بالخادم",
  "svc.phone.status_none": "لم يتم الإعداد: اختبار المكالمات في المتصفح فقط",
  "svc.phone.step_account": "الحساب",
  "svc.phone.step_rules": "قواعد الاتصال",
  "svc.phone.account": "حساب Twilio",
  "svc.phone.own": "حساب Twilio الخاص بنا",
  "svc.phone.own_hint":
    "تأتي المكالمات من أرقامك ويتم تحميل تكاليفها على حسابك",
  "svc.phone.server": "حساب الخادم",
  "svc.phone.server_hint": "يتم إعدادها بواسطة مشغل الخادم",
  "svc.phone.server_none": "لا يوجد أي منها على هذا الخادم",
  "svc.phone.sid": "معرّف الحساب (Account SID)",
  "svc.phone.sid_hint": "تبدأ بالحروف AC. وحدة تحكم Twilio → معلومات الحساب.",
  "svc.phone.token": "رمز المصادقة (Auth token)",
  "svc.phone.token_hint":
    "وحدة التحكم في Twilio → معلومات الحساب. كما أنها تتحقق من تقارير حالة Twilio.",
  "svc.phone.numbers": "أرقام المتصل",
  "svc.phone.numbers_hint":
    "أرقام حساب Twilio هذا بالصيغة الدولية، رقم واحد في كل سطر. تستخدم كل مكالمة الرقم الأقرب إلى الرقم المتصل به (رقم إماراتي للمكالمات داخل الإمارات).",
  "svc.phone.hours": "ساعات العمل (بتوقيت الإمارات العربية المتحدة)",
  "svc.phone.from": "من",
  "svc.phone.until": "حتى",
  "svc.phone.hours_hint":
    "تسمح قواعد التسويق عبر الهاتف في الإمارات العربية المتحدة بإجراء المكالمات التسويقية بين الساعة 9:00 و18:00 (قرار مجلس الوزراء رقم 56 لعام 2024). تتحمل شركتك المسؤولية عن مكالماتها.",
  "svc.phone.max": "أطول مكالمة (بالدقائق)",
  "svc.phone.max_hint":
    "من 1 إلى 60. في حساب الخادم، الحد الأقصى المسموح به هو {n} دقيقة.",
  "svc.phone.remove_title": "هل تريد إزالة إعدادات هاتف الشركة؟",
  "svc.phone.remove_body":
    "تُرجع المكالمات إلى حساب الخادم وقواعده، إن وجدت. ويتم حذف رمز المصادقة المخزّن.",

  "svc.bots.title": "روبوتات Telegram وWhatsApp",
  "svc.bots.intro":
    "يقوم الروبوت الخاص بك بالرد على أعضاء مجتمعك باسم شركتك. وفي حالة عدم وجود روبوت خاص بك، يستخدم الأعضاء روبوت الخادم، إن وجد. يتم تشغيل المساعد نفسه من خلال «الإعدادات» → «التكاملات».",
  "svc.bots.status_own": "الخاص بكم: {names}",
  "svc.bots.status_server": "بوتات الخادم",
  "svc.bots.status_none": "لا يوجد بوت",
  "svc.bots.no_key":
    "يجب على مشغل الخادم تعيين MESSENGER_KEY على الخادم قبل أن تتمكن الشركات من إضافة روبوتاتها الخاصة (docs/MESSENGERS.md).",
  "svc.bots.platform": "تطبيق المراسلة",
  "svc.bots.own": "البوت الخاص بكم",
  "svc.bots.server": "بوت الخادم",
  "svc.bots.none": "لا يوجد بوت",
  "svc.bots.tg_token": "رمز البوت",
  "svc.bots.tg_token_hint":
    "من @BotFather: أرسل /newbot، واختر اسمًا، ثم انسخ الرمز المميز.",
  "svc.bots.tg_webhook_hint":
    "يتم التسجيل في Telegram تلقائيًا. إذا تغير عنوان الخادم، فاضغط على «اختبار الاتصال».",
  "svc.bots.wa_phone_id": "معرّف رقم الهاتف",
  "svc.bots.wa_phone_id_hint":
    "تطبيق Meta الخاص بك → WhatsApp → إعداد واجهة برمجة التطبيقات (API).",
  "svc.bots.wa_token": "رمز الوصول الدائم",
  "svc.bots.wa_token_hint":
    "مستخدم نظام يتمتع بإذن whatsapp_business_messaging (إعدادات الأعمال → مستخدمو النظام).",
  "svc.bots.wa_secret": "سرّ التطبيق",
  "svc.bots.wa_secret_hint": "تطبيق Meta الخاص بك → إعدادات التطبيق → أساسيات.",
  "svc.bots.webhook": "عنوان Webhook",
  "svc.bots.verify_token": "رمز التحقق",
  "svc.bots.wa_webhook_hint":
    "في تطبيق Meta الخاص بك: WhatsApp → التكوين → Webhook. أدخل عنوان رد الاستدعاء (Callback URL) وتحقق من الرمز المميز، ثم اشترك في الرسائل.",
  "svc.bots.unusable": "تم تخزينها تحت مفتاح خادم تم استبداله: أدخله مرة أخرى.",
  "svc.bots.remove_title": "إزالة هذا البوت؟",
  "svc.bots.remove_body":
    "يتم قطع اتصال الدردشات المرتبطة بها. يمكن للأعضاء إعادة الاتصال من خلال روبوت الخادم، إن وجد.",

  "svc.mig.title": "تطبيقات للانتقال من Zoho Books وQuickBooks وXero",
  "svc.mig.intro":
    "قم بتسجيل تطبيق OAuth لدى المزود وأدخل معرّف العميل والرمز السري الخاص به. ولا يُستخدم هذا التطبيق إلا لقراءة بياناتك عند الانتقال إلى Fiscenvo (الإعدادات → البيانات).",
  "svc.mig.status_own": "الخاصة بكم: {names}",
  "svc.mig.status_server": "تطبيقات الخادم",
  "svc.mig.status_none": "غير معدة: استيراد Tally فقط",
  "svc.mig.source": "المزوّد",
  "svc.mig.own": "التطبيق الخاص بكم",
  "svc.mig.server": "تطبيق الخادم",
  "svc.mig.none": "غير مُعدّ",
  "svc.mig.redirect": "عنوان إعادة التوجيه (Redirect URI)",
  "svc.mig.redirect_hint": "قم بتسجيل هذا العنوان بالضبط في التطبيق.",
  "svc.mig.client_id": "معرّف العميل (Client ID)",
  "svc.mig.client_secret": "سرّ العميل (Client secret)",
  "svc.mig.no_test":
    "لا يمكن اختبار هذه التطبيقات دون تسجيل الدخول لدى المزود: حيث يقوم التطبيق بالتحقق منها عند بدء التشغيل.",
  "svc.mig.remove_title": "إزالة هذا التطبيق؟",
  "svc.mig.remove_body":
    "تستخدم العمليات التي يقوم بها هذا المزود تطبيق الخادم مرة أخرى، إن وجد. ويتم حذف السر المخزن.",

  "svc.bridge.title": "جسر البنوك",
  "svc.bridge.intro":
    "تصل موجزات البنوك إلى البنوك عبر جسر مصرفي، وهي خدمة منفصلة (docs/BANK-CONNECTORS.md). أدخل جسرك الخاص، أو اترك الأمر لمشغل الخادم.",
  "svc.bridge.status_own": "جسر خاص بك {host}",
  "svc.bridge.status_server": "جسر الخادم",
  "svc.bridge.status_none": "غير معدة: ملفات كشوف الحسابات المصرفية فقط",
  "svc.bridge.url": "عنوان الجسر",
  "svc.bridge.url_hint": "عنوان https عام.",
  "svc.bridge.token": "رمز الوصول",
  "svc.bridge.token_hint":
    "الرمز المميز لحامل الترخيص الذي يتوقعه الجسر من هذا الخادم.",
  "svc.bridge.connected_note":
    "لا يمكن تغيير الجسر أثناء اتصال البنوك من خلاله: قم بفصلها أولاً من صفحة «البنوك».",
  "svc.bridge.test_ok": "تم الوصول إلى الجسر: {n} مزودي الخدمات المصرفية",
  "svc.bridge.remove_title": "إزالة جسر الشركة؟",
  "svc.bridge.remove_body":
    "تستخدم موجزات البيانات المصرفية جسر الخادم مرة أخرى، إن وجد. ويتم حذف الرمز المميز المخزن.",

  "err.messenger_key_missing": "يجب على مشغل الخادم تعيين MESSENGER_KEY أولاً.",
  "err.bot_not_configured": "احفظ البوت أولاً.",
  "err.messenger_rejected": "رفض برنامج المراسلة بيانات اعتماد الروبوت.",
  "err.bridge_not_configured": "احفظ الجسر أولاً.",
  "err.bank_feeds_connected": "افصل موجزات البيانات المصرفية قبل تغيير الجسر.",
  "err.bridge_changed":
    "تم تغيير جسر البنك أثناء عملية الاتصال. يرجى إعادة الاتصال.",
  "err.telephony_failed":
    "رفضت Twilio الطلب. تحقق من معرّف الحساب (SID) ورمز المصادقة (auth token).",
  "err.telephony_unavailable": "تعذر الوصول إلى Twilio. يرجى المحاولة لاحقًا.",
  "v.public_https": "استخدم عنوان https عامًا",
  "v.rejected": "تم رفضها من قبل المزود: تحقق منها وحاول مرة أخرى",
};
