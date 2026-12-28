// Files (docs/FILES.md): the company's document store, and the public link page (/f/:id). Pure helpers are unit
// tested in selfcheck.test.ts.
import { b64uDecode } from './sales.ts';
import type { Area } from './access.ts';

export type RecordLink = { kind: LinkKind; id: string; label: string };
export type LinkKind =
	| 'customer'
	| 'invoice'
	| 'sales_order'
	| 'delivery_note'
	| 'expense'
	| 'supplier'
	| 'supplier_check'
	| 'employee'
	| 'applicant'
	| 'project'
	| 'deal'
	| 'contract'
	| 'journal'
	| 'fixed_asset'
	| 'bank_transaction'
	| 'bank_facility'
	| 'purchase_order'
	| 'payroll_run'
	| 'payment_batch';
export const LINK_KINDS: LinkKind[] = [
	'customer',
	'invoice',
	'sales_order',
	'delivery_note',
	'expense',
	'supplier',
	'supplier_check',
	'employee',
	'applicant',
	'project',
	'deal',
	'contract',
	'journal',
	'fixed_asset',
	'bank_transaction',
	'bank_facility',
	'purchase_order',
	'payroll_run',
	'payment_batch'
];
/** The areas a link's records belong to and show (files::link_scope): seeing the link needs a view of each. */
export const LINK_AREAS: Record<LinkKind, Area[]> = {
	customer: ['sales'],
	invoice: ['sales'],
	sales_order: ['sales'],
	delivery_note: ['sales', 'inventory'],
	expense: ['purchases'],
	supplier: ['purchases'],
	supplier_check: ['purchases'],
	employee: ['people'],
	applicant: ['people'],
	project: ['projects'],
	deal: ['crm'],
	contract: ['crm'],
	// The evidence behind entries (docs/FILES.md "Links to records").
	journal: ['accounting'],
	fixed_asset: ['accounting'],
	bank_transaction: ['bank'],
	bank_facility: ['bank'],
	purchase_order: ['purchases'],
	payroll_run: ['payroll'],
	payment_batch: ['purchases', 'bank']
};
/** Whether a member sees files linked to this kind of record: Files and every area of the kind, where payroll,
 * People and attendance are for owners and admins only (their role's ceiling, not a restriction). */
export function seesLink(kind: LinkKind, level: (a: Area) => string, admin: boolean): boolean {
	const reach = (a: Area) => level(a) !== 'none' && (admin || !['people', 'payroll', 'attendance'].includes(a));
	return reach('files') && LINK_AREAS[kind].every(reach);
}

export type FileItem = {
	id: string;
	folder_id: string | null;
	folder: string;
	name: string;
	tags: string[];
	description: string | null;
	date: string | null;
	links: RecordLink[];
	archived: boolean;
	uploaded_by: string;
	mime: string;
	size: number;
	versions: number;
	version_id: string;
	keep_until: string | null;
	expires_on: string | null;
	can_write: boolean;
	created_at: string;
	updated_at: string;
	custom_fields?: Record<string, unknown>;
};
export type Version = { id: string; filename: string; uploaded_by: string; mime: string; size: number; created_at: string; signature: Evidence | null };
/** A signed version's evidence: the typed acceptance, or a UAE PASS signature (`uaepass::evidence`). */
export type Evidence = {
	/** The version it signs, and its file name. */
	version_id?: string;
	document?: string;
} & (
	| { method?: undefined; signer: string; email: string | null; typed_name: string; accepted_at: string; ip: string | null; user_agent: string | null; sha256: string }
	| {
			method: 'uaepass';
			environment: 'production' | 'staging';
			/** As the requester named them; `certificate_name` is the name on UAE PASS's certificate. */
			signer: string | null;
			certificate_name?: string | null;
			/** When the signer came back; `timestamp` is UAE PASS's signature timestamp. */
			signed_at: string;
			timestamp?: string | null;
			sha256: string;
			signed_sha256: string;
	  }
);
/** Who signed and when: the name the signer typed, or for UAE PASS the name on its certificate and its timestamp
 * (else the signer as the requester named them and when they came back). */
export const signedBy = (e: Evidence) =>
	e.method === 'uaepass' ? { name: e.certificate_name ?? e.signer ?? '—', at: e.timestamp ?? e.signed_at } : { name: e.typed_name, at: e.accepted_at };
export type FileDetail = FileItem & { history: Version[]; public_links: PublicLink[] };
export type Folder = {
	updated_at?: string;
	id: string;
	parent_id: string | null;
	name: string;
	path: string;
	area: Area | null;
	members: string[];
	retention_years: number | null;
	managed_archive: boolean;
	keep_years: number | null;
	can_write: boolean;
};
/** The least the tax archive keeps (`return_file::ARCHIVE_YEARS`): its folders take no shorter retention. */
export const ARCHIVE_YEARS = 7;
type Kept = Pick<Folder, 'parent_id' | 'managed_archive' | 'retention_years'> | null;
/** The years a folder's form offers ('' for none; in the archive, for the archive's own below its top folder). */
export const retentionPresets = (f: Kept): string[] =>
	['', '5', '7', '10', '15'].filter((v) => !f?.managed_archive || (v ? Number(v) >= ARCHIVE_YEARS : f.parent_id !== null));
