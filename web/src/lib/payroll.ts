// Payroll API types (backend/src/payroll.rs).
import { sumAmounts } from './calc.ts';

export type EmployeeInput = {
	name: string;
	/** Tracking dimension values of their pay (B115): a run keeps the ones of the day it was made. */
	dims?: Record<string, string>;
	emirates_id?: string;
	person_id: string;
	nationality: string;
	designation?: string;
	/** For attendance reports by department. */
	department?: string;
	joining_date: string;
	end_date?: string;
	routing_code: string;
	iban: string;
	basic: string;
	housing: string;
	transport: string;
	other_allowances: string;
	/** The first day this pay applies on; none: since they joined. */
	pay_from?: string | null;
	notes?: string;
	/** Pension insurance of a UAE or GCC national (docs/PAYROLL.md "Pensions"). */
	pension?: Pension | null;
	/** A part-time worker's contracted hours a week; none: full time. */
	hours_per_week?: string | null;
	/** A savings scheme that replaces gratuity from a date (DIFC DEWS, Cabinet Resolution 96/2023). */
	eos?: Eos | null;
	/** A contractual air ticket: amount every so many months. */
	air_ticket?: { amount: string; every_months: number } | null;
	/** Custom fields (docs/CUSTOMIZATION.md). */
	custom_fields?: Record<string, unknown>;
	/** Not on payroll (a partner, a contractor): never in a pay run, and no pay asked. */
	off_payroll?: boolean;
};
export type Eos = { scheme: 'dews' | 'savings'; from: string; basic?: string | null };
export type PensionScheme = 'gpssa' | 'adpf' | 'gcc';
export type Pension = {
	scheme: PensionScheme;
	/** The day first insured with the fund, with any employer: picks the cohort's rates. */
	registered_on: string;
	number?: string;
	country?: string;
	employee_rate?: string;
	employer_rate?: string;
	government_rate?: string;
	/** The contribution salary registered with the fund, instead of the components. */
	salary?: string;
	components?: string[];
	gratuity?: boolean;
};
export type Contribution = { scheme: string; salary: string; employee: string; employer: string; government: string; gratuity?: boolean };
export type DeductionKind = 'loan' | 'advance' | 'absence' | 'penalty' | 'overpayment' | 'damage' | 'iloe_fine' | 'other';
export type Deduction = { kind: DeductionKind; amount: string; loan_id?: string | null; note?: string | null };
/** The deductions someone typed: a row left as it was added goes, one with a note or a kind but no amount is asked for it. */
export const typedDeductions = (items: Deduction[]): Deduction[] => items.filter((d) => d.amount.trim() || d.note?.trim() || d.kind !== 'other');
/** A monthly pay with the day it applies from (none: since the employee joined). */
export type Pay = { from?: string | null; basic: string; housing: string; transport: string; other_allowances: string };
export const fixedPay = (p: Pay) => sumAmounts([p.basic, p.housing, p.transport, p.other_allowances]);
export type Employee = EmployeeInput & {
	id: string;
	/** The version read, which an edit sends back. */
	updated_at?: string;
	/** Today's: the pay on the record can be a change still to come (`coming_pay`). */
	fixed_monthly: string;
	coming_pay?: { from: string; fixed_monthly: string } | null;
	/** The pays before the one on the record, the oldest first. */
	pay_before?: Pay[];
	/** The first of the month being prepared: from when a change of pay saved without a day counts. */
	next_pay_from?: string;
	/** False for someone People (HR) added whose pay and bank details are still missing. */
	payroll_ready?: boolean;
	/** Unemployment insurance category by basic wage (A up to AED 16,000) and the employee's monthly premium. */
	iloe?: { category: 'A' | 'B'; monthly_premium: string };
};

const PAY = ['basic', 'housing', 'transport', 'other_allowances'] as const;
/** The first day the form offers for the pay in it (empty: none is asked): of a changed pay, the day of the change still to
 * come it corrects or else the month being prepared; of the pay as saved, its own. */
export function payFirstDay(saved: Employee | undefined, form: Pay): string {
	if (!saved || !Number(saved.basic)) return '';
	const changed = PAY.some((k) => Number(form[k] || 0) !== Number(saved[k] || 0));
	return (changed ? (saved.coming_pay?.from ?? saved.next_pay_from) : saved.pay_from) ?? '';
}

/** Who a pay run for `month` (YYYY-MM) refuses until their pay is set: employed in it, on payroll, details missing. */
export const needsPay = (list: Employee[], month: string) => list.filter((e) => !e.off_payroll && !e.payroll_ready && e.joining_date <= `${month}-31` && (!e.end_date || e.end_date >= `${month}-01`));

