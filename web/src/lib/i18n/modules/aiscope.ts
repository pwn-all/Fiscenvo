// Strings for the per-company AI switch and AI connector scoping. `ar` must cover every key of `en`.
export const en = {
	'aisc.title': 'AI for this company',
	'aisc.on': 'On',
	'aisc.off': 'Off',
	'aisc.off_intro':
		'AI is off. Nothing from this company is sent to an AI provider, and no AI app or API token can open it. Receipt reading on your device keeps working.',
	'aisc.on_intro': 'AI is on for this company. Only the features and connections you set up below can use it.',
	'aisc.enabled_by': 'Switched on by {name} on {date}.',
	'aisc.consent':
		'I am an owner or administrator of this company. I decide to switch AI on and take responsibility for it: company data may be processed by the AI provider and the AI apps we connect, under their terms. AI is optional and can be switched off at any time.',
	'aisc.consent_required': 'Confirm that you take responsibility first.',
	'aisc.turn_on': 'Switch AI on',
	'aisc.turn_off': 'Switch AI off',
	'aisc.off_title': 'Switch AI off for this company?',
	'aisc.off_body':
		'Every AI app and API token loses access to this company at once, and the company key is rotated. AI features stop working here until an owner or admin switches AI on again. Other companies are not affected.',
	'aisc.turned_on': 'AI is on for this company',
	'aisc.turned_off': 'AI is off for this company',
	'aisc.admin_only': 'Only an owner or admin can switch AI on or off.',
	'aisc.tokens_off': 'AI is off for this company, so no AI app or API token can reach it.',
	'aisc.tokens_go': 'Switch it on in Settings → AI assistant',
	'aisc.companies': 'Companies',
	'aisc.companies_hint': 'Only companies where AI is switched on can be chosen.',
	'aisc.other_company': 'another company',
	'aisc.pick_one': 'Choose at least one company.',
	'err.ai_disabled': 'AI is switched off for this company. An owner or admin can switch it on in Settings → AI assistant.'
};

export const ar: Record<keyof typeof en, string> = {
	'aisc.title': 'الذكاء الاصطناعي لهذه الشركة',
	'aisc.on': 'مفعّل',
	'aisc.off': 'متوقف',
	'aisc.off_intro':
		'الذكاء الاصطناعي متوقف. لا يُرسل أي شيء من هذه الشركة إلى مزوّد ذكاء اصطناعي، ولا يمكن لأي تطبيق ذكاء اصطناعي أو رمز وصول فتحها. قراءة الإيصالات على جهازك تبقى تعمل.',
	'aisc.on_intro': 'الذكاء الاصطناعي مفعّل لهذه الشركة. لا يستخدمه إلا الميزات والاتصالات التي تعدّها أدناه.',
	'aisc.enabled_by': 'فعّله {name} في {date}.',
	'aisc.consent':
		'أنا مالك هذه الشركة أو مسؤول فيها. أقرر تفعيل الذكاء الاصطناعي وأتحمّل المسؤولية عن ذلك: قد يعالج مزوّد الذكاء الاصطناعي وتطبيقات الذكاء الاصطناعي التي نربطها بيانات الشركة وفق شروطها. الذكاء الاصطناعي اختياري ويمكن إيقافه في أي وقت.',
	'aisc.consent_required': 'أكّد أولًا أنك تتحمّل المسؤولية.',
	'aisc.turn_on': 'تفعيل الذكاء الاصطناعي',
	'aisc.turn_off': 'إيقاف الذكاء الاصطناعي',
	'aisc.off_title': 'إيقاف الذكاء الاصطناعي لهذه الشركة؟',
	'aisc.off_body':
		'يفقد كل تطبيق ذكاء اصطناعي وكل رمز API إمكانية الوصول إلى هذه الشركة فورًا، ويُغيَّر مفتاح الشركة. تتوقف ميزات الذكاء الاصطناعي هنا حتى يعيد المالك أو المسؤول تفعيله. لا تتأثر الشركات الأخرى.',
	'aisc.turned_on': 'تم تفعيل الذكاء الاصطناعي لهذه الشركة',
	'aisc.turned_off': 'تم إيقاف الذكاء الاصطناعي لهذه الشركة',
	'aisc.admin_only': 'يمكن للمالك أو المسؤول فقط تفعيل الذكاء الاصطناعي أو إيقافه.',
	'aisc.tokens_off': 'الذكاء الاصطناعي متوقف لهذه الشركة، لذلك لا يمكن لأي تطبيق ذكاء اصطناعي أو رمز وصول الوصول إليها.',
	'aisc.tokens_go': 'فعّله من الإعدادات ← المساعد الذكي',
	'aisc.companies': 'الشركات',
	'aisc.companies_hint': 'يمكن اختيار الشركات المفعّل فيها الذكاء الاصطناعي فقط.',
	'aisc.other_company': 'شركة أخرى',
	'aisc.pick_one': 'اختر شركة واحدة على الأقل.',
	'err.ai_disabled': 'الذكاء الاصطناعي متوقف لهذه الشركة. يمكن للمالك أو المسؤول تفعيله من الإعدادات ← المساعد الذكي.'
};