/** The years a folder's form starts with: an archive folder set to fewer before the minimum keeps the minimum. */
export function folderRetention(f: Kept): string {
	if (!f?.retention_years) return '';
	return String(f.managed_archive ? Math.max(f.retention_years, ARCHIVE_YEARS) : f.retention_years);
}
export type PublicLink = {
	id: string;
	kind: 'share' | 'signature' | 'request';
	status: 'open' | 'received' | 'accepted' | 'signed';
	/** The key: only for members who may change its file or folder (`can_write`) and the member a request is for. */
	url: string | null;
	can_write: boolean;
	file_id: string | null;
	folder_id: string | null;
	file_name: string | null;
	recipient: string | null;
	email: string | null;
	title: string | null;
	due_date: string | null;
	expires_at: string | null;
	revoked: boolean;
	expired: boolean;
	uses: number;
	last_used_at: string | null;
	done_at: string | null;
	created_at: string;
	has_password: boolean;
	evidence: Evidence | null;
	requested_by: string;
	for_me: boolean;
};
export type Attachment = { source: 'expense' | 'inbox' | 'contract' | 'employee_document'; id: string; name: string; kind?: string; filename?: string | null; mime: string; date: string; content: string; record: string };

export const FILE_MAX = 5 * 1024 * 1024;
const EXT = ['pdf', 'png', 'jpg', 'jpeg', 'webp', 'docx', 'xlsx', 'pptx', 'csv', 'txt'];
/** Only the latest request for the document still on screen may replace the preview or report an error.
 * Reopening the same document also supersedes its earlier request. */
export function previewRequests() {
	let generation = 0;
	return (id: string) => {
		const request = ++generation;
		return (shown?: string) => request === generation && shown === id;
	};
}

/** For the file picker; the server checks the bytes. */
export const ACCEPT = EXT.map((e) => `.${e}`).join(',');

/** Why a file cannot be uploaded (`file_too_large`, `file_type`), or null. */
export function uploadProblem(name: string, size: number): 'file_too_large' | 'file_type' | null {
	const ext = name.includes('.') ? name.split('.').pop()!.toLowerCase() : '';
	if (!EXT.includes(ext)) return 'file_type';
	if (size > FILE_MAX) return 'file_too_large';
	return size === 0 ? 'file_type' : null;
}

export const previewable = (mime: string) => mime === 'application/pdf' || mime.startsWith('image/');

export const size = (n: number) => (n >= 1048576 ? `${(n / 1048576).toFixed(1)} MB` : `${Math.max(1, Math.round(n / 1024))} KB`);

/** The icon a file type gets in lists. */
export function kindOf(mime: string): 'pdf' | 'image' | 'doc' | 'sheet' | 'text' {
	if (mime === 'application/pdf') return 'pdf';
	if (mime.startsWith('image/')) return 'image';
	if (mime.includes('spreadsheet') || mime === 'text/csv') return 'sheet';
	if (mime.startsWith('text/')) return 'text';
	return 'doc';
}

/** Folders as an indented tree under `parent` (the order the server gives within a level: by path). */
export function tree(folders: Folder[], parent: string | null = null, depth = 0): (Folder & { depth: number })[] {
	return folders.filter((f) => f.parent_id === parent).flatMap((f) => [{ ...f, depth }, ...(depth < 12 ? tree(folders, f.id, depth + 1) : [])]);
}

/** A user folder can have the same name as a managed archive. */
export function folderOption(f: Folder & { depth: number }, managed: string) {
	const label = f.managed_archive ? `${f.name} (${managed})` : f.name;
	return { value: f.id, label: '\u00a0\u00a0'.repeat(f.depth) + label };
}

/** The folders from the top down to `id` (breadcrumbs). */
export function trail(folders: Folder[], id: string | null): Folder[] {
	const out: Folder[] = [];
	for (let cur = id, n = 0; cur && n < 12; n++) {
		const f = folders.find((x) => x.id === cur);
		if (!f) break;
		out.unshift(f);
		cur = f.parent_id;
	}
	return out;
}

/** Every tag in use, most used first. */
export function tagsOf(files: FileItem[]): string[] {
	const count = new Map<string, number>();
	for (const f of files) for (const t of f.tags) count.set(t, (count.get(t) ?? 0) + 1);
	return [...count.entries()].sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0])).map(([t]) => t);
}

