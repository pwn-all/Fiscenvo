// Expense claim API types (backend/src/claims.rs) and the scan-to-receipt mapping.
import { sumAmounts } from './calc.ts';

export type ClaimStatus = 'draft' | 'submitted' | 'rejected' | 'approved' | 'reimbursed';
export const CLAIM_TONE: Record<ClaimStatus, string> = { draft: '', submitted: 'warn', rejected: 'danger', approved: 'info', reimbursed: 'ok' };
export type VatDocument = 'full' | 'simplified' | 'none';
export const VAT_DOCUMENTS: VatDocument[] = ['simplified', 'full', 'none'];

export type ReceiptInput = {
	date: string;
	supplier_name: string;
	supplier_trn?: string | null;
	supplier_country: string;
	document_number?: string | null;
	category: string;
	currency: string;
	exchange_rate?: string | null;
	/** The rate a tax invoice in another currency states for its VAT in AED (Central Bank rate). */
	tax_exchange_rate?: string | null;
	amount: string;
	vat_amount: string;
	vat_document: VatDocument;
	treatment?: 'reverse_charge' | 'import_goods' | null;
	project_id?: string | null;
	notes?: string | null;
	/** Category `employee_benefits`: the exception that lets the company recover its VAT. */
	employee_benefit?: import('./types.ts').EmployeeBenefit | null;
	/** Paid in cash: counts for the cash limit of input VAT (MD 256/2026). */
	paid_in_cash?: boolean;
	/** Tracking dimensions of its cost (B115), carried to the purchase booked from it. */
	dims?: import('./dimensions.ts').Dims;
};
export type ClaimReceipt = ReceiptInput & {
	id: string;
	has_file: boolean;
	file_type?: string | null;
	expense_id?: string | null;
	total_aed: string;
	vat_recoverable: boolean;
};
export type Claim = {
	id: string;
	number: string;
	status: ClaimStatus;
	title: string;
	claimant?: string | null;
	claimant_name?: string | null;
	mine: boolean;
	can_decide: boolean;
	total_aed: string;
	receipts: ClaimReceipt[];
	submitted_at?: string | null;
	decision?: { status: string; by_name: string; at: string; comment?: string | null } | null;
	payroll_run_id?: string | null;
	employee_id?: string | null;
	reimbursement?: { via: 'bank' | 'payroll'; date: string; account: string } | null;
	created_at: string;
	updated_at: string;
};
/** A payroll run's reimbursements (`GET /payroll/runs/:id`). */
export type RunReimbursement = { claim_id: string; number: string; claimant_name?: string | null; employee_id?: string | null; amount: string; status: ClaimStatus };

/** Receipt fields from a scan (the expense readers give net and VAT): the total paid, and a guess at
 *  the tax document: a seller TRN with VAT printed is most likely a simplified tax invoice. */
export function fromScan(s: Record<string, unknown>): Partial<Record<keyof ReceiptInput, string>> {
	const str = (k: string) => (typeof s[k] === 'string' && (s[k] as string).trim() ? (s[k] as string).trim() : undefined);
	const out: Partial<Record<keyof ReceiptInput, string>> = {};
	for (const k of ['date', 'supplier_name', 'supplier_trn', 'supplier_country', 'document_number', 'category', 'currency'] as const) {
		const v = str(k);
		if (v) out[k] = v;
	}
	// Reverse charge and import VAT are self-assessed, never paid to the seller: not part of what the employee paid.
	const kind = str('treatment');
	const selfAssessed = kind === 'reverse_charge' || kind === 'import_goods';
	if (selfAssessed) out.treatment = kind;
	const [net, vat] = [str('net_amount'), selfAssessed ? '0.00' : str('vat_amount')];
	if (net) out.amount = sumAmounts([net, vat]);
	if (vat) out.vat_amount = vat;
	const notes = str('description');
	if (notes) out.notes = notes;
	out.vat_document = out.supplier_trn && vat && Number(vat) > 0 ? 'simplified' : 'none';
	return out;
}
