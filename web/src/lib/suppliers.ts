// Suppliers (docs/SUPPLIERS.md): profiles with bank details, the supplier portal and supplier payment batches.
// The public supplier page uses the customer portal's link and decryption (portal.ts): the key is in the URL
// fragment and only a hash of it reaches the server.
import { open, PortalError, type Link } from './portal.ts';

export type Supplier = {
	id: string | null;
	name: string;
	trn: string | null;
	email: string | null;
	country: string;
	iban: string | null;
	bic: string | null;
	portal?: boolean;
	custom_fields?: Record<string, unknown>;
	/** When its bills are due; absent: on their date. */
	payment_terms?: import('./types.ts').PaymentTerms | null;
	/** Reverse charge declarations the company gave this supplier (docs/TAX-FILING.md "Domestic reverse charge"). */
	rc_declarations_given?: import('./types.ts').RcDeclaration[];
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

/** A bill's payee: linked to an existing profile, or else the profiles an admin may link it to. */
export function payeeOf(profiles: Supplier[], b: { supplier_name: string; supplier_trn?: string | null; supplier_id?: string | null }) {
	const linked = !!b.supplier_id && profiles.some((p) => p.id === b.supplier_id);
	return { linked, dangling: !!b.supplier_id && !linked, fits: linked ? [] : profiles.filter((p) => p.id && fitsBill(p, b)) };
}

export type BillState = 'unpaid' | 'scheduled' | 'in_progress' | 'paid';
export type Bill = {
	id: string;
	supplier_name: string;
	supplier_trn: string | null;
	number: string | null;
	date: string;
	due_date: string | null;
	currency: string;
	amount: string;
	state: BillState;
	paid_at: string | null;
	/** Unpaid past its due date. */
	overdue?: boolean;
	batch: { id: string; number: string; status: BatchStatus } | null;
	/** In the bills-to-pay list only. */
	supplier_id?: string | null;
	iban?: string | null;
	ready?: boolean;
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
	items?: BatchItem[];
};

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
};

/** Tone of a batch or bill state badge. */
export const tone = (s: string) =>
	({ paid: 'ok', approved: 'info', sent: 'info', in_progress: 'info', pending: 'warn', scheduled: 'warn', unpaid: '', cancelled: '' })[s] ?? '';

// --- The supplier's page ---------------------------------------------------------------------------------

export type SupplierOrder = {
	id: string;
	number: string;
	status: 'sent' | 'partially_received' | 'received' | 'billed' | 'cancelled';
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
export type SupplierBill = { id: string; number: string | null; date: string; due_date: string | null; currency: string; amount: string; state: 'unpaid' | 'in_progress' | 'paid'; paid_at: string | null };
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
	remittances: Remittance[];
};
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
