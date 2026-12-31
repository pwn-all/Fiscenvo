// Strings for Settings → Preferences → About (which build of Fiscenvo runs). `ar` must cover every key of `en`.
export const en = {
	'about.title': 'About Fiscenvo',
	'about.version': 'Version {v}',
	'about.official': 'Official build',
	'about.community': 'Community build',
	'about.official_hint': 'Built and signed by the vendor’s release workflow. To confirm it, compare the program checksum below with the signed checksums of the release.',
	'about.community_hint': 'Built outside the vendor’s release workflow, from the source code or a modified copy. It is not the vendor’s official release.',
	'about.commit': 'Commit',
	'about.built': 'Built',
	'about.checksum': 'Program SHA-256',
	'about.unknown': 'Not recorded',
	'about.verify': 'How to verify a release'
};

export const ar: Record<keyof typeof en, string> = {
	'about.title': 'حول Fiscenvo',
	'about.version': 'الإصدار {v}',
	'about.official': 'إصدار رسمي',
	'about.community': 'إصدار مجتمعي',
	'about.official_hint': 'بُني ووُقّع ضمن مسار الإصدار لدى الجهة المطوّرة. للتأكد من ذلك، قارن المجموع الاختباري للبرنامج أدناه بالمجاميع الاختبارية الموقعة للإصدار.',
	'about.community_hint': 'بُني خارج مسار الإصدار لدى الجهة المطوّرة، من الشيفرة المصدرية أو من نسخة معدلة. وليس الإصدار الرسمي للجهة المطوّرة.',
	'about.commit': 'نسخة المصدر (commit)',
	'about.built': 'تاريخ البناء',
	'about.checksum': 'بصمة SHA-256 للبرنامج',
	'about.unknown': 'غير مسجّل',
	'about.verify': 'كيفية التحقق من إصدار البرنامج'
};
