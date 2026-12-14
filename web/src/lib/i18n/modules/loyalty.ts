// Strings for loyalty points at the till. `ar` must cover every key of `en`.
export const en = {
	'loy.toggle': 'Loyalty points',
	'loy.toggle_hint': 'Customers chosen at the till earn points and pay with them. Their value waits as a liability until used or expired.',
	'loy.earn': 'Points per AED paid',
	'loy.value': 'Value of a point (AED)',
	'loy.expiry': 'Points last (months)',
	'loy.pay_with': 'Points: {points} ({worth})',
	'loy.pay_hint': 'The amount to pay with points.',
	'pos.tender.loyalty': 'Points',
	'pos.refund.loyalty': 'As points'
};

export const ar: Record<keyof typeof en, string> = {
	'loy.toggle': 'نقاط الولاء',
	'loy.toggle_hint': 'يحصل العملاء المختارون عند الكاشير على نقاط ويستخدمونها للدفع. وتبقى قيمة هذه النقاط مسجلة كالتزام حتى يتم استخدامها أو تنتهي صلاحيتها.',
	'loy.earn': 'النقاط مقابل كل درهم إماراتي مدفوع',
	'loy.value': 'قيمة النقطة (درهم إماراتي)',
	'loy.expiry': 'تنتهي صلاحية النقاط بعد (عدد الأشهر)',
	'loy.pay_with': 'النقاط: {points} ({worth})',
	'loy.pay_hint': 'المبلغ المطلوب دفعه بالنقاط.',
	'pos.tender.loyalty': 'النقاط',
	'pos.refund.loyalty': 'على شكل نقاط'
};
