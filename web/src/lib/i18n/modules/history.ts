// Strings for the amendment history of records, voided records and the password rules. `ar` must cover every key of `en`.
export const en = {
	'hist.title': 'History',
	'hist.hint': 'Every change to this record: who made it, when, and each field before and after. Changes cannot be made without leaving a trace here.',
	'hist.none': 'No changes since it was recorded.',
	'hist.failed': 'The history could not be loaded.',
	'hist.unknown_user': 'A former user',
	'hist.via': 'via {name}',
	'hist.to': 'changed to',
	'hist.arrow': '→',
	'v.password_reused': 'You used this password recently. Choose one that is not among your last 5 passwords.',
	'v.too_common': 'Too easy to guess. Avoid repeated or sequential characters, a common word with numbers, and the name in your email address.',
	'exp.void_body': 'It is in the books, so it is voided rather than deleted: it leaves the books and the tax returns now, and is kept in the trash with its history for as long as the law requires records. You can restore it.',
	'trash.voided': 'Voided',
	'trash.kept': 'Was in the books: kept with its history, never deleted automatically.',
	'trash.sub_kept': 'Expenses that were already in the books are voided instead: they stay here with their history for as long as the law requires records.'
};

export const ar: Record<keyof typeof en, string> = {
	'hist.title': 'سجل التغييرات',
	'hist.hint': 'كل تغيير على هذا السجل: من أجراه ومتى، وكل حقل قبل التغيير وبعده. لا يمكن إجراء أي تغيير دون أن يترك أثرًا هنا.',
	'hist.none': 'لا توجد تغييرات منذ تسجيله.',
	'hist.failed': 'تعذّر تحميل السجل.',
	'hist.unknown_user': 'مستخدم سابق',
	'hist.via': 'عبر {name}',
	'hist.to': 'تغيّر إلى',
	'hist.arrow': '←',
	'v.password_reused': 'استخدمت كلمة المرور هذه مؤخرًا. اختر كلمة مرور ليست من بين آخر 5 كلمات مرور استخدمتها.',
	'v.too_common': 'سهلة التخمين. تجنّب الأحرف المكررة أو المتتالية، والكلمات الشائعة مع الأرقام، والاسم الوارد في بريدك الإلكتروني.',
	'exp.void_body': 'هذا المصروف مسجّل في الدفاتر، لذلك يُلغى بدلًا من حذفه: يخرج الآن من الدفاتر والإقرارات الضريبية، ويُحتفظ به في سلة المحذوفات مع سجل تغييراته طوال المدة التي يفرضها القانون لحفظ السجلات. يمكنك استعادته.',
	'trash.voided': 'مُلغى',
	'trash.kept': 'كان مسجّلًا في الدفاتر: يُحتفظ به مع سجل تغييراته ولا يُحذف تلقائيًا أبدًا.',
	'trash.sub_kept': 'أما المصروفات المسجّلة في الدفاتر فتُلغى بدلًا من ذلك: تبقى هنا مع سجل تغييراتها طوال المدة التي يفرضها القانون لحفظ السجلات.'
};
