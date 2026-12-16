// Signed fetch wrapper for the Fiscenvo API (see docs/API.md, "Session security").
import { goto } from '$app/navigation';
import { fingerprint, sha256hex, signMessage, wirePath } from './device';

export class ApiError extends Error {
	status: number;
	error: string;
	fields: Record<string, string>;
	/** The whole error body, for errors that carry more (e.g. `summary` of `confirmation_required`). */
	data: Record<string, unknown>;
	constructor(status: number, error: string, message: string, fields: Record<string, string> = {}, data: Record<string, unknown> = {}) {
		super(message);
		this.status = status;
		this.error = error;
		this.fields = fields;
		this.data = data;
	}
}

const SESSION_ERRORS = new Set([
	'unauthenticated',
	'session_expired',
	'session_binding_mismatch',
	'bad_signature'
]);

let unauthorizedHook: (() => void) | null = null;
/** Called before redirecting to /login so app state can be cleared. */
export function onUnauthorized(fn: () => void) {
	unauthorizedHook = fn;
}

// Server clock offset learned from the `Date` header, so a device with a wrong clock can still sign
// requests inside the server's ±5 minute window.
let clockOffset = 0;

function learnClock(res: Response): boolean {
	const server = Date.parse(res.headers.get('date') ?? '');
	if (Number.isNaN(server)) return false;
	const offset = server - Date.now();
	const changed = Math.abs(offset - clockOffset) > 60_000;
	if (Math.abs(offset) > 30_000 || changed) clockOffset = offset;
	return changed;
}

async function request(method: string, path: string, body?: unknown, retried = false): Promise<Response> {
	path = wirePath(path, location.origin);
	const text = body === undefined ? '' : JSON.stringify(body);
	const ts = Math.round(Date.now() + clockOffset).toString();
	const headers: Record<string, string> = { 'X-Einv-Fp': await fingerprint() };
	if (body !== undefined) headers['Content-Type'] = 'application/json';
	const sig = await signMessage(`${ts}\n${method}\n${path}\n${await sha256hex(text)}`);
	if (sig) {
		headers['X-Einv-Ts'] = ts;
		headers['X-Einv-Sig'] = sig;
	}

	let res: Response;
	try {
		res = await fetch(path, {
			method,
			headers,
			body: body === undefined ? undefined : text,
			credentials: 'same-origin',
			cache: 'no-store'
		});
	} catch {
		throw new ApiError(0, 'network', 'Network error');
	}

	const clockChanged = learnClock(res);
	if (!res.ok) {
		let data: { error?: string; message?: string; fields?: Record<string, string>; [k: string]: unknown } = {};
		try {
			data = await res.json();
		} catch {
			/* non-JSON error (proxy, etc.) */
		}
		const err = new ApiError(res.status, data.error ?? 'http_' + res.status, data.message ?? res.statusText, data.fields, data);
		// A stale timestamp is rejected without revoking the session: retry once with the corrected clock.
		if (err.error === 'bad_signature' && clockChanged && !retried) return request(method, path, body, true);
		// A session without a second factor can only set one up.
		if (res.status === 403 && err.error === 'mfa_setup_required' && location.pathname !== '/mfa') {
			await goto('/mfa');
		}
		// An owner or admin asked for a new password: nothing else answers until it is changed.
		if (res.status === 403 && err.error === 'password_change_required' && location.pathname !== '/password') {
			await goto('/password');
		}
		if (res.status === 401 && SESSION_ERRORS.has(err.error)) {
			unauthorizedHook?.();
			const here = location.pathname;
			if (!['/login', '/register', '/recover', '/invite', '/forgot', '/reset'].includes(here)) {
				await goto(`/login?reason=${encodeURIComponent(err.error)}`);
			}
		}
		throw err;
	}
	return res;
}

export async function api<T = void>(method: string, path: string, body?: unknown): Promise<T> {
	const res = await request(method, path, body);
	if (res.status === 204) return undefined as T;
	const type = res.headers.get('content-type') ?? '';
	return (type.includes('json') ? await res.json() : undefined) as T;
}

export const get = <T>(path: string) => api<T>('GET', path);
export const post = <T = void>(path: string, body?: unknown) => api<T>('POST', path, body ?? {});
export const put = <T = void>(path: string, body: unknown) => api<T>('PUT', path, body);
export const del = <T = void>(path: string) => api<T>('DELETE', path);

/** Signed GET returning a Blob (images, XML). */
export async function getBlob(path: string): Promise<Blob> {
	return (await request('GET', path)).blob();
}

/** Signed POST returning a Blob (generated PDF/ZIP bundles). */
export async function postBlob(path: string, body: unknown): Promise<Blob> {
	return (await request('POST', path, body)).blob();
}

/** Signed POST returning a file and the name the server gave it (`Content-Disposition`). */
export async function postFile(path: string, body: unknown): Promise<{ blob: Blob; name: string | null }> {
	const res = await request('POST', path, body);
	const name = /filename="([^"]+)"/.exec(res.headers.get('content-disposition') ?? '')?.[1] ?? null;
	return { blob: await res.blob(), name };
}

const logoCache = new Map<string, string>();

/** Company logo as an object URL (img src cannot carry signature headers). */
export async function logoUrl(cid: string, refresh = false): Promise<string | null> {
	if (!refresh && logoCache.has(cid)) return logoCache.get(cid)!;
	try {
		const url = URL.createObjectURL(await getBlob(`/api/companies/${cid}/logo`));
		const old = logoCache.get(cid);
		if (old) URL.revokeObjectURL(old);
		logoCache.set(cid, url);
		return url;
	} catch {
		return null;
	}
}

export function forgetLogo(cid: string) {
	const old = logoCache.get(cid);
	if (old) URL.revokeObjectURL(old);
	logoCache.delete(cid);
}

export function downloadBlob(blob: Blob, filename: string) {
	const url = URL.createObjectURL(blob);
	const a = document.createElement('a');
	a.href = url;
	a.download = filename;
	a.click();
	setTimeout(() => URL.revokeObjectURL(url), 1000);
}
