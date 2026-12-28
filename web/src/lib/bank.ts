// Types of the bank API (/api/companies/:cid/bank/…).
import { decimalInput } from './calc.ts';
import { isDecimal } from './validators.ts';

/** A typed amount of an entry as the server takes it (money out negative). The direction chosen gives the sign: one typed as
 * well is an error of the field, never a second direction. */
export function entryAmount(typed: string, out: boolean): { amount: string } | { error: string } {
	const amount = decimalInput(typed).trim();
	if (!amount) return { error: 'required' };
	if (isDecimal(amount, 2)) return Number(amount) > 0 ? { amount: out ? `-${amount}` : amount } : { error: 'out_of_range' };
	return { error: isDecimal(amount, 2, true) ? 'no_sign' : 'invalid_decimal' };
}

export type ProviderBalance = { date: string | null; currency: string; provider?: string; book?: string; difference?: string; ok: boolean };
export type BankAccount = {
	updated_at?: string;
	comparison?: ProviderBalance;
	id: string;
	name: string;
	/** `card`: a credit card, a liability (ledger 2020–2049; docs/BANK.md "Credit cards"); `clearing`: a payment
	 * provider's balance (docs/BANK.md "Payment providers"); `cash`: a cash float (1001–1009, "Cash floats"), whose
	 * balance is the ledger's. */
	kind: 'bank' | 'card' | 'clearing' | 'cash';
	custodian?: string | null;
	/** A clearing account's provider (`stripe`, `pos`, `plugin:<install id>`), its fees' VAT and tax invoices. */
	provider?: string | null;
	fee_vat?: 'reverse_charge' | 'standard' | null;
	fee_tax_invoice?: boolean;
	bank?: string | null;
	iban?: string | null;
	bic?: string | null;
	currency: string;
	ledger_code: string;
	opening_balance: string;
	opening_date?: string | null;
	exchange_rate?: string | null;
	balance: string;
	statement_balance: string | null;
	last_date: string | null;
	counts: { unmatched: number; total: number };
	has_mapping: boolean;
	/** Out of use: hidden from imports, matching and pickers; lines and history kept (docs/BANK.md). */
	archived: boolean;
};
export type BankTotals = Record<BankAccount['kind'], string>;
/** `GET /bank/balances` (docs/BANK.md "Balances and totals"): each account in use, and the totals in AED by kind. */
export type BankBalances = {
	as_of: string;
	accounts: (Pick<BankAccount, 'id' | 'name' | 'kind' | 'bank' | 'iban' | 'currency' | 'balance' | 'last_date'> & { balance_aed: string; books: string | null; from_books: boolean; unmatched: number })[];
	totals: BankTotals;
	/** What the ledger says; null for a member whose books are not whole (no accounting area or payroll totals). */
	books: BankTotals | null;
	/** What the books hold on 1010 when no account has that code: payments recorded without an account. */
	unassigned: string | null;
};
export type LedgerAccount = { code: string; name: string };
export type BankOverview = { accounts: BankAccount[]; ledger_accounts: LedgerAccount[] };

