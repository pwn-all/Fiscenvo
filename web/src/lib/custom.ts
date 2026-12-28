// Custom fields and automation rules (docs/CUSTOMIZATION.md): the shapes the API uses, a per-company cache
// of the field definitions for forms, lists and detail views, and the pickers' choices.
// The API client is loaded when first needed, so the pure helpers below also run in the node self-checks.
const get = async <T>(path: string): Promise<T> => (await import('./api.ts')).get<T>(path);

export const RECORDS = ['customer', 'item', 'sales', 'delivery', 'purchase', 'supplier', 'project', 'deal', 'employee', 'file'] as const;
/** Record types whose fields can be printed (sales documents and delivery notes with their facts, items under the line). */
export const PRINTED: RecordType[] = ['sales', 'delivery', 'item'];
export type RecordType = (typeof RECORDS)[number];
export const TYPES = ['text', 'number', 'date', 'yes_no', 'choice', 'multi_choice', 'link', 'email', 'url'] as const;
export type FieldType = (typeof TYPES)[number];
export const LINKS = ['customer', 'item', 'invoice', 'quote', 'expense', 'purchase_order', 'project', 'deal', 'employee', 'member'] as const;
export type LinkTarget = (typeof LINKS)[number];

export type FieldDef = {
	key: string;
	record: RecordType;
	label: string;
	label_ar?: string | null;
	type: FieldType;
	options: string[];
	link?: LinkTarget | null;
	required: boolean;
	default?: unknown;
	help?: string | null;
	help_ar?: string | null;
	print: boolean;
	list: boolean;
};
export type Values = Record<string, unknown>;

export type FieldSettings = { fields: FieldDef[]; updated_at: string | null };
const cache = new Map<string, Promise<FieldSettings>>();

/** The company's field definitions. Settings starts each edit with a fresh version. */
export function loadDefinitions(cid: string, fresh = false): Promise<FieldSettings> {
	if (fresh || !cache.has(cid)) {
		const p = get<FieldSettings>(`/api/companies/${cid}/custom-fields`);
		p.catch(() => {
			if (cache.get(cid) === p) cache.delete(cid);
		});
		cache.set(cid, p);
	}
	return cache.get(cid)!;
}

export async function saveDefinitions(cid: string, settings: FieldSettings): Promise<FieldSettings> {
	const { put } = await import('./api.ts');
	const saved = await put<FieldSettings>(`/api/companies/${cid}/custom-fields`, settings);
	cache.set(cid, Promise.resolve(saved));
	return saved;
}

export async function loadFields(cid: string, fresh = false): Promise<FieldDef[]> {
	return (await loadDefinitions(cid, fresh)).fields;
}

export const fieldsOf = (defs: FieldDef[], record: RecordType | null) => defs.filter((f) => f.record === record);

/** The label in the interface language (Arabic when given). */
export const labelOf = (f: FieldDef, locale: string) => (locale === 'ar' && f.label_ar ? f.label_ar : f.label);
export const helpOf = (f: FieldDef, locale: string) => (locale === 'ar' && f.help_ar ? f.help_ar : f.help) || undefined;

/** Only the values of fields that exist (a deleted field's value is dropped on save). */
export function pruneValues(defs: FieldDef[], record: RecordType, values: Values | undefined): Values {
	const keys = new Set(fieldsOf(defs, record).map((f) => f.key));
	return Object.fromEntries(Object.entries(values ?? {}).filter(([k, v]) => keys.has(k) && v !== '' && v !== null && v !== undefined && !(Array.isArray(v) && !v.length)));
}

/** A value as text; yes/no and links through the caller's words and names. */
export function display(f: FieldDef, v: unknown, yesNo: (b: boolean) => string, names?: Record<string, string>): string {
	if (v === null || v === undefined || v === '') return '';
	if (f.type === 'yes_no') return yesNo(v === true);
	if (Array.isArray(v)) return v.join(', ');
	if (f.type === 'link') return names?.[String(v)] ?? String(v).slice(0, 8);
	return String(v);
}

