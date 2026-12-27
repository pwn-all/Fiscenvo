// What any form asks or tells while it is filled in: amounts and dates that look wrong, and signing in again over it.
export const en = {
	'form.unclear_amount': '“{typed}” can mean {whole} or {part}. Write {whole} or {part}.',
	'form.date_title': 'Is {date} right?',
	'form.date_body': 'This date is more than a year from today. The document counts in the period of its date.',
	'form.date_yes': 'The date is right',
	'auth.again_title': 'Sign in to continue',
	'auth.again_sub': 'This page and what you typed in it stay as they are. Sign in as {email}, then save.',
	'auth.again_leave': 'Leave this page'
} as const;

export const ar: Record<keyof typeof en, string> = {
	'form.unclear_amount': '«{typed}» قد تعني {whole} أو {part}. اكتب {whole} أو {part}.',
	'form.date_title': 'هل {date} صحيح؟',
	'form.date_body': 'يبعد هذا التاريخ أكثر من سنة عن اليوم. يُحتسب المستند في فترة تاريخه.',
	'form.date_yes': 'التاريخ صحيح',
	'auth.again_title': 'سجّل الدخول للمتابعة',
	'auth.again_sub': 'تبقى هذه الصفحة وما كتبته فيها كما هي. سجّل الدخول باسم {email} ثم احفظ.',
	'auth.again_leave': 'مغادرة هذه الصفحة'
};
