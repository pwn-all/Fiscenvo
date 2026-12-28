// Suppliers (docs/SUPPLIERS.md): profiles with bank details, the supplier portal and supplier payment batches.
// The public supplier page uses the customer portal's link and decryption (portal.ts): the key is in the URL
// fragment and only a hash of it reaches the server.
import { open, PortalError, type Link } from './portal.ts';
import { sumAmounts } from './calc.ts';
import type { Address } from './types.ts';

export type Supplier = {
	id: string | null;
	name: string;
	/** Tracking dimension values its bills take by default (B115). */
	dims?: Record<string, string>;
	trn: string | null;
	/** Asked where transfers to companies count and no TRN, licence or legal form tells (docs/COMPLIANCE.md "AML"). */
	kind?: 'business' | 'individual' | null;
	email: string | null;
	country: string;
	iban: string | null;
	bic: string | null;
	portal?: boolean;
	custom_fields?: Record<string, unknown>;
	/** When its bills are due; absent: on their date. */
	payment_terms?: import('./types.ts').PaymentTerms | null;
	/** Where it is established (in the UAE with its emirate); its country is `country`. */
	address?: Address | null;
	/** Its offices the company deals with; purchases keep a copy of the one they were dealt with. */
	offices?: Office[];
	licence?: Licence | null;
	representative?: Representative | null;
	/** Purchases expected over the next 12 months, AED excluding VAT (FTA Decision 13/2026). */
	expected_annual_aed?: string | null;
	/** In the list: its checks and what its purchases need (`verification::states`). */
	verification?: VerificationState;
	/** The day it issues tax invoices as e-invoices; absent: its first e-invoice received tells, else 1 July 2027. */
	einvoicing_since?: string | null;
	/** Reverse charge declarations the company gave this supplier (docs/TAX-FILING.md "Domestic reverse charge"). */
	rc_declarations_given?: import('./types.ts').RcDeclaration[];
	/** It performs core income-generating activities a Qualifying Free Zone Person outsourced (CT return 12.1.25-32). */
	outsourcing?: { ct_trn?: string | null; fte?: string | null; supervised: boolean } | null;
	updated_at?: string;
};

export type Office = { label: string; address: Address };
export type Licence = { number: string; authority?: string | null; activities?: string | null; expiry?: string | null };
export type Representative = { name: string; id_type: 'emirates_id' | 'passport'; id_number: string; id_expiry?: string | null };

// Checks before input tax is deducted (FTA Decision 13/2026; docs/SUPPLIERS.md "Verification").
export type VerificationLevel = 'none' | 'standard' | 'enhanced';
export type VerificationState = {
	level: VerificationLevel;
	/** The check in force is what its purchases need (an enhanced one above AED 375,000). */
	sufficient: boolean;
	/** The last complete check's last day. */
	valid_until: string | null;
	expired: boolean;
	due_soon: boolean;
	/** What its purchases need from its supplies around today. */
	requirement: 'enhanced' | 'every_purchase' | 'from_10000';
	previous_12m: string;
	next_12m: string;
};
export type SupplierCheck = {
	id?: string;
	performed_on: string;
	person: 'legal' | 'natural';
	incorporation: boolean;
	identity_document: boolean;
	met: boolean;
	premises?: 'electronic' | 'visit' | null;
	premises_fit: boolean;
	risk_address: boolean;
	risk_staff: boolean;
	risk_volume: boolean;
	risk_explanation?: string | null;
	bank_confirmation: boolean;
	public_review: boolean;
	notes?: string | null;
	level?: VerificationLevel;
	valid_until?: string | null;
	by_name?: string | null;
	updated_at?: string;
};
/** What a supplier check achieves, as the server counts it (`verification::CheckData::level`). */
export function checkLevel(c: SupplierCheck): VerificationLevel {
	const identity = c.person === 'natural' ? c.identity_document && c.met : c.incorporation && c.identity_document;
	const risks = !(c.risk_address || c.risk_staff || c.risk_volume) || !!c.risk_explanation?.trim();
	if (!(identity && c.premises && c.premises_fit && risks)) return 'none';
	return c.bank_confirmation && c.public_review ? 'enhanced' : 'standard';
}