/** Records a link field (or a rule's test) can point to: their id and a name, from the record lists the app already has. */
export async function linkOptions(cid: string, target: LinkTarget | ObjectKey): Promise<{ value: string; label: string }[]> {
	const base = `/api/companies/${cid}`;
	type Row = Record<string, unknown>;
	const rows = async (path: string, key?: string) => {
		const d = await get<unknown>(`${base}/${path}`);
		return ((key ? (d as Record<string, unknown>)[key] : d) as Row[]) ?? [];
	};
	const name = (r: Row, ...keys: string[]) => keys.map((k) => r[k]).find((x) => typeof x === 'string' && x) as string | undefined;
	const map = (list: Row[], ...keys: string[]) => list.map((r) => ({ value: String(r.id ?? r.user_id), label: name(r, ...keys) ?? String(r.id).slice(0, 8) }));
	switch (target) {
		case 'customer':
			return map(await rows('customers'), 'name');
		case 'item':
			return map(await rows('items'), 'name');
		case 'invoice':
			return map(await rows('invoices'), 'number', 'customer_name');
		case 'quote':
			return map(await rows('quotes'), 'number');
		case 'expense':
			return map(await rows('expenses'), 'supplier_name', 'description');
		case 'purchase_order':
			return map(await rows('purchase-orders'), 'number');
		case 'project':
			return map(await rows('projects', 'projects'), 'name');
		case 'deal':
			return map(await rows('crm/deals'), 'title');
		case 'employee':
			return map(await rows('employees'), 'name');
		case 'member':
			return map(await rows('members', 'members'), 'name');
		case 'sales_order':
			return map(await rows('sales-orders'), 'number');
		case 'delivery_note':
			return map(await rows('delivery-notes'), 'number');
		case 'supplier':
			return map((await rows('suppliers')).filter((r) => r.id), 'name');
		case 'file':
			return map(await rows('files?all=true'), 'name');
		case 'person':
			return map(await rows('people'), 'name');
		case 'leave':
			return map(await rows('attendance/leave', 'requests'), 'employee_name', 'name', 'kind');
		case 'timesheet':
			return (await rows('attendance/timesheets/approved', 'timesheets')).map((r) => ({ value: String(r.id), label: `${r.name ?? ''} · ${r.month}` }));
		case 'applicant':
			return map(await rows('recruitment/applicants'), 'name');
		case 'payment_batch':
			return map(await rows('payment-batches', 'batches'), 'number');
		default:
			return [];
	}
}

/** Names of the records the link fields among `fields` point to, by id (for lists and detail views). */
export async function linkNames(cid: string, fields: FieldDef[]): Promise<Record<string, string>> {
	const names: Record<string, string> = {};
	const targets = [...new Set(fields.filter((f) => f.type === 'link' && f.link).map((f) => f.link!))];
	for (const target of targets) for (const o of await linkOptions(cid, target).catch(() => [])) names[o.value] = o.label;
	return names;
}

// --- Automation rules -------------------------------------------------------------------------------------

