// People (HR) and recruitment (docs/PEOPLE.md): API types and pure helpers (unit-tested in selfcheck.test.ts).
import { decimalInput } from './calc.ts';

export type Contact = {
	email?: string | null;
	phone?: string | null;
	address?: string | null;
	emergency_name?: string | null;
	emergency_relation?: string | null;
	emergency_phone?: string | null;
};
export type Task = { kind: 'onboarding' | 'offboarding'; title: string; done: boolean; settlement?: boolean };
export type Asset = { kind: string; description: string; serial?: string | null; assigned_on?: string | null; returned_on?: string | null };
export type Doc = {
	id: string;
	employee_id: string;
	kind: string;
	status: 'current' | 'pending' | 'rejected' | 'replaced';
	expires_on: string | null;
	days_left: number | null;
	number: string | null;
	issued_on: string | null;
	note: string | null;
	filename: string | null;
	has_file: boolean;
	added_by: string;
	decided_by: string | null;
	employee_name?: string;
};
/** An HR profile: the person (shared with payroll) and the HR fields; never the pay. */
export type Person = {
	id?: string;
	/** The version read, which an edit sends back. */
	updated_at?: string;
	user_id?: string | null;
	name: string;
	nationality: string;
	emirates_id?: string | null;
	person_id?: string | null;
	designation?: string | null;
	joining_date: string;
	end_date?: string | null;
	department?: string | null;
	manager_id?: string | null;
	work_email?: string | null;
	work_phone?: string | null;
	contract_type?: string | null;
	contract_end?: string | null;
	probation_end?: string | null;
	notice_days?: number | string | null;
	/** A skilled job (MoHRE's classification of the work permit), which the Emiratisation targets count. */
	skilled?: boolean;
	/** Where the employee works from each date: the emirate and whether in a Free Zone (CT return 12.1.20-22, 12.1.39). */
	work_locations?: { from: string; emirate: string; free_zone: boolean }[];
	personal: Contact;
	checklist: Task[];
	assets: Asset[];
	payroll_ready?: boolean;
	/** Marked not on payroll (a partner, a contractor): never in a pay run. */
	off_payroll?: boolean;
	/** The first day of a change of pay still to come, to who reaches payroll; the amounts are Payroll's. */
	pay_changes_on?: string | null;
	documents?: Doc[];
	manager_name?: string | null;
	/** The employee's custom fields (the same as Payroll's). */
	custom_fields?: Record<string, unknown>;
	/** Certificates the employee asked for and HR has not answered (the people list). */
	certificate_requests?: number;
	/** Self-service only: their payslips and certificates. */
	payslips?: import('./payroll.ts').Payslip[];
	certificates?: Certificate[];
};
/** A certificate HR issued or an employee asked for (`experience` or `salary`). */
export type Certificate = {
	id: string;
	kind: 'experience' | 'salary';
	status: 'requested' | 'issued' | 'rejected';
	number: number | null;
	addressee?: string | null;
	note?: string | null;
	requested_at?: string | null;
	issued_at?: string | null;
	issued_by?: string | null;
	downloadable: boolean;
};
/** GET /people/emiratisation (docs/PEOPLE.md "Emiratisation"). */
export type Emiratisation = {
	as_of: string;
	employees: number;
	skilled: number;
	band: 'large' | 'small' | null;
	applies: boolean;
	deadline: string;
	rate: string | null;
	target: number;
	emiratis: number;
	counted: number;
	not_counted: { employee_id: string; name: string; reason: 'no_pension' | 'below_minimum_wage' | 'not_skilled' }[];
	shortfall: number;
	fine_per_emirati: string;
	fine: string;
};
export type OrgNode = { id: string; name: string; designation: string | null; department: string | null; reports: OrgNode[] };
export type Stage = { id: string; name: string };
export type PeopleSettings = {
	reminder_days: number[];
	retention_days: number;
	stages: Stage[];
	emiratisation: { band: 'large' | 'small' | null; listed_sector: boolean; fine: string | null };
};
export type Job = { id?: string; updated_at?: string; title: string; department?: string | null; location?: string | null; contract_type?: string | null; description?: string | null; status: 'draft' | 'open' | 'closed' };
export type Note = { at: string; by: string; text: string };
export type Interview = { at: string; minutes: number; location: string | null; interviewers: string[]; by: string };
export type Offer = { start_date?: string | null; salary?: string | null; note?: string | null };
export type Applicant = {
	updated_at?: string;
	id: string;
	job_id: string | null;
	status: 'active' | 'hired' | 'rejected';
	stage: string;
	name: string;
	email: string | null;
	phone: string | null;
	source: 'careers' | 'manual';
	rating: number | null;
	has_cv: boolean;
	next_interview: string | null;
	notes_count: number;
	employee_id: string | null;
	created_at: string;
	decided_at: string | null;
	message?: string | null;
	consent_at?: string | null;
	cv_name?: string | null;
	offer?: Offer | null;
	notes?: Note[];
	interviews?: Interview[];
};
export type Careers = { enabled: boolean; active?: boolean; url?: string; refreshed_at?: string };
/** What the public careers page shows (published by the company). */
export type CareersPage = { company: string; brand_color: string | null; retention_days: number; jobs: (Job & { id: string })[] };

