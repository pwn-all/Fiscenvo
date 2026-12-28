// Signed fetch wrapper for the Fiscenvo API (see docs/API.md, "Session security").
import { goto } from '$app/navigation';
import { signedOut } from './dialog.svelte';
import { hasUnsaved, unanswered } from './unsaved';
import { fingerprint, sha256hex, signMessage, wirePath } from './device';

export class ApiError extends Error {
	status: number;
	error: string;
	fields: Record<string, string>;
	/** The whole error body, for errors that carry more (e.g. `summary` of `confirmation_required`); `asked`: the session is
	 * lost and the page stays, someone is asked to sign in over it. */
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

/** The server took the write but cannot say (yet) what came of it: like a lost answer, status 0. */
const OPEN = new Set(['request_running', 'request_interrupted', 'request_done']);

/** Refusals that do not judge the request: someone else is at work, or the person has something else to do first. */
const UNHEARD = new Set(['busy', 'request_running', 'mfa_setup_required', 'password_change_required']);

let unauthorizedHook: ((reason: string, background: boolean) => boolean) | null = null;
/** Called when the session is lost: true when the page stays (someone signs in over it), else the app's state is cleared
 * before the way to /login. */
export function onUnauthorized(fn: (reason: string, background: boolean) => boolean) {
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

/**
 * Signs and sends a request; `read` takes the answer out of a 2xx response. An answer that never came, was cut off or
 * is someone else's page (a gateway's, a guest network's) is the error `network`, status 0. The server does a write sent
 * again with the same key once (docs/API.md "Repeating a request safely"), so an unanswered write keeps its key.
 */
async function request<T>(method: string, path: string, body: string | undefined, read: (res: Response) => Promise<T>, background = false, retried = false): Promise<T> {
	if (background && signedOut.reason) throw new ApiError(401, signedOut.reason, '', {}, { asked: true }); // waits for the sign-in
	path = wirePath(path, location.origin);
	const text = body ?? '';
	const ts = Math.round(Date.now() + clockOffset).toString();
	const headers: Record<string, string> = { 'X-Einv-Fp': await fingerprint() };
	if (body !== undefined) headers['Content-Type'] = 'application/json';
	const hash = await sha256hex(text);
	const write = `${method} ${path} ${hash}`;
	if (method !== 'GET') {
		headers['Idempotency-Key'] = unanswered.get(write) ?? crypto.randomUUID();
		unanswered.set(write, headers['Idempotency-Key']);
	}
	const lost = () => new ApiError(0, 'network', 'Network error', {}, method !== 'GET' && !path.startsWith('/api/auth/') ? { lost: true } : {});
	const sig = await signMessage(`${ts}\n${method}\n${path}\n${hash}`);
	if (sig) {
		headers['X-Einv-Ts'] = ts;
		headers['X-Einv-Sig'] = sig;
	}

	let res: Response;
	try {
		res = await fetch(path, {
			method,
			headers,
			body,
			credentials: 'same-origin',
			cache: 'no-store'
		});
	} catch {
		throw lost();
	}

	const clockChanged = learnClock(res);
	if (!res.ok) {
		let data: { error?: string; message?: string; fields?: Record<string, string>; [k: string]: unknown } = {};
		try {
			data = (await res.json()) ?? {};
		} catch {
			/* non-JSON error (proxy, etc.) */
		}
		// A gateway gave up waiting: the server may have done it.
		if (!data.error && method !== 'GET' && res.status >= 500) throw lost();
		// The browser had sent this very request before, its connection closed without an answer.
		if (data.error === 'request_repeated') {
			if (retried) throw lost();
			return request(method, path, body, read, background, true);
		}
		// Only a clear refusal of the request itself ends its key. Anything else (a gateway's page, a server that failed or is
		// busy, a lost session) may come before the server looked whether an earlier attempt is done.
		if (data.error && res.status < 500 && ![401, 408, 429].includes(res.status) && !UNHEARD.has(data.error)) unanswered.delete(write);
		const err = new ApiError(OPEN.has(data.error ?? '') ? 0 : res.status, data.error ?? 'http_' + res.status, data.message ?? res.statusText, data.fields, data);
		// A stale timestamp is rejected without revoking the session: retry once with the corrected clock.
		if (err.error === 'bad_signature' && clockChanged && !retried) return request(method, path, body, read, background, true);
		// Neither a background request nor one with unsaved work leaves the page: the error says what to do first.
		const stay = background || hasUnsaved();
		// A session without a second factor can only set one up.
		if (res.status === 403 && err.error === 'mfa_setup_required' && location.pathname !== '/mfa' && !stay) {
			await goto('/mfa');
		}
		// An owner or admin asked for a new password: nothing else answers until it is changed.
		if (res.status === 403 && err.error === 'password_change_required' && location.pathname !== '/password' && !stay) {
			await goto('/password');
		}
		if (res.status === 401 && SESSION_ERRORS.has(err.error) && path !== '/api/auth/logout') {
			if (unauthorizedHook?.(err.error, background)) {
				if (!path.startsWith('/api/auth/')) err.data = { ...err.data, asked: true }; // the dialog shows its own errors
				throw err;
			}
			const here = location.pathname;
			if (!['/login', '/register', '/recover', '/invite', '/forgot', '/reset'].includes(here)) {
				sessionStorage.setItem('return_to', here + location.search + location.hash); // auth.ts `afterAuth`
				await goto(`/login?reason=${encodeURIComponent(err.error)}`);
			}
		}
		throw err;
	}
	let answer: T;
	try {
		answer = await read(res);
	} catch {
		throw lost();
	}
	unanswered.delete(write);
	return answer;
}

const type = (res: Response) => res.headers.get('content-type') ?? '';
async function json(res: Response) {
	if (res.status === 204) return undefined;
	if (!type(res).includes('json')) throw new TypeError('not JSON');
	return res.json();
}
async function file(res: Response) {
	// An HTML file of the company comes as an attachment or with its name; a gateway's page has neither.
	if (type(res).includes('html') && !res.headers.has('content-disposition')) throw new TypeError('not a file');
	return res.blob();
}

// A double click sends a write once: the same request while the first is on its way shares its answer.
const writing = new Map<string, Promise<unknown>>();

export function api<T = void>(method: string, path: string, body?: unknown, background = false): Promise<T> {
	const text = body === undefined ? undefined : JSON.stringify(body);
	const key = `${method} ${path} ${text}`;
	const same = writing.get(key);
	if (same) return same as Promise<T>;
	const answer: Promise<T> = request(method, path, text, json, background);
	if (method === 'GET') return answer;
	writing.set(key, answer);
	const done = () => void writing.delete(key);
	answer.then(done, done);
	return answer;
}

export const get = <T>(path: string) => api<T>('GET', path);
/** A GET nobody asked for (a timer): it never leaves the page, whatever it answers. */
export const poll = <T>(path: string) => api<T>('GET', path, undefined, true);
export const post = <T = void>(path: string, body?: unknown) => api<T>('POST', path, body ?? {});
export const put = <T = void>(path: string, body: unknown) => api<T>('PUT', path, body);
export const del = <T = void>(path: string) => api<T>('DELETE', path);
/** The query of a deletion that names the version the person saw: a change someone made since is not deleted unseen (`409`). */
export const seen = (r: { updated_at?: string } | null | undefined) => (r?.updated_at ? `?updated_at=${encodeURIComponent(r.updated_at)}` : '');

/** Signed GET returning a Blob (images, XML). */
export function getBlob(path: string): Promise<Blob> {
	return request('GET', path, undefined, file);
}

/** Signed POST returning a Blob (generated PDF/ZIP bundles). */
export function postBlob(path: string, body: unknown): Promise<Blob> {
	return request('POST', path, JSON.stringify(body), file);
}

/** Signed POST returning a file and the name the server gave it (`Content-Disposition`). */
export function postFile(path: string, body: unknown): Promise<{ blob: Blob; name: string | null }> {
	return request('POST', path, JSON.stringify(body), async (res) => {
		const name = /filename="([^"]+)"/.exec(res.headers.get('content-disposition') ?? '')?.[1] ?? null;
		return { blob: await file(res), name };
	});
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