export type SupplyCheck = {
	commercial_reason?: string | null;
	unusual_payment: boolean;
	payment_explanation?: string | null;
	cash: boolean;
	cash_reason?: string | null;
	market_price: boolean;
	licensed_activity: boolean;
	/** Goods only; null for services. */
	goods_origin?: boolean | null;
	intermediary: boolean;
	intermediary_explanation?: string | null;
	notes?: string | null;
	by_name?: string | null;
	at?: string | null;
};
/** A check of an IBAN with the company's bank (docs/BANK-CONNECTORS.md "IBAN verification"). */
export type IbanCheck = {
	id: string;
	iban: string;
	name: string;
	/** The bank knows an account with this IBAN. */
	valid: boolean;
	result: 'matched' | 'not_matched' | 'unknown';
	account_title?: string | null;
	bank_name?: string | null;
	bic?: string | null;
	reference?: string | null;
	checked_at: string;
	provider: string;
	/** A bank's test environment: test data, no evidence. */
	sandbox: boolean;
	by_name?: string | null;
	created_at: string;
	/** Another holder or no such account: a warning where the IBAN is used. */
	warn: boolean;
};
export type IbanState = { iban: string | null; available: boolean; sandbox: boolean; provider: string | null; last: IbanCheck | null };

/** The badge of a check: no such account, another holder, the holder, or not compared. */
export function ibanOutcome(c: IbanCheck): { key: 'invalid' | IbanCheck['result']; tone: string } {
	if (!c.valid) return { key: 'invalid', tone: 'danger' };
	return { key: c.result, tone: c.result === 'matched' ? 'ok' : c.result === 'not_matched' ? 'danger' : '' };
}

export type PurchaseVerification = {
	need: VerificationLevel;
	reason: 'before_in_force' | 'not_a_supply' | 'small_supply' | 'checks_needed';
	net: string;
	previous: string;
	next: string;
	expected: string | null;
	supplier_id: string | null;
	supplier: { id: string; name: string; state: VerificationState; iban_check?: IbanCheck | null } | null;
	supplier_ok: boolean;
	supply_ok: boolean;
	facts: { cash: boolean; foreign_account: boolean };
	vat: string;
	at_risk: boolean;
	supply_check: SupplyCheck | null;
};

/** A name as the server compares it (`validate::fold`): NFKC, without invisible characters, spaces collapsed, lower-cased. */
export function fold(s: string): string {
	const invisible = /[\u00ad\u034f\u061c\u180e\u200b-\u200f\u202a-\u202e\u2060-\u206f\ufe00-\ufe0f\ufeff]/g;
	return s.normalize('NFKC').replace(invisible, '').split(/[\s\u0085]+/).filter(Boolean).join(' ').toLowerCase();
}

/** Whether a profile can be a bill's supplier: the same TRN where both have one, else the same name (`SupplierData::is`). */
export function fitsBill(p: Pick<Supplier, 'name' | 'trn'>, b: { supplier_name: string; supplier_trn?: string | null }): boolean {
	return p.trn && b.supplier_trn ? p.trn === b.supplier_trn : fold(p.name) === fold(b.supplier_name);
}

/** The profiles an order's supplier can be; just the one with its TRN and name where there is one (`suppliers::order_profiles`). */
export function orderProfiles(profiles: Supplier[], s: { name: string; trn?: string | null }): Supplier[] {
	const saved = profiles.filter((p) => p.id);
	const trn = s.trn?.replace(/\s/g, '');
	const own = saved.filter((p) => trn && p.trn === trn && fold(p.name) === fold(s.name));
	return own.length === 1 ? own : saved.filter((p) => fitsBill(p, { supplier_name: s.name, supplier_trn: trn || null }));
}

/** A bill's payee: linked to an existing profile, or else the profiles an admin may link it to. */
export function payeeOf(profiles: Supplier[], b: { supplier_name: string; supplier_trn?: string | null; supplier_id?: string | null }) {
	const linked = !!b.supplier_id && profiles.some((p) => p.id === b.supplier_id);
	return { linked, dangling: !!b.supplier_id && !linked, fits: linked ? [] : profiles.filter((p) => p.id && fitsBill(p, b)) };
}

export type BillState = 'unpaid' | 'on_hold' | 'scheduled' | 'in_progress' | 'paid';
export type Bill = {
	id: string;
	supplier_name: string;
	supplier_trn: string | null;
	number: string | null;
	date: string;
	due_date: string | null;
	currency: string;
	amount: string;
	original_amount: string;
	outstanding: string;
	state: BillState;
	paid_at: string | null;
	/** Unpaid past its due date. */
	overdue?: boolean;
	/** `bank`: its transfer's status when the batch went through the bank (docs/BANK-PAYMENTS.md). */
	batch: { id: string; number: string; status: BatchStatus; bank?: BankStatus | null } | null;
	/** In the bills-to-pay list only. */
	supplier_id?: string | null;
	iban?: string | null;
	ready?: boolean;
	/** A batch paid by cheque can take it: the supplier has a profile (no bank details needed). */
	cheque_ready?: boolean;
};

