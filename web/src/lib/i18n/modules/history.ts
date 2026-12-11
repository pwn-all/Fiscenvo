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
	'hist.hint': 'كل تغيير يُجرى على هذا السجل: من قام به، ومتى، وحالة كل حقل قبل التغيير وبعده. لا يمكن إجراء أي تغييرات دون ترك أثر هنا.',
	'hist.none': 'لم تطرأ أي تغييرات منذ تسجيلها.',
	'hist.failed': 'تعذر تحميل السجل.',
	'hist.unknown_user': 'مستخدم سابق',
	'hist.via': 'عبر {name}',
	'hist.to': 'تغيّر إلى',
	'hist.arrow': '←',
	'v.password_reused': 'لقد استخدمت هذه كلمة المرور مؤخرًا. اختر كلمة مرور لم تكن من بين آخر 5 كلمات مرور استخدمتها.',
	'v.too_common': 'من السهل جدًا تخمينها. تجنب الأحرف المتكررة أو المتتالية، والكلمات الشائعة التي تحتوي على أرقام، واسمك الموجود في عنوان بريدك الإلكتروني.',
	'exp.void_body': 'إنها موجودة في السجلات، لذا يتم إبطالها بدلاً من حذفها: تُحذف من السجلات والإقرارات الضريبية الآن، وتُحفظ في سلة المهملات مع سجلها طالما كان القانون يقتضي الاحتفاظ بالسجلات. يمكنك استعادتها.',
	'trash.voided': 'مُلغى',
	'trash.kept': 'كانت موجودة في السجلات: تم الاحتفاظ بها مع سجلها التاريخي، ولم يتم حذفها تلقائيًا أبدًا.',
	'trash.sub_kept': 'أما المصروفات التي كانت مسجلة بالفعل في الدفاتر، فيتم إلغاؤها بدلاً من ذلك: وتبقى هنا مع سجلها التاريخي طالما كان القانون يقتضي الاحتفاظ بالسجلات.'
};