export const OBJECTS = [
	'customer', 'item', 'invoice', 'quote', 'sales_order', 'delivery_note', 'expense', 'purchase_order', 'supplier', 'payment_batch',
	'project', 'deal', 'employee', 'person', 'leave', 'timesheet', 'applicant', 'file'
] as const;
export type ObjectKey = (typeof OBJECTS)[number];
/** The record type whose custom fields an object has (`null`: only rules know it, no custom fields). */
export const RECORD_OF: Record<ObjectKey, RecordType | null> = {
	customer: 'customer',
	item: 'item',
	invoice: 'sales',
	quote: 'sales',
	sales_order: 'sales',
	delivery_note: 'delivery',
	expense: 'purchase',
	purchase_order: 'purchase',
	supplier: 'supplier',
	payment_batch: null,
	project: 'project',
	deal: 'deal',
	employee: 'employee',
	person: 'employee',
	leave: null,
	timesheet: null,
	applicant: null,
	file: 'file'
};
/** Events per object, as the server offers them (rules.rs `EVENTS`). */
export const EVENTS: Record<ObjectKey, string[]> = {
	customer: ['created', 'updated', 'field_changed', 'credit_exceeded', 'daily', 'weekly'],
	item: ['created', 'updated', 'field_changed', 'below_reorder', 'batch_expiring', 'daily', 'weekly'],
	invoice: ['created', 'updated', 'field_changed', 'issued', 'paid', 'overdue', 'daily', 'weekly'],
	quote: ['created', 'updated', 'field_changed', 'accepted', 'converted', 'daily', 'weekly'],
	sales_order: ['created', 'updated', 'field_changed', 'confirmed', 'daily', 'weekly'],
	delivery_note: ['created', 'updated', 'field_changed', 'delivered', 'invoice_due', 'daily', 'weekly'],
	expense: ['created', 'updated', 'field_changed', 'submitted', 'approved', 'daily', 'weekly'],
	purchase_order: ['created', 'updated', 'field_changed', 'sent', 'acknowledged', 'daily', 'weekly'],
	supplier: ['created', 'updated', 'field_changed', 'daily', 'weekly'],
	payment_batch: ['approved', 'sent'],
	project: ['created', 'updated', 'field_changed', 'daily', 'weekly'],
	deal: ['created', 'updated', 'field_changed', 'stage_changed', 'daily', 'weekly'],
	employee: ['created', 'updated', 'field_changed', 'daily', 'weekly'],
	person: ['created', 'updated', 'field_changed', 'document_expiring', 'daily', 'weekly'],
	leave: ['requested', 'approved'],
	timesheet: ['approved'],
	applicant: ['stage_changed'],
	file: ['created', 'updated', 'field_changed', 'request_fulfilled', 'daily', 'weekly']
};
/** Events that take `days`: past the due date (overdue, 1–365), before the VAT invoice deadline (invoice_due, 0–14). */
export const DAYS: Record<string, [number, number]> = { overdue: [1, 365], invoice_due: [0, 14] };
/** Built-in fields offered for conditions (any custom field is offered too, as `cf.<key>`). */
export const RULE_FIELDS: Record<ObjectKey, string[]> = {
	customer: ['name', 'kind', 'email', 'address.emirate', 'address.country'],
	item: ['name', 'sku', 'category', 'price', 'item_type', 'track_stock'],
	invoice: ['kind', 'status', 'payment_status', 'currency', 'totals.tax_inclusive', 'totals.due', 'days_overdue'],
	quote: ['status', 'currency', 'totals.tax_inclusive'],
	sales_order: ['status', 'currency', 'totals.tax_inclusive', 'delivered', 'invoiced'],
	delivery_note: ['status', 'days_to_deadline', 'invoiced'],
	expense: ['category', 'supplier_name', 'currency', 'totals.total_aed', 'approval'],
	purchase_order: ['status', 'supplier.name', 'currency'],
	supplier: ['name', 'country', 'email'],
	payment_batch: ['status', 'number'],
	project: ['name', 'status', 'billing', 'currency'],
	deal: ['title', 'stage', 'value', 'currency'],
	employee: ['name', 'designation', 'nationality'],
	person: ['name', 'department', 'designation', 'contract_type'],
	leave: ['status', 'kind', 'employee_name'],
	timesheet: ['month', 'employee_name'],
	applicant: ['status', 'stage'],
	file: ['name', 'tags']
};
export const OPS = ['eq', 'ne', 'contains', 'gt', 'lt', 'empty', 'not_empty'] as const;
export const ACTIONS = ['notify', 'email', 'task', 'set_field', 'add_tag', 'assign_owner', 'webhook'] as const;
export const WITH_CUSTOMER: ObjectKey[] = ['customer', 'invoice', 'quote', 'sales_order', 'delivery_note', 'project', 'deal'];