export type BatchStatus = 'pending' | 'approved' | 'sent' | 'paid' | 'cancelled';
export type BatchItem = {
	expense_id: string;
	supplier_id: string | null;
	supplier_name: string;
	iban: string;
	bic: string | null;
	email: string | null;
	bill_number: string | null;
	bill_date: string;
	amount: string;
	end_to_end: string;
};
export type Batch = {
	id: string;
	number: string;
	status: BatchStatus;
	account_id: string;
	account_name: string | null;
	currency: string;
	total: string;
	total_aed: string;
	bills: number;
	/** Supplier credit notes set against the bills (negative items). */
	credit_notes: number;
	suppliers: number;
	execution_date: string;
	note: string | null;
	created_by_name: string;
	approved_by_name: string | null;
	approved_at: string | null;
	sent_at: string | null;
	remitted_at: string | null;
	created_at: string;
	can_approve: boolean;
	/** `cheque`: a cheque per supplier, issued when marked sent (docs/BANK.md "Cheques"); `biller`: a utility bill paid
	 * through the bank connection (docs/BANK-PAYMENTS.md). */
	method?: 'transfer' | 'cheque' | 'biller';
	cheques?: string[];
	items?: BatchItem[];
	bank?: BankSend | null;
	biller?: { biller: string; name: string; consumer_number: string; bill_type: string | null; has_auth_code: boolean; amount_due: string | null } | null;
	/** Owners and admins, while the batch can be sent through the bank. */
	bank_route?: {
		provider_name: string;
		sandbox: boolean;
		enabled: boolean;
		purpose: string | null;
		/** Suppliers whose latest bank check of the IBAN paid warns: confirmed before sending. */
		iban_warnings: { supplier_id: string; name: string | null; result: IbanCheck['result']; valid: boolean }[];
		/** Its bank file was downloaded: never sent through the bank as well. */
		file_downloaded: boolean;
	} | null;
};

// --- Through the bank (docs/BANK-PAYMENTS.md) --------------------------------------------------------------
export type BankStatus = 'unknown' | 'pending' | 'completed' | 'rejected' | 'not_sent';
export type BankSend = {
	provider_name: string;
	sandbox: boolean;
	sent_by_name: string;
	attempts: string[];
	checked_at: string | null;
	purpose: string | null;
	/** The bank has, or may have, some of it: no file, no "mark sent", no cancel. */
	live: boolean;
	payments: { end_to_end: string; amount: string; status: BankStatus; reference: string | null; reason: string | null; released?: BatchItem[] }[];
};
export type Biller = { id: string; name: string; needs_type: boolean; needs_auth_code: boolean };
export type BankOptions = {
	enabled: boolean;
	purpose: string | null;
	payments: { provider_name: string; sandbox: boolean } | null;
	bill_payments: { provider_name: string; sandbox: boolean; billers?: Biller[] } | null;
};
export type AmountDue = { amount_due: string; currency: string; bill_reference: string | null; customer_name: string | null };
export const bankTone = (s: BankStatus) => ({ completed: 'ok', pending: 'info', rejected: 'danger', unknown: 'warn', not_sent: '' })[s];

export const CSV_FIELDS = [
	'creditor_name',
	'creditor_iban',
	'creditor_bic',
	'creditor_country',
	'supplier_trn',
	'amount',
	'currency',
	'execution_date',
	'end_to_end_id',
	'remittance',
	'bill_numbers',
	'debtor_name',
	'debtor_iban',
	'debtor_bic',
	'batch_number',
	'email',
	'fixed'
] as const;
export type CsvColumn = { header: string; field: (typeof CSV_FIELDS)[number]; value?: string | null };
export type PaymentSettings = {
	approval_threshold_aed: string | null;
	csv: { delimiter: string; header: boolean; columns: CsvColumn[] };
	/** The owner allows payments through the bank connection. */
	bank_payments: boolean;
	bank_purpose: string | null;
};

/** Tone of a batch or bill state badge. */
export const tone = (s: string) =>
	({ paid: 'ok', approved: 'info', sent: 'info', in_progress: 'info', pending: 'warn', scheduled: 'warn', on_hold: 'danger', unpaid: '', cancelled: '' })[s] ?? '';

// --- The supplier's page ---------------------------------------------------------------------------------

