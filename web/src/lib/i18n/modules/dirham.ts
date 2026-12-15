// Strings for the UAE Dirham sign as a display option. `ar` must cover every key of `en`.
export const en = {
	'dh.toggle': 'Show AED amounts with the Dirham sign {sign}',
	'dh.hint': 'In the app and on PDFs, instead of "AED". E-invoices keep the code AED, receipt printers print AED.'
};

export const ar: Record<keyof typeof en, string> = {
	'dh.toggle': 'عرض المبالغ بالدرهم الإماراتي مع علامة الدرهم {sign}',
	'dh.hint': 'في التطبيق وملفات PDF، تُستخدم بدلاً من «AED». تحتفظ الفواتير الإلكترونية بالرمز AED، بينما تطبع طابعات الإيصالات «AED».'
};
