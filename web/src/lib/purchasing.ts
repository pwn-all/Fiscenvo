// Purchase order and expense approval API types (backend/src/purchasing.rs).
import { BLOCKED_CATEGORIES, type EmployeeBenefit, type Expense, type PurchaseLine, type TaxSettings } from './types.ts';
import { decimalInput, parseDec, quantityLeft, sumAmounts } from './calc.ts';
import type { LotLine } from './items.ts';

/** For a purchase, by the date it counts in the return, and a sale at the till, by its day (backend `purchase_registration`).
 * The last day of registration ends it; without one the profile (`current`) decides, from the assigned first period on.
 * Another anchor only sets the stagger. Use the date input tax enters the books. */
export function registeredForPurchase(current: boolean, calendar: Pick<TaxSettings, 'vat_first_period_start' | 'vat_first_period_end' | 'vat_final_period_end'> | undefined, ...dates: string[]) {
	if (!calendar?.vat_final_period_end && !current) return false;
	if (!calendar) return true;
	const day = dates.reduce((a, b) => a > b ? a : b);
	return (!calendar.vat_first_period_end || day >= calendar.vat_first_period_start)
		&& (!calendar.vat_final_period_end || day <= calendar.vat_final_period_end);
}

/** What a list of purchases adds up to in the books. Pending, rejected and reversed ones are listed but not counted; an
 * advance to a supplier is money held, no cost; goods released from a customs suspension were counted when imported,
 * their release books only the VAT. */
export function purchaseTotals(list: Pick<Expense, 'approval' | 'reversal' | 'category' | 'customs_release' | 'totals'>[]) {
	const booked = list.filter((e) => !e.approval && !e.reversal && e.category !== 'supplier_advance');
	return {
		count: booked.length,
		net: sumAmounts(booked.filter((e) => !e.customs_release).map((e) => e.totals.net_aed)),
		recoverable: sumAmounts(booked.map((e) => e.totals.recoverable_vat_aed))
	};
}

/** The document's tax fields mirror its first line. Each line keeps its own decisions. */
export function editPurchaseLine(line: Partial<PurchaseLine> = {}) {
	const category = line.category ?? 'other';
	return {
		description: line.description ?? '',
		category,
		treatment: line.treatment ?? 'standard',
		net_amount: line.net_amount ?? '',
		vat_amount: line.vat_amount ?? '',
		recoverable_percent: line.recoverable_percent ?? (BLOCKED_CATEGORIES.includes(category) ? '0' : '100'),
		customs: line.customs ?? 'reverse_charge',
		import_value: line.import_value ?? '',
		account: line.account ?? '',
		attribution: line.attribution ?? 'taxable',
		deductibility: line.deductibility ?? '',
		project_id: line.project_id ?? '',
		benefit: { exception: 'none', ...(line.employee_benefit ?? {}) } as EmployeeBenefit,
		dims: { ...(line.dims ?? {}) }
	};
}

export function purchaseLineInput(line: ReturnType<typeof editPurchaseLine>): PurchaseLine {
	return {
		description: line.description.trim(),
		category: line.category,
		treatment: line.treatment,
		net_amount: decimalInput(line.net_amount).trim(),
		vat_amount: decimalInput(line.vat_amount).trim() || '0',
		recoverable_percent: decimalInput(line.recoverable_percent).trim(),
		customs: line.treatment === 'import_goods' ? line.customs : undefined,
		// The import VAT base (VAT Decree-Law Art. 35): none while the goods are suspended.
		import_value: line.treatment === 'import_goods' && line.customs !== 'suspended' ? decimalInput(line.import_value).trim() || undefined : undefined,
		account: line.account || null,
		attribution: line.attribution,
		deductibility: line.deductibility || null,
		project_id: line.project_id || null,
		employee_benefit: line.category === 'employee_benefits' ? line.benefit : undefined,
		dims: line.dims
	};
}

export function receiptQuantities(quantities: string[]) {
	return quantities
		.map((q, line) => ({ line, quantity: decimalInput(q).trim() || '0' }))
		.filter(({ quantity }) => parseDec(quantity)?.v !== 0n);
}

