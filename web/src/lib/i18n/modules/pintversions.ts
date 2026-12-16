// Strings for the PINT AE release e-invoices follow (docs/E-INVOICING.md "PINT AE versions"): the setting, the service
// accounting code the legacy release asks of services, and its refusals. `ar` must cover every key of `en`.
export const en = {
	'pv.title': 'PINT AE rules version',
	'pv.intro': 'Choose the version your e-invoicing service provider validates. E-invoices you issue from now on follow it; issued ones keep theirs.',
	'pv.current': 'Current: PINT AE {version}',
	'pv.current_hint': 'The latest release. Keep it unless your provider still validates the previous one.',
	'pv.legacy': 'Legacy: PINT AE {version}',
	'pv.legacy_hint': 'The previous release, which some providers and public validators still run. Services then need a service accounting code.',
	'pv.service_code': 'Service accounting code',
	'pv.service_code_hint': 'Only needed when your e-invoices follow the legacy PINT AE version (Settings → E-invoicing).',
	'mnd.miss.service_code': 'service accounting code',
	'v.pint_legacy': 'Not accepted by the legacy PINT AE version your e-invoices follow: change it, or choose the current version in Settings → E-invoicing',
	'v.pint_legacy_rounding': 'The legacy PINT AE version rounds this line differently and its validators would reject it: change the quantity or price, or choose the current version in Settings → E-invoicing'
};

export const ar: Record<keyof typeof en, string> = {
	'pv.title': 'إصدار قواعد PINT AE',
	'pv.intro': 'اختر الإصدار الذي يقره مزود خدمة الفواتير الإلكترونية الخاص بك. وستتبع الفواتير الإلكترونية التي تصدرها من الآن فصاعدًا هذا الإصدار؛ أما الفواتير الصادرة سابقًا فستحتفظ بإصدارها الحالي.',
	'pv.current': 'الحالي: PINT AE {version}',
	'pv.current_hint': 'أحدث إصدار. احتفظ به ما لم يكن مزود الخدمة الخاص بك لا يزال يقبل الإصدار السابق.',
	'pv.legacy': 'الإصدار القديم: PINT AE {version}',
	'pv.legacy_hint': 'الإصدار السابق، الذي لا يزال بعض مقدمي الخدمات والجهات العامة المعنية بالتحقق من صحة الفواتير يستخدمونه. وفي هذه الحالة، تحتاج الخدمات إلى رمز محاسبة الخدمة.',
	'pv.service_code': 'رمز محاسبة الخدمات',
	'pv.service_code_hint': 'لا يلزم ذلك إلا عندما تتبع الفواتير الإلكترونية الخاصة بك الإصدار القديم من PINT AE (الإعدادات → الفوترة الإلكترونية).',
	'mnd.miss.service_code': 'رمز محاسبة الخدمات',
	'v.pint_legacy': 'غير مقبولة من قبل الإصدار القديم من PINT AE الذي تتبعه فواتيرك الإلكترونية: قم بتغييرها، أو اختر الإصدار الحالي في الإعدادات → الفوترة الإلكترونية',
	'v.pint_legacy_rounding': 'يقوم الإصدار القديم من PINT AE بتقريب هذا البند بطريقة مختلفة، مما يؤدي إلى رفضه من قبل أدوات التحقق: قم بتغيير الكمية أو السعر، أو اختر الإصدار الحالي في الإعدادات → الفوترة الإلكترونية'
};
