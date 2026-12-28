// Types and helpers for quotes, recurring invoices, customer email and share links.
import type { CompanyProfile, Invoice, InvoiceInput, InvoiceSummary, OnlineRefund } from './types.ts';
import { sumAmounts } from './calc.ts';

/** Bilingual A4 and receipt printers follow the issued type (VAT Executive Regulation Arts. 59 and 60).
 * Drafts and offline receipts have no type yet. Apply the same category test as pint_ae::type_code. */
export function documentTitle(d: Invoice, registered: boolean, proforma = false) {
	const kind = d.kind as string;
	if (kind === 'quote' || kind === 'sales_order') return proforma ? 'pf.title' : kind === 'sales_order' ? 'p.sales_order' : 'p.quote';
	if (kind === 'self_billed' || d.type_code === '389' || d.type_code === '261') {
		return d.credit_note || d.type_code === '261' ? 'p.self_billed_credit' : 'p.self_billed';
	}
	const untaxed = (l: { tax_category: string }) => l.tax_category === 'E' || l.tax_category === 'O';
	const commercial = d.type_code
		? d.type_code === '480' || d.type_code === '81'
		: !registered || (d.lines.every(untaxed) && (d.adjustments ?? []).every(untaxed));
	if (kind === 'credit_note') return commercial ? 'p.credit_note_out_of_scope' : 'p.credit_note';
	if (d.deposit) return commercial ? 'p.deposit_out_of_scope' : d.b2c ? 'p.deposit_simplified' : 'p.deposit';
	if (d.transaction_flags?.[1] === '1') return 'p.deemed';
	if (d.debit_note) return commercial ? 'p.debit_note_out_of_scope' : d.b2c ? 'p.debit_note_simplified' : 'p.debit_note';
	return commercial ? 'p.invoice_out_of_scope' : d.b2c ? 'p.simplified_tax_invoice' : 'p.tax_invoice';
}

export type QuoteStatus = 'draft' | 'sent' | 'accepted' | 'declined' | 'expired' | 'converted';

/** A quote has the shape of an invoice (the document view renders both); `due_date` is "valid until". */
export type Quote = Omit<Invoice, 'kind' | 'status'> & {
	kind: 'quote';
	status: QuoteStatus;
	invoice_id: string | null;
	/** The sales order it was converted to. */
	sales_order?: { id: string; number: string } | null;
};

export type QuoteSummary = {
	id: string;
	number: string;
	status: QuoteStatus;
	issue_date: string;
	valid_until?: string;
	currency: string;
	customer_name: string;
	total: string;
	total_aed: string;
	invoice_id: string | null;
};

export type Frequency = 'weekly' | 'monthly' | 'quarterly' | 'yearly';
export const FREQUENCIES: Frequency[] = ['weekly', 'monthly', 'quarterly', 'yearly'];

export type RecurringIn = {
	updated_at?: string;
	name?: string;
	template: InvoiceInput;
	frequency: Frequency;
	interval: number;
	start_date: string;
	end_date?: string;
	max_runs?: number;
	due_days?: number;
	auto_issue: boolean;
	auto_send: boolean;
	send_to: string[];
	message?: string;
	/** A subscription: its plan (the server keeps the log). */
	subscription?: { plan: string };
};

export type RecurringSummary = {
	updated_at: string;
	id: string;
	name: string;
	customer_name: string;
	frequency: Frequency;
	interval: number;
	next_run: string | null;
	paused: boolean;
	runs: number;
	currency: string;
	total: string;
	auto_issue: boolean;
	auto_send: boolean;
	last_error?: string | null;
	created_at: string;
};

/** A subscription's plan and the log of its monthly recurring revenue (AED excl. VAT; docs/SALES.md "Subscriptions"). */
export type Subscription = {
	plan: string;
	changes?: { date: string; mrr: string; reason?: string; document_id?: string; credit_id?: string; more_credits?: string[] }[];
	cancelled_on?: string | null;
	cancel_reason?: string | null;
};
export type Recurring = RecurringSummary & {
	subscription?: Subscription;
	ends?: string | null;
	mrr?: string;
	template: InvoiceInput;
	start_date: string;
	end_date?: string | null;
	max_runs?: number | null;
	due_days?: number | null;
	send_to: string[];
	message?: string | null;
	upcoming: string[];
	history: { run_date: string; invoice_id: string | null; number: string | null; status: string | null; created_at: string }[];
};

export type Share = { id: string; url: string; expires_at: string; views: number; last_viewed_at?: string | null; created_at: string };