export type RunStatus = 'draft' | 'approved' | 'paid';
export type RunLine = {
	employee_id: string;
	name: string;
	nationality: string;
	person_id: string;
	routing_code: string;
	iban: string;
	fixed: string;
	/** A pay that changed within the line's days: each from its first day; `fixed` is the last one's. */
	pay_parts?: Pay[];
	variable: string;
	/** Of `variable`: wages of earlier months whose run was approved before the employee was registered. */
	arrears?: { month: string; amount: string; pension?: { employee: string } }[];
	deductions: string;
	leave_days: number;
	start: string;
	end: string;
	days: number;
	fixed_paid: string;
	/** Imported runs: fixed pay as the payroll system paid it. */
	paid_fixed?: string | null;
	employer_costs?: string;
	gross: string;
	net: string;
	/** What approved attendance timesheets added to this line (docs/ATTENDANCE.md "Payroll"). */
	attendance?: AttendanceApplied | null;
	/** Typed deductions; `deductions` is their total with the pension share and attendance's half-pay days. */
	deduction_items?: Deduction[];
	pension?: Contribution | null;
	/** Of the employee's pension share, what this pay could not take: the company pays it for them. Below 0: given back. */
	pension_carried?: string;
	/** Unused leave paid in cash with the run, and a contractual air ticket. */
	leave_encashment?: { days: string; amount: string } | null;
	air_ticket?: string;
	/** What approval measured: unused leave days and their provision, the month's ticket accrual. */
	provision?: { leave_days?: string | null; leave?: string | null; ticket: string } | null;
	/** The month's savings-scheme contribution, instead of gratuity. */
	scheme?: { scheme: 'dews' | 'savings'; from: string; rate: string; salary: string; amount: string } | null;
	hours_ratio?: string | null;
	temporary?: boolean;
};
export type AttendanceApplied = { timesheets: string[]; months: string[]; overtime: string; deductions: string; unpaid_days: number; overtime_minutes: number; half_pay_days: number; /** Earlier months' unpaid and half-pay days taken back, and what the limits on deductions left out. */ overpaid?: string; overpaid_days?: number; unrecovered?: string; /** Leave days paid otherwise than approved, as leave recorded since for earlier days counts first, and what that owes the employee. */ recounted?: [string, string][]; owed?: string };

/** The employee's pension share of the line's own days and of the earlier months it pays; `null` without a contribution. */
export function pensionShare(l: Pick<RunLine, 'pension' | 'arrears'>): string | null {
	const shares = [l.pension, ...(l.arrears ?? []).map((a) => a.pension)].filter((x) => x);
	return shares.length ? sumAmounts(shares.map((x) => x!.employee)) : null;
}

/** What a line deducts besides its typed deductions: the pension share as far as the pay took it, and what timesheets take off.
 * Below 0: a settlement gives back a share for a month that does not count. */
