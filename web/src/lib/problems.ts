// The names of the fields a refused issue lists ("Fix these before issuing"), as the forms label them.
import { t, tc, type Key } from './i18n/index.svelte.ts';
import { errorText, fieldErrors } from './state.svelte.ts';

const FIELDS: Record<string, Key> = {
	customer_id: 'ed.customer',
	issue_date: 'ed.issue_date',
	due_date: 'ed.due_date',
	supply_date: 'ed.supply_date',
	currency: 'ed.currency',
	exchange_rate: 'ed.exchange_rate',
	emirate: 'ed.emirate',
	lines: 'ed.lines',
	notes: 'ed.notes',
	period_start: 'ed.period_start',
	period_end: 'ed.period_end',
	einvoice_excluded: 'mnd.excl_label',
	exclusion_evidence: 'mnd.excl_evidence',
	customs_cleared_on: 'mnd.cleared',
	customs_value_aed: 'mnd.customs_value',
	'credit_note.original_invoice_id': 'cn.original_number',
	'credit_note.original_number': 'cn.original_number',
	'credit_note.original_issue_date': 'cn.original_date',
	'credit_note.previous_aed': 'cn.previous_aed',
	'credit_note.reason_code': 'cn.reason_code',
	'debit_note.original_invoice_id': 'dn.original_number',
	'debit_note.event_date': 'mnd.event_date',
	'customer.self_billing_until': 'fld.customer.self_billing_agreed',
	'customer.self_billing_invoices_only': 'fld.customer.self_billing_agreed'
};
/** Of the company or the customer (`company.trn`, `customer.trn`). */
const PARTY: Record<string, Key> = {
	trn: 'f.trn',
	tin: 'f.tin',
	legal_name: 'f.legal_name',
	legal_id: 'f.legal_id',
	legal_id_type: 'f.legal_id_type',
	peppol_endpoint: 'pe.peppol'
};
const LINE: Record<string, Key> = {
	description: 'line.description',
	item_id: 'line.description',
	order_line: 'line.description',
	deposit_id: 'dep.badge',
	quantity: 'line.quantity',
	unit_price: 'line.unit_price',
	amount: 'line.net',
	tax_category: 'line.tax',
	exemption_code: 'line.exemption',
	reason_code: 'ei.reason',
	hs_code: 'line.hs_code',
	service_code: 'pv.service_code',
	purchase_price: 'mg.purchase_price',
	rc_goods_type: 'line.rc_goods_type'
};

/** The label of the server's field `path`; a path without one as it is. */
export function problemLabel(path: string): string {
	if (tc('fld', path) !== path) return tc('fld', path);
	const [head, ...rest] = path.split('.');
	const row = /^(?:lines|adjustments)\.(\d+)\.(\w+)$/.exec(path);
	if (row) return `${t('ed.line_n', { n: Number(row[1]) + 1 })} · ${LINE[row[2]] ? t(LINE[row[2]]) : row[2]}`;
	const party = PARTY[rest.join('.')];
	if (party && (head === 'customer' || head === 'company')) return `${t(head === 'customer' ? 'ed.customer' : 'set.tab_company')} · ${t(party)}`;
	return FIELDS[path] ? t(FIELDS[path]) : path;
}

/** What a refusal asks for, field by field, where the page has no form with those fields; else its text. */
export function problemsText(e: unknown): string {
	const fields = Object.entries(fieldErrors(e));
	return fields.length ? fields.map(([path, code]) => `${problemLabel(path)}: ${tc('v', code)}`).join(' · ') : errorText(e);
}