export const KINDS = ['passport', 'residence_visa', 'emirates_id', 'work_permit', 'health_insurance', 'iloe', 'driving_licence', 'other'] as const;
export const CONTRACT_TYPES = ['full_time', 'part_time', 'temporary', 'flexible', 'remote', 'job_sharing'] as const;
export const ASSET_KINDS = ['laptop', 'phone', 'car', 'sim', 'access_card', 'other'] as const;

export const blankPerson = (today: string): Person => ({ name: '', nationality: '', joining_date: today, personal: {}, checklist: [], assets: [], custom_fields: {} });

/** A new employee's pay terms in People's add and hire flows (docs/PEOPLE.md "Adding an employee"): set now, later in
 * Payroll, or not on payroll. Only members who may change pay see them. */
export type PayTerms = { mode: 'now' | 'later' | 'off'; basic: string; housing: string; transport: string; other_allowances: string; routing_code: string; iban: string; hours_per_week: string };
export const blankPay = (): PayTerms => ({ mode: 'now', basic: '', housing: '', transport: '', other_allowances: '', routing_code: '', iban: '', hours_per_week: '' });
/** The request fields for the terms: `pay` with amounts as the server reads them (empty ones left to its defaults), `off_payroll`, or none. */
export function payBody(p: PayTerms): { pay?: Record<string, string | null>; off_payroll?: true } {
	if (p.mode === 'off') return { off_payroll: true };
	if (p.mode === 'later') return {};
	const amount = (x: string) => decimalInput(x).trim();
	const { basic, housing, transport, other_allowances, routing_code, iban, hours_per_week } = p;
	return {
		pay: {
			basic: amount(basic),
			housing: amount(housing),
			transport: amount(transport),
			other_allowances: amount(other_allowances),
			routing_code: routing_code.trim(),
			iban: iban.trim(),
			hours_per_week: amount(hours_per_week) || null
		}
	};
}

/** How urgent a document is: expired, within the first reminder stage, or fine (no expiry: no tone). */
export function expiryTone(daysLeft: number | null, firstStage = 60): 'danger' | 'warn' | 'ok' | '' {
	if (daysLeft === null) return '';
	return daysLeft < 0 ? 'danger' : daysLeft <= firstStage ? 'warn' : 'ok';
}

/** A stage id from its name (lowercase ASCII letters, digits, `_`), unique among `taken`, as the server requires. */
export function stageId(name: string, taken: string[]): string {
	const base =
		name
			.toLowerCase()
			.replace(/[^a-z0-9]+/g, '_')
			.replace(/^_+|_+$/g, '')
			.slice(0, 24) || 'stage';
	let id = base;
	for (let n = 2; taken.includes(id); n++) id = `${base}_${n}`;
	return id;
}

/** "60, 30, 7" → [60, 30, 7]: whole days, distinct, largest first. */
export function reminderDays(text: string): number[] {
	const days = text.split(/[^0-9]+/).filter(Boolean).map(Number);
	return [...new Set(days)].sort((a, b) => b - a);
}

/** Active applicants per stage, in the pipeline's order; one whose stage was removed shows in the first. */
export function byStage(applicants: Applicant[], stages: Stage[]): Map<string, Applicant[]> {
	const out = new Map(stages.map((s) => [s.id, [] as Applicant[]]));
	for (const a of applicants) {
		if (a.status !== 'active') continue;
		(out.get(a.stage) ?? out.get(stages[0]?.id ?? ''))?.push(a);
	}
	return out;
}

/** Current employees with no current unemployment insurance (ILOE) policy among `docs` (current and pending documents). */
export function withoutIloe<P extends { id?: string; end_date?: string | null }>(people: P[], docs: { employee_id: string; kind: string; status: string }[], today: string): P[] {
	return people.filter((p) => !(p.end_date && p.end_date < today) && !docs.some((d) => d.employee_id === p.id && d.kind === 'iloe' && d.status === 'current'));
}