/** "a, b,c" → tags (trimmed, de-duplicated without regard to case). */
export function parseTags(s: string): string[] {
	const out: string[] = [];
	for (const t of s.split(',').map((x) => x.trim()).filter(Boolean)) if (!out.some((x) => x.toLowerCase() === t.toLowerCase())) out.push(t);
	return out;
}

/** Where a link to a record opens in the app. */
export function recordHref(cid: string, l: Pick<RecordLink, 'kind' | 'id'>): string {
	const c = `/c/${cid}`;
	switch (l.kind) {
		case 'customer':
			return `${c}/customers/${l.id}`;
		case 'invoice':
			return `${c}/invoices/${l.id}`;
		case 'expense':
			return `${c}/expenses?open=${l.id}`;
		case 'sales_order':
			return `${c}/orders/${l.id}`;
		case 'delivery_note':
			return `${c}/deliveries/${l.id}`;
		case 'supplier':
			return `${c}/suppliers/${l.id}`;
		case 'supplier_check':
			return `${c}/suppliers`; // the check's page is its supplier's, which the link does not name
		case 'employee':
			return `${c}/people?open=${l.id}`;
		case 'applicant':
			return `${c}/recruitment?open=${l.id}`;
		case 'project':
			return `${c}/projects/${l.id}`;
		case 'deal':
			return `${c}/crm?deal=${l.id}`;
		case 'contract':
			return `${c}/crm?tab=contracts&contract=${l.id}`;
		case 'journal':
			return `${c}/accounting?tab=journal`;
		case 'fixed_asset':
			return `${c}/accounting?tab=assets`;
		case 'bank_transaction':
			return `${c}/bank?line=${l.id}`;
		case 'bank_facility':
			return `${c}/bank/facilities?open=${l.id}`;
		case 'purchase_order':
			return `${c}/purchase-orders/${l.id}`;
		case 'payroll_run':
			return `${c}/payroll`;
		case 'payment_batch':
			return `${c}/supplier-payments/${l.id}`;
	}
}

/** A public link's state for its badge. */
export function linkState(l: Pick<PublicLink, 'revoked' | 'expired' | 'status' | 'kind'>): 'revoked' | 'expired' | PublicLink['status'] {
	if (l.revoked) return 'revoked';
	if (l.status === 'open' && l.expired) return 'expired';
	return l.status;
}

export const readDataUrl = (blob: Blob) =>
	new Promise<string>((resolve, reject) => {
		const r = new FileReader();
		r.onload = () => resolve(String(r.result));
		r.onerror = () => reject(r.error);
		r.readAsDataURL(blob);
	});

// ---------------------------------------------------------------------------------------------------------------
// The public link page: AES-256-GCM with the key from the URL fragment (files/links.rs)
// ---------------------------------------------------------------------------------------------------------------

export type SentFile = { item: string; name: string; mime: string; size: number };
export type LinkPage =
	| { kind: 'share'; company: string; name: string; folder?: boolean; files: SentFile[]; created_at: string }
	| { kind: 'signature'; company: string; name: string; signer: string; message: string | null; sha256: string; files: SentFile[]; uaepass_url?: string }
	| { kind: 'request'; company: string; title: string; message: string | null; recipient: string; due_date: string | null; max_files: number };
export type OpenLink = { page: LinkPage; status: PublicLink['status']; expires_at: string | null; done_at: string | null; uploads: number };
export type Link = { id: string; key: Uint8Array<ArrayBuffer>; proof: string; password?: string };

export class LinkError extends Error {
	code: 'gone' | 'bad' | 'password' | 'wrong_password' | 'busy' | 'full' | 'signed';
	constructor(code: 'gone' | 'bad' | 'password' | 'wrong_password' | 'busy' | 'full' | 'signed') {
		super(code);
		this.code = code;
	}
}

