// Payroll API types (backend/src/payroll.rs).
export type EmployeeInput = {
	name: string;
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
	notes?: string;
	/** Custom fields (docs/CUSTOMIZATION.md). */
	custom_fields?: Record<string, unknown>;
};
export type Employee = EmployeeInput & { id: string; fixed_monthly: string; /** False for someone People (HR) added whose pay and bank details are still missing. */ payroll_ready?: boolean };

export type RunStatus = 'draft' | 'approved' | 'paid';
export type RunLine = {
	employee_id: string;
	name: string;
	nationality: string;
	person_id: string;
	routing_code: string;
	iban: string;
	fixed: string;
	variable: string;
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
};
export type AttendanceApplied = { timesheets: string[]; months: string[]; overtime: string; deductions: string; unpaid_days: number; overtime_minutes: number; half_pay_days: number };
export type Run = {
	id: string;
	month: string;
	status: RunStatus;
	lines: RunLine[];
	totals: { employees: number; gross: string; deductions: string; net: string; reimbursements?: string };
	/** Expense claims paid with the run, outside the WPS file. */
	reimbursements?: import('./claims.ts').RunReimbursement[];
	approved_by?: string;
	approved_at?: string;
	paid_on?: string;
	paid_by?: string;
	source?: 'imported' | null;
	employer_costs?: string;
	/** Draft runs: what approved attendance timesheets suggest per employee; nothing is added until applied. */
	attendance?: { employee_id: string; suggested: AttendanceApplied }[];
};
export type RunSummary = Pick<Run, 'id' | 'month' | 'status' | 'paid_on' | 'source'> & { employees: number; gross: string; deductions: string; net: string };

export type ImportPreset = { name: string; columns: Record<string, string>; date_format: string };
export type PayrollSettings = { employer_id: string; routing_code: string; reference?: string; payment_account?: string; import_presets?: ImportPreset[] };

// POST /payroll/import report (backend/src/payroll/import.rs).
export type PayrollImportReport = {
	dry_run: boolean;
	month: string;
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
	entitlement: string;
	provision: string;
};
export type Gratuity = { as_of: string; employees: GratuityRow[]; total_entitlement: string; total_provision: string };