export function fixedDeductions(l: Pick<RunLine, 'pension' | 'pension_carried' | 'attendance' | 'arrears'>): string {
	const carried = l.pension_carried ?? '0';
	return sumAmounts([pensionShare(l), carried.startsWith('-') ? carried.slice(1) : `-${carried}`, l.attendance?.deductions, l.attendance?.overpaid]);
}
export type Settlement = {
	employee_id: string;
	last_day: string;
	reason: SettlementReason;
	/** A death: the day the employer learned of it, when later than the last day. */
	known_on?: string;
	years: string;
	gratuity: string;
	leave_days: string;
	leave_pay: string;
	/** The annual leave balance in Attendance when it was drafted; negative: taken beyond what was earned. */
	leave_balance?: string;
	notice_days: number;
	notice_by_worker: boolean;
	notice_pay: string;
	ticket: string;
	salary_days: number;
	salary: string;
	/** Pay also overpaid if the run's undated unpaid days fell before the last day: shown, never deducted. */
	undated_overpayment?: string;
	/** Overtime of the approved timesheets the settlement takes. */
	overtime?: string;
	/** What the pay could not cover of loans, notice, overpaid salary and pension shares: still owed. */
	unrecovered?: string;
	/** Loans and advances still owed and not deducted: no signed consent. */
	without_consent?: Deduction[];
};
export type SettlementReason = 'resignation' | 'termination' | 'contract_expiry' | 'dismissal' | 'death';
export type Run = {
	id: string;
	updated_at: string;
	month: string;
	status: RunStatus;
	kind: 'regular' | 'settlement';
	lines: RunLine[];
	totals: { employees: number; gross: string; deductions: string; net: string; reimbursements?: string; pension_employee?: string; pension_employer?: string; pension_government?: string };
	/** Wages are due on the 1st of the next month (WPS); a settlement 14 days after the last day, 10 for a death. */
	due_on: string;
	late_days: number;
	/** Employees transferred below 85% of the wage due. */
	under_85: string[];
	/** What the run transfers as a percentage of the wages due: the establishment complies from 85. */
	wps_ratio?: string | null;
	settlement?: Settlement | null;
	minimum_wage_override?: { by: string; at: string; reason: string; employees: string[] } | null;
	warnings?: { code: 'under_85' | 'run_under_85'; employee_id?: string }[];
	paid_from?: string | null;
	/** Expense claims paid with the run, outside the WPS file. */
	reimbursements?: import('./claims.ts').RunReimbursement[];
	approved_by?: string;
	approved_at?: string;
	paid_on?: string;
	paid_by?: string;
	source?: 'imported' | null;
	employer_costs?: string;
	/** Draft runs: what approved attendance timesheets suggest per employee; nothing is added until applied. `changed`:
	 * the line does not have these figures (not added yet, or worked out otherwise since). */
	attendance?: { employee_id: string; suggested: AttendanceApplied; changed: boolean }[];
	/** Draft regular runs: what approval would refuse, by field (`lines.2.deductions`). */
	problems?: Record<string, string>;
	/** Lines whose IBAN the bank did not confirm as the employee's (latest check): a warning before the WPS file. */
	iban_warnings?: { employee_id: string; result: string; valid: boolean }[];
	/** The latest salary file sent to the bank for this run (docs/PAYROLL.md "Through the bank"). */
	bank_file?: BankFile | null;
	/** When its WPS file was first downloaded: it is then never sent through the bank as well. */
	sif_at?: string | null;
	/** Provisions made before payroll ran here which the approval took over, and what no employee has earned of them. */
	taken_over?: Provisions | null;
	left_over?: Provisions | null;
	/** Of an approved run: who worked in its month and was registered since, with the wage no run pays. */
	left_unpaid?: { employee_id: string; name: string; amount: string }[];
	/** Draft regular runs: such wages of earlier months, for `variable` and the line's `arrears` to take. */
	arrears?: { employee_id: string; name: string; month: string; amount: string }[];
	/** Draft regular runs: employees whose approved settlement ended their service before their last working day now. */
	left_out?: { employee_id: string; name: string; last_day: string }[];
	/** Draft regular runs: whom they no longer fit. Approval refuses all but `pay` and the loan instalments due (`amount`) that
	 * are not on the line (`loan`) or are there with another amount (`loan_amount`); `POST …/redraft` makes the draft again. */
	outdated?: { employee_id: string; name: string; why: 'added' | 'left' | 'coverage' | 'arrears' | 'pay' | 'loan' | 'loan_amount'; amount?: string }[];
	/** Approved runs: the last run approved after it that counts on it, to be taken back first. */
	later_run?: RunSummary | null;
	/** Approved runs: the first day it can be paid (a loan it recovers was lent then). */
	payable_from?: string | null;
	/** The bank line matched as its payment, and salaries the bank returned. */
	bank_line?: string | null;
	returns?: unknown[];
	/** Approvals taken back, the oldest first, with what each had given out. */
	taken_back?: { at: string; by: string; reason: string; approved_by?: string | null; approved_at?: string | null; net: string; sif_at?: string; slips_at?: string }[];
	/** Approved runs not with the bank: employees whose bank details or labour card number changed since. */
	details_changed?: string[];
};
export type Provisions = { gratuity?: string; leave?: string; ticket?: string };

/** unknown: sent, no answer yet (sending again asks the bank first; the same instruction goes only when it has none). */
export type BankFileStatus = 'unknown' | 'processing' | 'completed' | 'partial' | 'rejected';
export type BankFile = {
	id: string;
	status: BankFileStatus;
	reference?: string | null;
	code?: string | null;
	sandbox: boolean;
	provider: string;
	account: string;
	value_date: string;
	by: string;
	sent_at: string;
	checked_at?: string | null;
	records: { row: number; status: 'completed' | 'rejected' | 'processing'; code?: string | null; employee_id?: string | null; name?: string | null }[];
	/** A status check the bank did not answer (`bank_*`). */
	error?: string;
};
export type BankCapability = 'payroll_files' | 'wps_status' | 'wage_verification';
export type PayrollBankSettings = { connection?: string | null; account?: string | null; registration_number?: string | null; emirates_id?: string | null };
export type WageCheckItem =
	| { kind: 'missing'; emirates_id?: string | null; unified_number?: string | null; employee_id?: string | null; name?: string | null; end_date?: string | null }
	| { kind: 'extra'; employee_id: string; name: string; reason: 'no_emirates_id' | 'inactive' | 'not_listed' }
	| { kind: 'wage'; employee_id: string; name: string; ministry: string; app: string };
