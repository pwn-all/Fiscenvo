// People (HR) and recruitment (docs/PEOPLE.md): API types and pure helpers (unit-tested in selfcheck.test.ts).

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
	personal: Contact;
	checklist: Task[];
	assets: Asset[];
	payroll_ready?: boolean;
	documents?: Doc[];
	manager_name?: string | null;
	/** The employee's custom fields (the same as Payroll's). */
	custom_fields?: Record<string, unknown>;
};
export type OrgNode = { id: string; name: string; designation: string | null; department: string | null; reports: OrgNode[] };
export type Stage = { id: string; name: string };
export type PeopleSettings = { reminder_days: number[]; retention_days: number; stages: Stage[] };
export type Job = { id?: string; title: string; department?: string | null; location?: string | null; contract_type?: string | null; description?: string | null; status: 'draft' | 'open' | 'closed' };
export type Note = { at: string; by: string; text: string };
export type Interview = { at: string; minutes: number; location: string | null; interviewers: string[]; by: string };
export type Offer = { start_date?: string | null; salary?: string | null; note?: string | null };
export type Applicant = {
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

export const KINDS = ['passport', 'residence_visa', 'emirates_id', 'work_permit', 'health_insurance', 'driving_licence', 'other'] as const;
export const CONTRACT_TYPES = ['full_time', 'part_time', 'temporary', 'flexible', 'remote', 'job_sharing'] as const;
export const ASSET_KINDS = ['laptop', 'phone', 'car', 'sim', 'access_card', 'other'] as const;

export const blankPerson = (today: string): Person => ({ name: '', nationality: '', joining_date: today, personal: {}, checklist: [], assets: [], custom_fields: {} });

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