export type Cond = { field: string; op: (typeof OPS)[number]; value?: string | null };
export type Action = {
	kind: (typeof ACTIONS)[number];
	to?: 'customer' | 'members' | null;
	members: string[];
	subject?: string | null;
	text?: string | null;
	field?: string | null;
	value?: unknown;
	member?: string | null;
	days?: number | null;
	endpoint?: string | null;
};
export type RuleDef = {
	name: string;
	active: boolean;
	object: ObjectKey;
	event: string;
	field?: string | null;
	days?: number | null;
	weekday?: number | null;
	conditions: Cond[];
	actions: Action[];
};
export type Run = { id: string; rule_id: string; record_id: string | null; trigger: string; status: 'ok' | 'failed' | 'skipped'; error: string | null; actions: number; at: string };
export type Rule = RuleDef & { id: string; updated_at?: string; saved_by: string | null; saved_by_name: string | null; next_run: string | null; runs?: Run[] };
export type TestResult = {
	matched: boolean;
	trigger: boolean;
	conditions: { field: string; op: string; value: unknown; actual: unknown; ok: boolean }[];
	actions: { kind: string; recipients: number; subject: string | null; text: string | null; field: string | null; value: unknown }[];
};

export const emptyRule = (): RuleDef => ({ name: '', active: true, object: 'invoice', event: 'issued', conditions: [], actions: [{ kind: 'notify', members: [], text: '' }] });

/** Where a record of an object opens in the app. */
export function recordHref(cid: string, object: string, id: string | null): string | null {
	if (!id) return null;
	const paths: Record<string, string> = {
		customer: `customers/${id}`,
		invoice: `invoices/${id}`,
		quote: `quotes/${id}`,
		purchase_order: `purchase-orders/${id}`,
		project: `projects/${id}`,
		expense: `expenses?open=${id}`,
		deal: `crm?deal=${id}`,
		item: `items?open=${id}`,
		employee: 'payroll',
		sales_order: `orders/${id}`,
		delivery_note: `deliveries/${id}`,
		supplier: `suppliers/${id}`,
		payment_batch: 'supplier-payments',
		person: `people?open=${id}`,
		leave: 'time?tab=team',
		timesheet: 'time?tab=sheets',
		applicant: 'recruitment',
		file: `files?file=${id}`
	};
	return paths[object] ? `/c/${cid}/${paths[object]}` : null;
}

// --- Lists -------------------------------------------------------------------------------------------------

/** Fields shown as list columns; choices and yes/no among them also filter the list. */
/** The records whose list has a column for a field marked so. */
export const LISTED: readonly string[] = ['customer', 'sales'];
export const listFields = (defs: FieldDef[], record: RecordType | null) => fieldsOf(defs, record).filter((f) => f.list);
export const filterable = (f: FieldDef) => f.type === 'choice' || f.type === 'multi_choice' || f.type === 'yes_no';

/** Whether a record's values meet the custom filters of the fields its list shows (`fields`): a filter of a field that is not
 * there filters nothing. `yes`/`no` for yes/no fields; empty: any. */
export function passes(values: Values | undefined, filter: Record<string, string>, fields: FieldDef[]): boolean {
	return fields.filter(filterable).every((f) => {
		const want = filter[f.key];
		if (!want) return true;
		const v = values?.[f.key];
		if (f.type === 'yes_no') return (v === true) === (want === 'yes');
		return Array.isArray(v) ? v.includes(want) : v === want;
	});
}

/** Spreadsheet columns that fill custom fields on import: `cf_<key>` (as the exports write them) or the
 * field's label in either language. */
export function customColumns(headers: string[], defs: FieldDef[], record: RecordType): { index: number; key: string; type: FieldType }[] {
	const norm = (s: string | null | undefined) => (s ?? '').trim().toLowerCase();
	const out: { index: number; key: string; type: FieldType }[] = [];
	for (const f of fieldsOf(defs, record)) {
		const index = headers.findIndex((h) => norm(h) === `cf_${f.key}` || norm(h) === norm(f.label) || (!!f.label_ar && norm(h) === norm(f.label_ar)));
		if (index >= 0) out.push({ index, key: f.key, type: f.type });
	}
	return out;
}