/** GET /payroll/bank */
export type PayrollBank = {
	settings: PayrollBankSettings;
	connections: { id: string; provider: string; name: string; sandbox: boolean; features: BankCapability[]; accounts: { id: string; name: string; currency: string }[] }[];
	/** The bridge did not answer (`bank_unavailable`…): the stored answers still show. */
	error?: string | null;
	/** What the chosen connection offers; anything else stays hidden. */
	features: BankCapability[];
	sandbox?: boolean | null;
	wps_status?: { checked_at: string; months: { month: string; status: string; date?: string | null }[] } | null;
	wage_check?: { checked_at: string; items: WageCheckItem[] } | null;
};
export type RunSummary = Pick<Run, 'id' | 'month' | 'status' | 'paid_on' | 'source' | 'kind' | 'due_on' | 'late_days'> & { employees: number; gross: string; deductions: string; net: string; name?: string | null };

export type ImportPreset = { name: string; columns: Record<string, string>; date_format: string };
export type PayrollSettings = {
	employer_id: string;
	routing_code: string;
	reference?: string;
	payment_account?: string;
	import_presets?: ImportPreset[];
	minimum_wage_basis?: 'basic' | 'gross' | null;
	/** The full-time week part-time hours are a share of (default 48). */
	full_time_hours?: string | null;
	/** What a day of unused leave is worth in the leave-salary provision. */
	leave_salary_basis?: 'basic' | 'gross' | null;
	/** Write EVP records (variable pay by kind) in the WPS file: some banks ask for them. */
	evp?: boolean;
	/** Saved on its own route (PUT /payroll/bank/settings). */
	bank?: PayrollBankSettings | null;
};

/** An employee loan or salary advance (docs/PAYROLL.md "Loans and advances"). */
export type LoanInput = { employee_id?: string; kind: 'loan' | 'advance'; date: string; amount: string; paid_from?: string; instalment: string; start_month: string; consent_file?: string | null; note?: string };
export type Loan = LoanInput & {
	updated_at?: string;
	id: string;
	employee_id: string;
	employee_name?: string | null;
	recovered: string;
	balance: string;
	recoveries: { run_id: string; month: string; kind: string; status: RunStatus; amount: string }[];
};

/** GET /payroll/wps-compliance?year= */
export type WpsMonth = {
	month: string;
	due_on: string;
	employees: number;
	/** Of them, registered after the run was approved: the wages no run pays. */
	missing: number;
	missing_amount: string;
	run_id?: string | null;
	status?: RunStatus | null;
	paid_on?: string | null;
	late_days?: number | null;
	overdue_days: number;
	/** Of an approved run: what is not paid yet, salaries the bank returned included. */
	outstanding?: string | null;
	under_85: string[];
	wps_ratio?: string | null;
	/** The ministry's own reading of the month, when the bank was asked. */
	ministry?: { status: string; date?: string | null } | null;
};
export type WpsCompliance = { year: number; months: WpsMonth[]; ministry_checked_at?: string | null; settlements: { run_id: string; employee_id: string; name?: string; last_day: string; due_on: string; status: RunStatus; paid_on?: string | null; late_days: number; overdue_days: number; outstanding: string }[] };

// POST /payroll/import report (backend/src/payroll/import.rs).
export type PayrollImportReport = {
	dry_run: boolean;
	month: string;
	expected_run: { month: string; id: string | null; updated_at: string | null };
	existing_run: string | null;
	replaces_draft: boolean;
	rows: { row: number; match: 'employee_id' | 'person_id' | 'emirates_id' | 'iban' | 'name' | 'new' | 'unknown'; employee_id: string | null; name: string; gross: string; deductions: string; net: string; employer_costs: string; errors: Record<string, string> }[];
	problems: number;
	new_employees: number;
	totals: { employees: number; gross: string; deductions: string; net: string; employer_costs: string };
};

export type GratuityRow = {
	employee_id: string;
	name: string;
	joining_date: string;
	end_date?: string;
	basic: string;
	years: string;
	unpaid_leave_days: number;
	national: boolean;
	/** The pension scheme insuring the employee, if any; `settlement_id`: their final settlement paid the gratuity. */
	pension?: PensionScheme | null;
	settlement_id?: string | null;
	entitlement: string;
	provision: string;
	hours_ratio?: string | null;
	temporary?: boolean;
	/** A savings scheme replacing gratuity: the entitlement is frozen at its start; its contributions so far. */
	scheme?: 'dews' | 'savings' | null;
	scheme_contributions: string;
	leave_days?: string | null;
	leave_provision: string;
	ticket_provision: string;
};
export type Gratuity = {
	as_of: string;
	employees: GratuityRow[];
	total_entitlement: string;
	total_provision: string;
	total_scheme_contributions: string;
	total_leave_provision: string;
	total_ticket_provision: string;
};
/** A payslip in self-service (`people/me`). */
export type Payslip = { run_id: string; month: string; kind: 'regular' | 'settlement'; status: RunStatus; paid_on?: string | null; gross: string; deductions: string; net: string };
