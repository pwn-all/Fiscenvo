// Strings for tax documents: debit notes (sales and supplier), customs permits and the reverse-charge
// statement of Executive Regulation Art. 59(1)(l). `ar` must cover every key of `en`.
export const en = {
	'dn.create': 'Create debit note',
	'dn.badge': 'Debit note',
	'dn.section': 'Debit note details',
	'dn.hint': 'A debit note is an additional tax invoice for the extra amount: enter only the increase on its lines. Its VAT counts in the period of its own date.',
	'dn.original_number': 'Original invoice number',
	'dn.original_date': 'Original invoice date',
	'dn.reason_code': 'Reason',
	'dn.reason': 'Explanation',
	'p.debit_note': 'Tax Invoice · Debit Note',
	'p.debit_note_simplified': 'Simplified Tax Invoice · Debit Note',
	'p.debit_note_out_of_scope': 'Debit Note',
	'p.rc.3': 'Reverse charge: the recipient is required to account for the VAT on this supply (Article 48(3) of Federal Decree-Law No. 8 of 2017).',
	'p.rc.8': 'Reverse charge: the recipient is required to account for the VAT on this supply (Article 48(8) of Federal Decree-Law No. 8 of 2017).',
	'exp.doc_kind': 'Document',
	'exp.doc.invoice': 'Invoice',
	'exp.doc.credit_note': 'Credit note',
	'exp.doc.debit_note': 'Debit note',
	'exp.debit_note_hint': 'A debit note is an extra invoice from the supplier that raises an earlier one: enter only the increase.',
	'exp.original_document': 'Supplier invoice it adjusts',
	'exp.permit_no': 'Customs declaration number',
	'exp.permit_no_hint': 'The import permit on the customs declaration. It goes in the FTA Audit File.'
};

export const ar: Record<keyof typeof en, string> = {
	'dn.create': 'إنشاء إشعار مدين',
	'dn.badge': 'إشعار مدين',
	'dn.section': 'تفاصيل الإشعار المدين',
	'dn.hint': 'إشعار مدين هو فاتورة ضريبية إضافية للمبلغ الزائد: أدخل الزيادة فقط في أسطرها. ويتم احتساب ضريبة القيمة المضافة الخاصة بها في الفترة التي تقع فيها تاريخها.',
	'dn.original_number': 'رقم الفاتورة الأصلية',
	'dn.original_date': 'تاريخ الفاتورة الأصلية',
	'dn.reason_code': 'السبب',
	'dn.reason': 'التوضيح',
	'p.debit_note': 'فاتورة ضريبية · إشعار مدين',
	'p.debit_note_simplified': 'الفاتورة الضريبية المبسطة · إشعار مدين',
	'p.debit_note_out_of_scope': 'إشعار مدين',
	'p.rc.3': 'الالتزام العكسي: يتعين على المستلم احتساب ضريبة القيمة المضافة على هذه التوريدات (المادة 48(3) من المرسوم القانوني الاتحادي رقم 8 لعام 2017).',
	'p.rc.8': 'الالتزام العكسي: يتعين على المستلم احتساب ضريبة القيمة المضافة على هذه التوريدات (المادة 48(8) من المرسوم القانوني الاتحادي رقم 8 لعام 2017).',
	'exp.doc_kind': 'المستند',
	'exp.doc.invoice': 'فاتورة',
	'exp.doc.credit_note': 'إشعار دائن',
	'exp.doc.debit_note': 'إشعار مدين',
	'exp.debit_note_hint': 'إشعار مدين هو فاتورة إضافية من المورد تُصدر لتعديل فاتورة سابقة: أدخل الزيادة فقط.',
	'exp.original_document': 'فاتورة المورد التي يتم تعديلها',
	'exp.permit_no': 'رقم البيان الجمركي',
	'exp.permit_no_hint': 'تصريح الاستيراد الوارد في الإقرار الجمركي. يتم إدراجه في ملف تدقيق اتفاقية التجارة الحرة (FTA).'
};
