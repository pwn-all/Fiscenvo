// Payroll API types (backend/src/payroll.rs).
export type EmployeeInput = {
	name: string;
	emirates_id?: string;
	person_id: string;
	nationality: string;
	designation?: string;
	joining_date: string;
	end_date?: string;
	routing_code: string;
	iban: string;
	basic: string;
	housing: string;
	transport: string;
	other_allowances: string;
	notes?: string;
};
export type Employee = EmployeeInput & { id: string; fixed_monthly: string };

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
	gross: string;
	net: string;
};
export type Run = {
	id: string;
	month: string;
	status: RunStatus;
	lines: RunLine[];
	totals: { employees: number; gross: string; deductions: string; net: string };
	approved_by?: string;
	approved_at?: string;
	paid_on?: string;
	paid_by?: string;
};
export type RunSummary = Pick<Run, 'id' | 'month' | 'status' | 'paid_on'> & { employees: number; gross: string; deductions: string; net: string };

export type PayrollSettings = { employer_id: string; routing_code: string; reference?: string; payment_account?: string };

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
