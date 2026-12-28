// Projects and time tracking types (backend/src/projects.rs, docs/PROJECTS.md).
import { normalizeDigits } from './calc.ts';
import type { TaxCategory } from './types.ts';

export const BILLING = ['project_rate', 'member_rate', 'fixed_fee', 'non_billable'] as const;
export const PROJECT_STATUSES = ['active', 'completed', 'archived'] as const;
export type Billing = (typeof BILLING)[number];
export type ProjectStatus = (typeof PROJECT_STATUSES)[number];

export type MemberRate = { user_id: string; rate?: string | null; cost_rate?: string | null };
export type ProjectData = {
	name: string;
	code?: string | null;
	customer_id?: string | null;
	status: ProjectStatus;
	billing: Billing;
	currency: string;
	hourly_rate?: string | null;
	fixed_fee?: string | null;
	budget_hours?: string | null;
	budget_amount?: string | null;
	start_date?: string | null;
	end_date?: string | null;
	notes?: string | null;
	tax_category: TaxCategory;
	/** Exemption reason of an exempt (E) project. */
	exemption_code?: string | null;
	members: MemberRate[];
	/** Custom fields (docs/CUSTOMIZATION.md). */
	custom_fields?: Record<string, unknown>;
	/** Pre-approved by the Emirates Research and Development Council: its spend can earn the R&D Tax Credit. */
	rd?: RdApproval | null;
};
export type RdApproval = { council_ref: string; approved_on: string };
export type Figures = {
	hours: string;
	billable_hours: string;
	unbilled_hours: string;
	unbilled_time: string;
	unbilled_expenses: string;
	revenue: string;
	draft: string;
	expenses: string;
	time_cost: string;
	/** AED, goods from stock; null when there are some whose cost this member may not see (then no margin either). */
	stock_cost: string | null;
	margin: string | null;
	margin_percent: string | null;
	/** AED; null on a project in another currency when no exchange rate could be had, or with a hidden stock cost. */
	used_amount: string | null;
	hours_used_percent: string | null;
	amount_used_percent: string | null;
	fee_remaining: string | null;
};
/** The rate the figures valued billable time at (projects in another currency, docs/FX-RATES.md). */
export type ProjectFx = { rate: string; short: string; rate_date: string };
export type Project = ProjectData & { id: string; customer_name: string | null; figures: Figures; fx?: ProjectFx | null; created_at: string; updated_at: string };
export type Member = { id: string; name: string };
export type TimeEntry = {
	updated_at: string;
	id: string;
	project_id: string;
	project_name: string | null;
	user_id: string | null;
	user_name: string | null;
	date: string;
	minutes: number;
	task?: string | null;
	description?: string | null;
	billable: boolean;
	rate?: string | null;
	cost_rate?: string | null;
	value: string;
	invoice_id: string | null;
	running_since: string | null;
};
export type ProjectExpense = { id: string; date: string; supplier_name: string; description: string; net_aed: string; credit_note: boolean; invoice_id: string | null };
export type ProjectInvoice = { id: string; kind: string; number: string | null; status: string; issue_date: string; currency: string; total: string };
/** `team`: the company's members (for rate pickers). */
export type ProjectDetail = Project & { entries: TimeEntry[]; expenses: ProjectExpense[]; invoices: ProjectInvoice[]; team: Member[] };
export type ProjectList = { projects: Project[]; members: Member[] };
export type Timer = { running: TimeEntry | null; stopped?: TimeEntry | null };
export type Cell = { date: string; minutes: number; entries: number; updated_at: string | null; locked: boolean };
export type Timesheet = {
	start: string;
	days: string[];
	rows: { project_id: string; name: string; status: ProjectStatus; cells: Cell[]; minutes: number }[];
	totals: number[];
	minutes: number;
	projects: { id: string; name: string }[];
};

export const emptyProject = (vatRegistered: boolean): ProjectData => ({
	name: '',
	status: 'active',
	billing: 'project_rate',
	currency: 'AED',
	tax_category: vatRegistered ? 'S' : 'O',
	members: [],
	custom_fields: {}
});

/** "1.5", "1,5", "1:30" or "90m" → minutes; null when not a duration. */
export function parseDuration(text: string): number | null {
	const s = normalizeDigits(text).trim().toLowerCase().replace(',', '.');
	if (!s) return 0;
	let m: RegExpMatchArray | null;
	if ((m = s.match(/^(\d{1,2}):([0-5]\d)$/))) return Number(m[1]) * 60 + Number(m[2]);
	if ((m = s.match(/^(\d{1,4})\s*m(in)?$/))) return Number(m[1]);
	if ((m = s.match(/^(\d{1,2}(?:\.\d{1,2})?)\s*h?$/))) return Math.round(Number(m[1]) * 60);
	return null;
}

/** Time still to be billed. Only hourly work bills its hours: under a fixed fee, or none, they are not asked for nor sent. */
export const unbilledTime = (p: Pick<ProjectDetail, 'billing' | 'entries'>): TimeEntry[] =>
	p.billing === 'project_rate' || p.billing === 'member_rate' ? p.entries.filter((e) => e.billable && !e.invoice_id && !e.running_since) : [];

/** A single purchase line can carry one effective project ("" for none). */
export function purchaseProject(lines: { project_id?: string | null }[], header: string): string | null {
	const project = lines[0]?.project_id || header;
	return lines.every((l) => (l.project_id || header) === project) ? project : null;
}

/** Minutes as h:mm (0:45, 2:30). */
export function formatDuration(minutes: number): string {
	return `${Math.floor(minutes / 60)}:${String(minutes % 60).padStart(2, '0')}`;
}