/** Refunds the provider sent back after confirming them, not reversed in the books yet (docs/API.md "Online payments"). */
export const returnedRefunds = (all: OnlineRefund[]): OnlineRefund[] =>
	all.filter((r) => r.returned_at && !all.some((x) => x.reverses === r.id));

export type EmailLog = {
	to: string[];
	cc: string[];
	subject: string;
	origin: 'manual' | 'recurring' | 'reminder';
	ok: boolean;
	error?: string | null;
	by?: string | null;
	attachments: string[];
	at: string;
	stage?: string | null;
};

export type SalesCard = {
	share: Share | null;
	/** A quote's or order's proforma invoice link (B157), apart from its own. */
	proforma_share?: Share | null;
	emails: EmailLog[];
	origin: { quote?: { id: string; number: string }; recurring?: { id: string; name: string; run_date: string } } | null;
	email_enabled: boolean;
};

export type SalesSettings = { reminders: { enabled: boolean; offsets: number[]; message?: string | null }; email_enabled: boolean };

/** What a share link decrypts to. */
export type Snapshot = {
	v: number;
	kind: 'invoice' | 'quote' | 'sales_order' | 'delivery_note';
	/** A `Delivery` for a delivery note (no prices). */
	doc: Invoice;
	seller: CompanyProfile;
	logo: string | null;
	pay_url: string | null;
	created_at: string;
	/** A quote or order shown as a proforma invoice. */
	proforma?: boolean;
};

/** A payslip sent as a share link (backend/src/payroll/payslip.rs): the statement's rows as printed. */
export type PayslipSnapshot = { v: number; kind: 'payslip'; title: string; intro: string[]; rows: [string, string][]; created_at: string };

export class ShareError extends Error {
	code: 'gone' | 'updating' | 'bad';
	constructor(code: 'gone' | 'updating' | 'bad') {
		super(code);
		this.code = code;
	}
}

export function b64uDecode(s: string): Uint8Array<ArrayBuffer> {
	const bin = atob(s.replace(/-/g, '+').replace(/_/g, '/') + '='.repeat((4 - (s.length % 4)) % 4));
	return Uint8Array.from(bin, (c) => c.charCodeAt(0));
}

/** Fetches a share link's ciphertext and decrypts it with the key from the URL fragment (AES-256-GCM). */
export async function openShare(id: string, key: string): Promise<Snapshot> {
	const res = await fetch(`/api/share/${encodeURIComponent(id)}`, { credentials: 'omit' });
	if (res.status === 404 || res.status === 410) throw new ShareError('gone');
	if (res.status === 503) throw new ShareError('updating');
	if (!res.ok) throw new Error(`HTTP ${res.status}`);
	const body = (await res.json()) as { nonce: string; data: string };
	try {
		const raw = b64uDecode(key);
		if (raw.length !== 32) throw new Error('key length');
		const k = await crypto.subtle.importKey('raw', raw, 'AES-GCM', false, ['decrypt']);
		const plain = await crypto.subtle.decrypt(
			{ name: 'AES-GCM', iv: b64uDecode(body.nonce), additionalData: new TextEncoder().encode(`share:${id}`) },
			k,
			b64uDecode(body.data)
		);
		return JSON.parse(new TextDecoder().decode(plain)) as Snapshot;
	} catch {
		throw new ShareError('bad');
	}
}

/** "a@x.ae, b@y.ae; c@z.ae" → list. */
export const splitEmails = (s: string) =>
	s
		.split(/[,;\s]+/)
		.map((x) => x.trim())
		.filter(Boolean);

/** The filters of the invoice list, also in its address (`?filter=`). */
export const INVOICE_FILTERS = ['all', 'draft', 'unpaid', 'overdue', 'paid', 'einvoice_send', 'einvoice_late', 'einvoice_refused'] as const;

/** Total and balance of listed documents, one row per currency. Self-billed invoices share their list with the credit
 * notes against them, which count down. */
export function listTotals(list: Pick<InvoiceSummary, 'kind' | 'credit_note' | 'currency' | 'total' | 'due'>[]) {
	const sum = (rows: typeof list, k: 'total' | 'due') => sumAmounts(rows.map((i) => (i.kind === 'self_billed' && i.credit_note ? `-${i[k]}` : i[k])));
	return [...new Set(list.map((i) => i.currency))].sort().map((currency) => {
		const rows = list.filter((i) => i.currency === currency);
		return { currency, total: sum(rows, 'total'), due: sum(rows, 'due') };
	});
}
