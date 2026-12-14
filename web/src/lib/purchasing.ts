// Purchase order and expense approval API types (backend/src/purchasing.rs).
import type { Expense } from './types.ts';

export type PoStatus = 'draft' | 'sent' | 'partially_received' | 'received' | 'billed' | 'cancelled';
export const PO_STATUSES: PoStatus[] = ['draft', 'sent', 'partially_received', 'received', 'billed', 'cancelled'];
export const PO_TONE: Record<PoStatus, string> = {
	draft: '',
	sent: 'info',
	partially_received: 'warn',
	received: 'accent',
	billed: 'ok',
	cancelled: 'danger'
};
export type PoLineCategory = 'S' | 'Z' | 'E' | 'O';

export type Supplier = { lead_time_days?: number; safety_days?: number; name: string; trn?: string | null; email?: string | null; country: string; address?: string | null; };
export type PoLine = {
	item_id?: string | null;
	description: string;
	quantity: string;
	unit_code: string;
	unit_price: string;
	tax_category: PoLineCategory;
	received?: string;
};
export type PoInput = {
	supplier: Supplier;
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
export type PoReceipt = { date: string; lines: { line: number; quantity: string }[]; movements: string[]; by: string; at: string };
export type PurchaseOrder = PoInput & {
	id: string;
	number: string;
	status: PoStatus;
	expense_id?: string | null;
	receipts: PoReceipt[];
	sent_at?: string | null;
	sent_to: string[];
	created_by?: string | null;
	/** The supplier's answer in its portal (docs/SUPPLIERS.md). */
	supplier_ack?: { decision: 'accepted' | 'rejected'; at: string; note: string | null } | null;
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

export type ApprovalSettings = { enabled: boolean; threshold_aed?: string | null };
export type QueuedExpense = Expense & { submitted_by_name?: string | null; can_decide: boolean };
export type ApprovalQueue = { settings: ApprovalSettings; pending: QueuedExpense[]; rejected: QueuedExpense[] };