export type PoStatus = 'draft' | 'sent' | 'partially_received' | 'received' | 'partially_billed' | 'billed' | 'cancelled';
export const PO_STATUSES: PoStatus[] = ['draft', 'sent', 'partially_received', 'received', 'partially_billed', 'billed', 'cancelled'];
export const PO_TONE: Record<PoStatus, string> = {
	draft: '',
	sent: 'info',
	partially_received: 'warn',
	received: 'accent',
	partially_billed: 'accent',
	billed: 'ok',
	cancelled: 'danger'
};
export type PoLineCategory = 'S' | 'Z' | 'E' | 'O';

/** A foreign standard-rated purchase is self-assessed on the bill. */
export function supplierCategory(category: PoLineCategory, country: string) {
	return country !== 'AE' && category === 'S' ? 'AE' : category;
}

export type Supplier = { lead_time_days?: number; safety_days?: number; name: string; trn?: string | null; email?: string | null; country: string; address?: string | null; };
/** The supplier of an order after another name is typed (`before`: the name it had). A known one brings its own details, empty
 * where it has none; for a name nobody knows, nothing stays of a known one before it. */
export function namedSupplier(known: Supplier[], before: string, typed: Supplier): Supplier {
	// Two suppliers of one name: neither is brought in unasked, the user says which (`orderProfiles`).
	const find = (name: string) => {
		const all = known.filter((x) => x.name.toLowerCase() === name.trim().toLowerCase());
		return new Set(all.map((x) => x.trn).filter(Boolean)).size > 1 ? undefined : all[0];
	};
	const [was, now] = [find(before), find(typed.name)];
	if (!now) return was ? { name: typed.name, country: 'AE', trn: '', email: '', address: '' } : typed;
	const kept = was === now ? typed : undefined;
	return { ...now, trn: now.trn ?? kept?.trn ?? '', email: now.email ?? kept?.email ?? '', address: now.address ?? kept?.address ?? '' };
}

export type PoLine = {
	item_id?: string | null;
	description: string;
	quantity: string;
	unit_code: string;
	unit_price: string;
	tax_category: PoLineCategory;
	received?: string;
	/** Billed so far, by every bill of the order. */
	billed?: string;
};
export type PoInput = {
	supplier: Supplier;
	/** The supplier profile it belongs to: only its portal shows the order. Absent: none, or several fit. */
	supplier_id?: string | null;
	issue_date: string;
	expected_date?: string | null;
	currency: string;
	exchange_rate?: string | null;
	lines: PoLine[];
	notes?: string | null;
	/** Stock location the goods are received into. */
	location_id?: string | null;
	/** Custom fields (docs/CUSTOMIZATION.md). */
	custom_fields?: Record<string, unknown>;
};
export type PoReceipt = { date: string; lines: PoReceiptLine[]; movements: string[]; by: string; at: string };
export type PoReceiptLine = { line: number; quantity: string; lots?: LotLine[] };

/** What no bill covers of each line of receipt `at`: bills take the goods in the order they came in. */
export const unbilledUnits = (po: Pick<PurchaseOrder, 'receipts' | 'lines'>, at: number): string[] =>
	po.receipts[at]!.lines.map((r) => {
		let billed = po.lines[r.line]?.billed ?? '0';
		for (const before of po.receipts.slice(0, at)) for (const b of before.lines) if (b.line === r.line) billed = quantityLeft(billed, b.quantity);
		return quantityLeft(r.quantity, billed);
	});