const b64u = (b: ArrayBuffer | Uint8Array) => btoa(String.fromCharCode(...new Uint8Array(b))).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
/** Large buffers without spreading them into one call. */
function b64uBig(b: Uint8Array): string {
	let bin = '';
	for (let i = 0; i < b.length; i += 0x8000) bin += String.fromCharCode(...b.subarray(i, i + 0x8000));
	return btoa(bin).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

/** The link from its id and URL fragment; the proof is b64u(SHA-256("fiscenvo-files:" ‖ key)), as `proof` in links.rs. */
export async function link(id: string, fragment: string): Promise<Link> {
	let key: Uint8Array<ArrayBuffer>;
	try {
		key = b64uDecode(fragment);
	} catch {
		throw new LinkError('bad');
	}
	if (key.length !== 32) throw new LinkError('bad');
	const prefix = new TextEncoder().encode('fiscenvo-files:');
	const input = new Uint8Array(prefix.length + key.length);
	input.set(prefix);
	input.set(key, prefix.length);
	return { id, key, proof: b64u(await crypto.subtle.digest('SHA-256', input)) };
}

async function call(l: Link, path: string, body?: unknown): Promise<Response> {
	const headers: Record<string, string> = { 'X-Link-Proof': l.proof };
	if (l.password) headers['X-Link-Password'] = l.password;
	if (body) headers['Content-Type'] = 'application/json';
	const res = await fetch(`/api/file-links/${encodeURIComponent(l.id)}${path}`, {
		method: body ? 'POST' : 'GET',
		credentials: 'omit',
		headers,
		body: body ? JSON.stringify(body) : undefined
	});
	if (res.ok) return res;
	const err = (await res.json().catch(() => ({}))) as { error?: string };
	if (res.status === 410) throw new LinkError('gone');
	if (res.status === 404) throw new LinkError('bad');
	if (res.status === 429) throw new LinkError('busy');
	if (err.error === 'password_required') throw new LinkError('password');
	if (err.error === 'wrong_password') throw new LinkError('wrong_password');
	if (err.error === 'too_many_uploads') throw new LinkError('full');
	if (err.error === 'already_signed') throw new LinkError('signed');
	throw new Error(`HTTP ${res.status}`);
}

const aead = (aad: string, iv: Uint8Array<ArrayBuffer>) => ({ name: 'AES-GCM', iv, additionalData: new TextEncoder().encode(aad) });
const keyOf = (l: Link, use: KeyUsage) => crypto.subtle.importKey('raw', l.key, 'AES-GCM', false, [use]);

async function decrypt(l: Link, aad: string, body: { nonce: string; data: string }): Promise<ArrayBuffer> {
	try {
		return await crypto.subtle.decrypt(aead(aad, b64uDecode(body.nonce)), await keyOf(l, 'decrypt'), b64uDecode(body.data));
	} catch {
		throw new LinkError('bad');
	}
}

async function encrypt(l: Link, aad: string, plain: Uint8Array<ArrayBuffer>): Promise<{ nonce: string; data: string }> {
	const iv = crypto.getRandomValues(new Uint8Array(12));
	const data = new Uint8Array(await crypto.subtle.encrypt(aead(aad, iv), await keyOf(l, 'encrypt'), plain));
	return { nonce: b64u(iv), data: b64uBig(data) };
}

export async function openLink(l: Link): Promise<OpenLink> {
	const body = await (await call(l, '')).json();
	const page = JSON.parse(new TextDecoder().decode(await decrypt(l, `files-link:${l.id}`, body))) as LinkPage;
	return { page, status: body.status, expires_at: body.expires_at, done_at: body.done_at, uploads: body.uploads };
}

/** A file sent with the link, decrypted. */
export async function fileOf(l: Link, f: SentFile): Promise<Blob> {
	const body = await (await call(l, `/items/${encodeURIComponent(f.item)}`)).json();
	return new Blob([await decrypt(l, `files-link-item:${l.id}:${f.item}`, body)], { type: f.mime });
}

export async function sha256Hex(blob: Blob): Promise<string> {
	const d = new Uint8Array(await crypto.subtle.digest('SHA-256', await blob.arrayBuffer()));
	return [...d].map((b) => b.toString(16).padStart(2, '0')).join('');
}

/** The signer accepts: their typed name and the hash of what they read, encrypted with the link key. */
export async function accept(l: Link, typedName: string, sha256: string): Promise<string> {
	const plain = new TextEncoder().encode(JSON.stringify({ typed_name: typedName, accepted: true, sha256 }));
	const res = await call(l, '/accept', await encrypt(l, `files-link-answer:${l.id}`, plain));
	return ((await res.json()) as { done_at: string }).done_at;
}

/**
 * The signer is back from UAE PASS with `status` and `signer_process_id` in the address (files/links.rs
 * `public_uaepass`): `accepted` once UAE PASS says the signature finished, else UAE PASS's status.
 */
export async function uaepassBack(l: Link, status: string, processId: string): Promise<string> {
	const res = await call(l, '/uaepass', { status, signer_process_id: processId });
	return ((await res.json()) as { status: string }).status;
}

/** The link's key while the signer is at UAE PASS: the address UAE PASS sends them back to has no fragment. */
export const uaepassKey = (id: string) => `uaepass-link:${id}`;

/** One file for a request: `{"name": …}` and a newline, then the bytes, encrypted with the link key. */
export async function upload(l: Link, file: File): Promise<number> {
	const head = new TextEncoder().encode(JSON.stringify({ name: file.name }) + '\n');
	const bytes = new Uint8Array(await file.arrayBuffer());
	const plain = new Uint8Array(head.length + bytes.length);
	plain.set(head);
	plain.set(bytes, head.length);
	const res = await call(l, '/upload', await encrypt(l, `files-link-upload:${l.id}`, plain));
	return ((await res.json()) as { uploads: number }).uploads;
}