export type BankStatus = 'unmatched' | 'matched' | 'categorised' | 'ignored';
/** `payroll_run`: a pay run's WPS transfer; `payroll_return`: an employee's salary returned or paid again. */
/** `payment`: a payment already recorded on invoice (or credit note) `id`, reconciled with the line (`payment_id`). */
export type BankLink = { kind: 'invoice' | 'expense' | 'claim' | 'payroll_run' | 'payroll_return' | 'payment' | 'cheque'; id: string; payment_id?: string | null; amount: string; label: string; employee_id?: string | null };
export type BankTx = {
	id: string;
	account_id: string;
	import_id: string | null;
	date: string;
	amount: string;
	description: string;
	reference?: string | null;
	counterparty?: string | null;
	balance?: string | null;
	status: BankStatus;
	links: BankLink[];
	account?: string | null;
	by?: 'auto' | 'rule' | null;
	note?: string | null;
	/** VAT treatment of income on an income account (absent: exempt because nobody chose, on lines booked before). */
	vat?: 'zero' | 'out_of_scope' | 'exempt' | null;
	/** Several accounts the line is split across (`account` is then empty). */
	splits?: BankSplit[];
	/** What a match wrote off, signed as it moved the bank. */
	difference?: BankSplit | null;
	/** Entered by hand (a cash float's movement). */
	manual?: boolean;
	facility?: { id: string; part: FacilityPart } | null;
	einvoice_reason?: string | null;
	/** From the bank's notification: its statement has not brought the line yet. */
	provisional?: boolean;
	/** The day its statement booked it, while a reconciled line keeps the notified one. */
	booked_on?: string | null;
};
export type BankSplit = { account: string; amount: string; vat?: string | null; note?: string | null };
export type BankSuggestion = {
	/** `payout`: a marketplace settlement's payout; accepting it categorises the line to 1160. `batch`: a supplier
	 * payment batch the bank paid as one debit; accepting it pays each of its bills. */
	kind: 'invoice' | 'expense' | 'claim' | 'payout' | 'batch' | 'payroll_run' | 'payroll_return' | 'payment' | 'transfer' | 'facility' | 'cheque';
	id: string;
	/** A `facility` candidate's movement; a loan instalment's principal outstanding as the app shows it;
	 * `interest_required`: a variable-rate instalment, matched only with the interest of the bank's statement. */
	part?: FacilityPart;
	outstanding?: string;
	interest_required?: boolean;
	/** A `payroll_return`'s employee. */
	employee_id?: string;
	/** A `payment` candidate's recorded payment; `links`: several recorded payments the line is together. `transfer`:
	 * `id` is the other leg (a line of another own account, e.g. a payment provider's payout). */
	payment_id?: string;
	links?: { kind: 'payment'; id: string; payment_id: string }[];
	/** A document in another currency than the account's: `amount` is in this one, and the line pays it alone. */
	currency?: string;
	label: string;
	detail: string;
	amount: string;
	score: number;
	confidence: 'high' | 'medium' | 'low';
	reasons: string[];
};

export type CsvMapping = {
	header_row: number;
	date?: number | null;
	description: number[];
	amount?: number | null;
	debit?: number | null;
	credit?: number | null;
	balance?: number | null;
	reference?: number | null;
	counterparty?: number | null;
	date_format: string;
	decimal_comma: boolean;
};
export type BankImportReview = { account: string; expected_currency?: string; content: string; filename: string; mapping?: CsvMapping };

/** Return the exact reviewed request. Both mappings come from the same ordered set of form fields. */
export function reviewedImport(reviewed: BankImportReview | null, current: BankImportReview): BankImportReview | null {
	if (!reviewed || reviewed.account !== current.account || reviewed.expected_currency !== current.expected_currency || reviewed.content !== current.content || reviewed.filename !== current.filename) return null;
	return JSON.stringify(reviewed.mapping) === JSON.stringify(current.mapping) ? reviewed : null;
}

export type PreviewLine = {
	date: string;
	amount: string;
	description: string;
	reference?: string | null;
	counterparty?: string | null;
	balance?: string | null;
	duplicate: boolean;
	/** What an OFX correction does to the line it names. */
	correction?: 'replace' | 'delete' | null;
};
export type BankPreview = {
	format: 'csv' | 'mt940' | 'camt053';
	mapping: CsvMapping | null;
	headers: string[];
	sample: string[][];
	errors: { row: number; problem: string }[];
	warnings: string[];
	lines: PreviewLine[];
	new: number;
	duplicates: number;
	corrections: number;
	/** Lines already here that take the bank's id from this file, for its later corrections. */
	identified: number;
};
/** Whether importing the file changes anything. */
export const brings = (p: Pick<BankPreview, 'new' | 'corrections' | 'identified'>) => p.new + p.corrections + p.identified > 0;
export type ImportResult = {
	import_id: string | null;
	imported: number;
	corrected: number;
	duplicates: number;
	identified: number;
	automation?: { rules: number; expenses: number; invoices: number };
};
export type BankImport = { id: string; account_id: string; filename?: string | null; format: string; lines: number; created_at: string; reconciled: number };
export type RuleCondition = { field: 'text' | 'description' | 'reference' | 'counterparty' | 'amount'; op: string; value: string; to?: string | null };
export type RuleSplit = { account: string; percent?: string | null; amount?: string | null; vat?: string | null; dims?: import('./dimensions.ts').Dims };
/** The parts of a split whose income has no VAT treatment yet: nobody but the person who writes the rule can say. */
export const unchosenVat = (splits: { account: string; vat: string }[]): Record<string, string> =>
	Object.fromEntries(splits.flatMap((s, i) => (/^4/.test(s.account) && !s.vat ? [[`splits.${i}.vat`, 'required']] : [])));
