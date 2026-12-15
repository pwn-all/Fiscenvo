// Strings for the bank's notifications (Bank page: bank feeds and lines). `ar` must cover every key of `en`.
export const en = {
	'bn.last': 'Last bank notification: {date}',
	'bn.toggle': 'Bank notifications',
	'bn.toggle_hint': 'New lines arrive as soon as the bank announces them, marked Notified until its statement brings them. The lines stay as you reconciled them.',
	'bn.on': 'Bank notifications turned on',
	'bn.off': 'Bank notifications turned off',
	'bn.refused': 'The bank does not send notifications for this connection. Load its accounts again to ask once more.',
	'bn.provisional': 'Notified',
	'bn.provisional_hint': 'From the bank’s notification: its statement has not brought this line yet.',
	'bank.format.notification': 'Bank notification'
};

export const ar: Record<keyof typeof en, string> = {
	'bn.last': 'آخر إشعار مصرفي: {date}',
	'bn.toggle': 'إشعارات البنك',
	'bn.toggle_hint': 'تظهر الأسطر الجديدة فور إعلان البنك عنها، وتُعلم بعلامة «تم الإخطار» حتى تظهر في كشف الحساب. وتبقى الأسطر كما قمت بمطابقتها.',
	'bn.on': 'تم تفعيل إشعارات البنك',
	'bn.off': 'تم إيقاف تشغيل الإشعارات المصرفية',
	'bn.refused': 'لا يرسل البنك إشعارات بخصوص هذا الاتصال. أعد تحميل حساباته لتكرار الطلب مرة أخرى.',
	'bn.provisional': 'تم الإخطار',
	'bn.provisional_hint': 'من إشعار البنك: لم يتضمن كشف الحساب هذا البند بعد.',
	'bank.format.notification': 'إشعار مصرفي'
};
