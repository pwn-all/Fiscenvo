// Types of the bank API (/api/companies/:cid/bank/…).
export type BankAccount = {
	id: string;
	name: string;
	/** `card`: a credit card, a liability (ledger 2020–2049; docs/BANK.md "Credit cards"); `clearing`: a payment
	 * provider's balance (docs/BANK.md "Payment providers"). */
	kind: 'bank' | 'card' | 'clearing';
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
	/** VAT treatment of income on an income account (exempt when absent). */
	vat?: 'zero' | 'out_of_scope' | null;
};
export type BankSuggestion = {
	/** `payout`: a marketplace settlement's payout; accepting it categorises the line to 1160. `batch`: a supplier
	 * payment batch the bank paid as one debit; accepting it pays each of its bills. */
	kind: 'invoice' | 'expense' | 'claim' | 'payout' | 'batch' | 'payroll_run' | 'payroll_return' | 'payment' | 'transfer' | 'cheque';
	id: string;
	/** A `payroll_return`'s employee. */
	employee_id?: string;
	/** A `payment` candidate's recorded payment; `links`: several recorded payments the line is together. `transfer`:
	 * `id` is the other leg (a line of another own account, e.g. a payment provider's payout). */
	payment_id?: string;
	links?: { kind: 'payment'; id: string; payment_id: string }[];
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
export type PreviewLine = {
	date: string;
	amount: string;
	description: string;
	reference?: string | null;
	counterparty?: string | null;
	balance?: string | null;
	duplicate: boolean;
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
};
export type ImportResult = {
	import_id: string | null;
	imported: number;
	duplicates: number;
	automation?: { rules: number; expenses: number; invoices: number };
};
export type BankImport = { id: string; account_id: string; filename?: string | null; format: string; lines: number; created_at: string; reconciled: number };
export type BankRule = {
	id: string;
	contains: string;
	direction: 'in' | 'out' | 'any';
	account?: string | null;
	supplier?: string | null;
	category?: string | null;
	treatment?: string | null;
	auto: boolean;
};
export type AiBankSuggestion = {
	kind: string;
	account: string | null;
	confidence: string;
	notes?: string | null;
	expense?: Record<string, string>;
};
