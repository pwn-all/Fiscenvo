// Strings for data residency (operator setting DATA_RESIDENCY=ae). `ar` must cover every key of `en`.
export const en = {
	'res.badge': 'Data stays in the UAE',
	'res.note': 'Data residency: company data only goes to the in-country services your operator has approved. The others are switched off.',
	'res.blocked': 'outside the UAE',
	'res.endpoint_hint': 'Data residency: the address must be one of the in-country hosts your operator has approved.',
	'res.lei_off': 'The GLEIF lookup is off: GLEIF is outside the UAE. Check the legal name yourself.',
	'err.residency_blocked': 'Blocked by data residency: this service is outside the hosts approved for the UAE.',
	'v.residency_blocked': 'Not an approved in-country service (data residency)'
};

export const ar: Record<keyof typeof en, string> = {
	'res.badge': 'البيانات تبقى داخل الإمارات',
	'res.note': 'إقامة البيانات: لا تُرسل بيانات الشركة إلا إلى الخدمات داخل الدولة التي اعتمدها المشغّل. أما الخدمات الأخرى فمعطّلة.',
	'res.blocked': 'خارج الإمارات',
	'res.endpoint_hint': 'إقامة البيانات: يجب أن يكون العنوان أحد الخوادم داخل الدولة التي اعتمدها المشغّل.',
	'res.lei_off': 'البحث في GLEIF معطّل لأن GLEIF خارج الإمارات. تحقّق من الاسم القانوني بنفسك.',
	'err.residency_blocked': 'محظور بسبب إقامة البيانات: هذه الخدمة خارج الخوادم المعتمدة داخل الإمارات.',
	'v.residency_blocked': 'ليست خدمة معتمدة داخل الدولة (إقامة البيانات)'
};