export type SupplierOrder = {
	id: string;
	number: string;
	status: 'sent' | 'partially_received' | 'received' | 'partially_billed' | 'billed' | 'cancelled';
	issue_date: string;
	expected_date: string | null;
	currency: string;
	net: string;
	vat: string;
	total: string;
	notes: string | null;
	lines: { description: string; quantity: string; unit_code: string; unit_price: string; tax_category: string }[];
	answer: 'accepted' | 'rejected' | null;
	version: string;
};
export type SupplierBill = { id: string; number: string | null; date: string; due_date: string | null; currency: string; amount: string; original_amount?: string; outstanding?: string; state: 'unpaid' | 'partly_paid' | 'in_progress' | 'paid'; paid_at: string | null };
export type Remittance = {
	number: string;
	reference: string;
	execution_date: string;
	sent_at: string | null;
	currency: string;
	amount: string;
	status: 'sent' | 'paid';
	bills: { number: string | null; date: string; amount: string }[];
};
export type SupplierPage = {
	v: number;
	generated_at: string;
	buyer: { name: string; legal_name_ar: string | null; trn: string | null; email: string | null; phone: string | null; website: string | null; brand_color: string | null };
	logo: string | null;
	supplier: { name: string };
	orders: SupplierOrder[];
	bills: SupplierBill[];
	/** Credit notes and advances the buyer has not used yet (negative amounts). Pages made before them have none. */
	credits?: { id: string; kind: 'credit_note' | 'advance'; number: string | null; date: string; currency: string; amount: string }[];
	/** What the buyer's own statement says is still to be paid, per currency. */
	balances?: { currency: string; amount: string }[];
	remittances: Remittance[];
	/** Paid outside a payment batch, the latest first; a cheque returned is negative. Pages made before them have none. */
	payments?: { date: string; currency: string; amount: string; number: string | null; bill_date: string }[];
};

/** What a buyer still pays per currency: its statement's balance, else (a page made before it) its open bills. */
export function stillOwed(p: Pick<SupplierPage, 'bills' | 'balances'>): { currency: string; amount: string }[] {
	if (p.balances) return p.balances.filter((b) => Number(b.amount));
	const open = p.bills.filter((b) => b.state !== 'paid');
	return [...new Set(open.map((b) => b.currency))]
		.sort()
		.map((currency) => ({ currency, amount: sumAmounts(open.filter((b) => b.currency === currency).map((b) => b.outstanding ?? b.amount)) }));
}
export type SupplierPortal = {
	page: SupplierPage;
	refreshed_at: string;
	expires_at: string | null;
	answers: { po_id: string; decision: 'accepted' | 'rejected'; at: string }[];
	uploads: { id: string; po_id: string | null; kind: 'pdf' | 'xml'; at: string; received: boolean }[];
};

async function call(l: Link, path: string, init: RequestInit = {}): Promise<Response> {
	const res = await fetch(`/api/supplier-portal/${encodeURIComponent(l.id)}${path}`, {
		...init,
		credentials: 'omit',
		headers: { 'X-Portal-Proof': l.proof, ...(init.body ? { 'Content-Type': 'application/json' } : {}) }
	});
	if (res.status === 410) throw new PortalError('gone');
	if (res.status === 404) throw new PortalError('bad');
	if (res.status === 409) {
		const body = await res.json().catch(() => ({}));
		throw new PortalError(body.error === 'order_changed' ? 'changed' : 'closed');
	}
	if (!res.ok) {
		const body = await res.json().catch(() => ({}));
		throw new Error(body.fields?.file ?? body.error ?? `HTTP ${res.status}`);
	}
	return res;
}

export async function openSupplierPortal(l: Link): Promise<SupplierPortal> {
	const body = await (await call(l, '')).json();
	const page = JSON.parse(new TextDecoder().decode(await open(l, `supplier-portal:${l.id}`, body))) as SupplierPage;
	return { page, refreshed_at: body.refreshed_at, expires_at: body.expires_at, answers: body.answers, uploads: body.uploads };
}

export async function answerOrder(l: Link, o: SupplierOrder, decision: 'accepted' | 'rejected', note: string): Promise<void> {
	const body = JSON.stringify({ decision, version: o.version, note: note.trim() || undefined });
	await call(l, `/orders/${encodeURIComponent(o.id)}`, { method: 'POST', body });
}

/** Sends a PDF or PINT AE XML invoice against an order (`file` as a data URL). */
export async function sendInvoice(l: Link, poId: string, filename: string, file: string): Promise<void> {
	await call(l, '/invoices', { method: 'POST', body: JSON.stringify({ po_id: poId, filename, file }) });
}