export type BankRule = {
	updated_at?: string;
	id: string;
	contains: string;
	direction: 'in' | 'out' | 'any';
	conditions?: RuleCondition[];
	any?: boolean;
	account_ids?: string[];
	priority: number;
	account?: string | null;
	vat?: string | null;
	/** Tracking dimensions of the line it posts (B115). */
	dims?: import('./dimensions.ts').Dims;
	splits?: RuleSplit[];
	supplier?: string | null;
	supplier_id?: string | null;
	category?: string | null;
	treatment?: string | null;
	auto: boolean;
};

export type ReconItem = { date: string; kind: string; reference: string; description: string; amount: string; id?: string };
/** A bank reconciliation statement (docs/BANK.md "Reconciliation statements"). */
export type Reconciliation = {
	preview_hash?: string;
	id?: string;
	account_id?: string;
	status?: 'locked' | 'reopened';
	account: string;
	code: string;
	date: string;
	start?: string | null;
	statement_balance: string;
	ledger_balance: string;
	outstanding: ReconItem[] | number;
	unmatched: ReconItem[] | number;
	expected: string;
	difference: string;
	by?: string;
	at?: string;
	reopened_by?: string;
	reopened_at?: string;
};

export type FacilityKind = 'line' | 'loan' | 'lc' | 'guarantee';
export type FacilityPart = 'drawdown' | 'instalment' | 'margin' | 'release' | 'charge' | 'invocation';
export function facilityEventCurrency(kind: string, facilityCurrency: string, billCurrency?: string): string | undefined {
	return kind === 'bill_paid' ? billCurrency : facilityCurrency;
}

export type FacilityEvent = { kind: string; date: string; amount?: string | null; amount_currency?: string | null; expiry?: string | null; expense_id?: string | null; loan_id?: string | null; note?: string | null; by?: string | null };
/** A bank facility (docs/FACILITIES.md): a credit line, a loan, a letter of credit or a guarantee, with its figures. */
export type Facility = {
	updated_at?: string;
	id: string;
	kind: FacilityKind;
	status: 'open' | 'closed';
	name: string;
	bank: string;
	reference?: string | null;
	account_id?: string | null;
	line_id?: string | null;
	currency: string;
	rate?: string | null;
	amount: string;
	start: string;
	expiry?: string | null;
	notes?: string | null;
	loan?: { rate: string; method: 'annuity' | 'equal' | 'bullet' | 'custom'; every: number; day_count: string; variable?: boolean; schedule: { date: string; principal: string; interest: string }[] } | null;
	supplier?: string | null;
	purchase_order_id?: string | null;
	/** The order, project or contract it secures: entered by a tool, kept by the form. */
	link?: { kind: string; id: string; label?: string | null } | null;
	direction?: 'issued' | 'received' | null;
	guarantee_kind?: string | null;
	counterparty?: string | null;
	claim_expiry?: string | null;
	margin_percent: string;
	commission_percent: string;
	commission_months: number;
	events: FacilityEvent[];
	margin_held: string;
	lines: { date: string; part: FacilityPart; amount: string }[];
	schedule?: { date: string; principal: string; interest: string; paid: boolean }[];
	drawn?: string;
	repaid?: string;
	outstanding?: string;
	current?: string;
	non_current?: string;
	accrued_interest?: string;
	utilised?: string;
	available?: string;
	open_amount?: string;
};
export type AiBankSuggestion = {
	kind: string;
	account: string | null;
	confidence: string;
	notes?: string | null;
	expense?: Record<string, string>;
};

export function bankPage(account: string, status: BankStatus | 'all', search: string, page: number, size: number) {
	const params = new URLSearchParams({ offset: String((page - 1) * size), limit: String(size) });
	if (account) params.set('account_id', account);
	if (status !== 'all') params.set('status', status);
	if (search.trim()) params.set('q', search.trim());
	return params;
}