/** A difference between a bill and its order (docs/PURCHASING.md "Several bills and matching"). */
export type Variance = { line: number | null; kind: 'quantity' | 'price' | 'unordered'; expected: string; actual: string };
/** An approval request (invoices, credit notes, orders, journals, bills held by matching). */
export type ApprovalKind = 'invoice' | 'credit_note' | 'purchase_order' | 'journal' | 'bill' | 'dd_collection';
export type ApprovalRequest = {
	id: string;
	kind: ApprovalKind;
	record_id: string;
	parent_id?: string | null;
	status: 'pending' | 'approved' | 'rejected';
	label: string;
	amount_aed: string;
	variances?: Variance[];
	/** An invoice's credit override reason given when it was submitted: approving uses it if needed. */
	credit_override_reason?: string | null;
	decision?: { status: string; by_name: string; at: string; comment: string | null } | null;
	submitted_by_name?: string | null;
	can_decide?: boolean;
	mine?: boolean;
	created_at: string;
	updated_at: string;
};
export type PoBill = {
	expense_id: string;
	date: string;
	document_number?: string | null;
	lines: { line: number; quantity: string; unit_price: string; net: string }[];
	variances: Variance[];
	/** Reversed without a corrected copy, deleted or rejected: it bills nothing of the order. */
	out?: boolean;
	by: string;
	at: string;
	hold?: 'pending' | 'approved' | 'rejected' | null;
	hold_request?: ApprovalRequest | null;
};
export type PurchaseOrder = PoInput & {
	can_receive: boolean;
	id: string;
	number: string;
	status: PoStatus;
	expense_id?: string | null;
	receipts: PoReceipt[];
	/** Goods entered as received that were not. */
	taken_back?: { date: string; lines: PoReceiptLine[]; reason: string; by: string; at: string }[];
	sent_at?: string | null;
	sent_to: string[];
	created_by?: string | null;
	/** The supplier's answer in its portal (docs/SUPPLIERS.md). */
	supplier_ack?: { decision: 'accepted' | 'rejected'; at: string; note: string | null } | null;
	bills?: PoBill[];
	/** Its approval before it goes out, when the company's rules ask for one. */
	approval?: ApprovalRequest | null;
	totals: { net: string; vat: string; total: string; total_aed: string; received_net: string };
	created_at: string;
	updated_at: string;
};
export type PoSummary = {
	id: string;
	number: string;
	status: PoStatus;
	expense_id?: string | null;
	supplier_name: string;
	supplier_trn?: string | null;
	supplier_ack?: 'accepted' | 'rejected' | null;
	issue_date: string;
	expected_date?: string | null;
	currency: string;
	total: string;
	total_aed: string;
};

export type Rule = { enabled: boolean; threshold_aed?: string | null };
export type Matching = { bill_on: 'ordered' | 'received'; quantity_tolerance_pct: string; price_tolerance_pct: string };
/** Expenses' rule (flat) and the other kinds' (docs/PURCHASING.md "Approvals"). */
export type ApprovalSettings = Rule & {
	updated_at?: string;
	invoices?: Rule;
	credit_notes?: Rule;
	purchase_orders?: Rule;
	journals?: Rule;
	direct_debits?: Rule;
	matching?: Matching;
};
export type RequestQueue = { settings: ApprovalSettings; requests: ApprovalRequest[] };
/** Where a request is decided (its record's area). */
export function decideUrl(cid: string, r: ApprovalRequest, verb: 'approve' | 'reject'): string {
	const b = `/api/companies/${cid}`;
	if (r.kind === 'invoice' || r.kind === 'credit_note') return `${b}/invoices/${r.record_id}/${verb}`;
	if (r.kind === 'purchase_order') return `${b}/purchase-orders/${r.record_id}/${verb}`;
	if (r.kind === 'journal') return `${b}/ledger/journals/${r.record_id}/${verb}`;
	if (r.kind === 'dd_collection') return `${b}/direct-debits/collections/${r.record_id}/${verb}`;
	return `${b}/purchase-orders/${r.parent_id}/bills/${r.record_id}/${verb}`;
}
/** The page of a request's record. */
export function recordHref(cid: string, r: ApprovalRequest): string {
	if (r.kind === 'invoice' || r.kind === 'credit_note') return `/c/${cid}/invoices/${r.record_id}`;
	if (r.kind === 'purchase_order') return `/c/${cid}/purchase-orders/${r.record_id}`;
	if (r.kind === 'journal') return `/c/${cid}/accounting?tab=journal`;
	// A direct-debit collection is on its invoice's page.
	if (r.kind === 'dd_collection') return `/c/${cid}/invoices/${r.parent_id}`;
	return `/c/${cid}/purchase-orders/${r.parent_id}`;
}
export type QueuedExpense = Expense & { submitted_by_name?: string | null; can_decide: boolean };
export type ApprovalQueue = { settings: ApprovalSettings; pending: QueuedExpense[]; rejected: QueuedExpense[] };
