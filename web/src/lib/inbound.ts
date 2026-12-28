// Inbound supplier e-invoice API types (backend/src/inbound.rs) and what the form sends of them.
import { decimalInput } from './calc.ts';
import { isDecimal } from './validators.ts';
import type { Dims } from './dimensions.ts';
import type { EmployeeBenefit } from './types.ts';

export type InboundStatus = 'ready' | 'invalid' | 'converted' | 'dismissed';
export type InboundSummary = {
	id: string;
	source: 'upload' | 'inbox' | 'supplier' | 'asp' | 'email';
	/** Who emailed it to the mailbox for bills (`source` "email"): a copy, not an e-invoicing delivery. */
	sender?: string | null;
	status: InboundStatus;
	received_at: string;
	expense_id?: string;
	filename?: string;
	error?: string;
	/** Why it could not be read, as a code the web translates (`inberr.<code>`); `error` is the English. */
	error_code?: string | null;
	kind?: 'invoice' | 'credit_note';
	number?: string;
	issue_date?: string;
	supplier_name?: string;
	supplier_trn?: string;
	currency?: string;
	total?: string;
	checks?: string[];
	/** The checks that stop a conversion until confirmed with a reason (inbound.rs `BLOCKING`). */
	blocking?: string[];
	duplicate_of?: { kind: 'expense' | 'inbound'; id: string } | null;
	/** A tax invoice (389) or credit note (261) our customer raised for us under self-billing: booked as our sale. */
	raised_by_buyer?: boolean;
	/** The sale it was booked as. */
	invoice_id?: string | null;
};
export type Party = { name: string; trn?: string; country?: string; endpoint?: string };
export type InboundParsed = {
	order_reference?: string;
	kind: 'invoice' | 'credit_note';
	number: string;
	issue_date: string;
	due_date?: string;
	currency: string;
	exchange_rate?: string;
	supplier: Party;
	buyer: Party;
	lines: { description: string; quantity: string; unit_code?: string; unit_price?: string; net: string; tax_category?: string; tax_percent?: string }[];
	taxes: { category: string; percent?: string; taxable: string; tax: string }[];
	tax_exclusive: string;
	tax: string;
	tax_aed?: string;
	tax_inclusive: string;
	tax_inclusive_aed?: string;
	prepaid: string;
	payable: string;
	checks: string[];
};
type OrderMatch = { id: string; number: string; supplier_name: string; total: string; status: string };
export type InboundDetail = InboundSummary & {
	parsed?: InboundParsed | null;
	suggestion?: { treatment: string; category: string };
	advances?: { id: string; date: string; description: string; supplier_name: string; balance: string }[];
	totals_match?: boolean;
	/** Taxable amounts of the VAT breakdown that its lines and charges do not come to (`tax_base`). */
	tax_base_gaps?: { category: string; percent?: string | null; stated: string; lines: string }[] | null;
	preview?: { description: string; category: string; treatment: string; net_amount: string; vat_amount: string }[];
	/** The company's item each line is (by GTIN, else the seller's item id as SKU), when one is. */
	line_items?: ({ id: string; name: string } | null)[];
	/** An open purchase order this invoice likely bills (same supplier and amount). */
	purchase_order?: OrderMatch | null;
	/** Open orders to choose from, when its reference names none of ours or several supplier profiles fit. */
	order_choices?: OrderMatch[];
	/** The expected bill of a recurring schedule it most likely is: converting it with `replaces` books it instead. `unsure`:
	 * several supplier profiles fit, a person says whether it is this one's. */
	expected_bill?: { id: string; date: string; description: string; supplier_name: string; net_amount: string; currency: string; updated_at: string; unsure: boolean; kept: Kept } | null;
	/** The document names no currency, or its amounts are in another one: the user says which (`ConvertChoices.currency`). */
	currency_unsure?: boolean;
};

/** What a person had confirmed about the expected bill: the invoice that replaces it takes it over (inbound.rs `Kept`). */
export type Kept = {
	service_start: string | null;
	service_end: string | null;
	project_id: string | null;
	dims: Dims;
	private_percent: string;
	connected_person: boolean;
	intended_payment_method: string | null;
	custom_fields: Record<string, unknown>;
	/** One for each line of the invoice, or one for all. */
	lines: {
		category: string | null;
		account: string | null;
		project_id: string | null;
		dims: Dims;
		deductibility: string | null;
		attribution: string | null;
		recoverable_percent: string | null;
		employee_benefit: EmployeeBenefit | null;
	}[];
};

const blanks = <T extends object>(o: T, from: unknown, to: unknown) =>
	Object.fromEntries(Object.entries(o).map(([k, v]) => [k, v === from ? to : v])) as T;
/** For the form, whose empty fields are '' and not null; `keptInput` turns them back. */
export const keptForm = (k: Kept): Kept => ({ ...blanks(k, null, ''), lines: k.lines.map((l) => ({ ...blanks(l, null, ''), employee_benefit: l.employee_benefit })) });
export const keptInput = (k: Kept): Kept => ({
	...blanks(k, '', null),
	private_percent: decimalInput(k.private_percent).trim() || '0',
	lines: k.lines.map((l) => ({ ...blanks(l, '', null), recoverable_percent: decimalInput(l.recoverable_percent ?? '').trim() || null }))
});

export type ConvertChoices = { category: string; treatment: string; exchange_rate: string; customs: string; import_value: string; currency: string };

/** A rate or value that reads as no number (yet): nothing is booked with it. */
export const unreadable = (c: ConvertChoices) =>
	[c.exchange_rate, c.treatment === 'import_goods' ? c.import_value : ''].some((v) => v.trim() && !isDecimal(decimalInput(v).trim(), 12));

/** What the form says about the purchase, for its preview and its conversion alike: a rate or value still being typed is
 * left out, and so is what the document says itself. */
export function convertChoices(c: ConvertChoices, d: InboundDetail): Record<string, string> {
	const out: Record<string, string> = {};
	const currency = c.currency || d.parsed?.currency;
	if (d.currency_unsure && c.currency) out.currency = c.currency;
	const rate = decimalInput(c.exchange_rate).trim();
	if (currency !== 'AED' && isDecimal(rate, 12) && Number(rate) !== Number(d.parsed?.exchange_rate ?? 0)) out.exchange_rate = rate;
	// A document our customer raised for us is booked as our sale: no purchase options apply.
	if (d.raised_by_buyer) return out;
	if (c.category) out.category = c.category;
	if (c.treatment) out.treatment = c.treatment;
	if (c.treatment === 'import_goods') {
		if (c.customs && c.customs !== 'reverse_charge') out.customs = c.customs;
		const value = decimalInput(c.import_value).trim();
		if (c.customs !== 'suspended' && isDecimal(value, 12)) out.import_value = value;
	}
	return out;
}

/** The advance and the order chosen, as far as the document as now read (its currency may be corrected) still offers them. */
export const stillOffered = (c: { advance_id: string; order: string }, d: Pick<InboundDetail, 'advances' | 'order_choices'>) => ({
	advance_id: d.advances?.some((a) => a.id === c.advance_id) ? c.advance_id : '',
	order: d.order_choices?.some((o) => o.id === c.order) ? c.order : ''
});

/** A failed check, or lines that do not come to the supplier's totals: booked only with a reason. */
export const needsReason = (d: InboundDetail) => !!d.blocking?.length || d.totals_match === false;
