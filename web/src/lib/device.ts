// Device binding: a non-extractable ECDSA P-256 key signs every API request, so a stolen
// session cookie cannot be replayed from another machine. The private key never leaves
// WebCrypto; IndexedDB stores the opaque CryptoKeyPair handle.

const DB_NAME = 'einv';
const STORE = 'keys';
const KEY_ID = 'device';

let memory: CryptoKeyPair | null = null; // when IndexedDB is unavailable (private mode)

function withStore<T>(mode: IDBTransactionMode, fn: (s: IDBObjectStore) => IDBRequest): Promise<T> {
	return new Promise((resolve, reject) => {
		const open = indexedDB.open(DB_NAME, 1);
		open.onupgradeneeded = () => open.result.createObjectStore(STORE);
		open.onerror = () => reject(open.error);
		open.onsuccess = () => {
			const db = open.result;
			const req = fn(db.transaction(STORE, mode).objectStore(STORE));
			req.onsuccess = () => resolve(req.result as T);
			req.onerror = () => reject(req.error);
			req.transaction!.oncomplete = () => db.close();
		};
	});
}

/** The key kept last: another tab may have signed in since, and a signature with the old key ends the new session. */
async function loadKey(): Promise<CryptoKeyPair | null> {
	try {
		return (await withStore<CryptoKeyPair | undefined>('readonly', (s) => s.get(KEY_ID))) ?? memory;
	} catch {
		return memory;
	}
}

export function b64url(buf: ArrayBuffer | Uint8Array): string {
	const bytes = buf instanceof Uint8Array ? buf : new Uint8Array(buf);
	let s = '';
	for (const b of bytes) s += String.fromCharCode(b);
	return btoa(s).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

const hex = (buf: ArrayBuffer) => [...new Uint8Array(buf)].map((b) => b.toString(16).padStart(2, '0')).join('');

export async function sha256hex(text: string): Promise<string> {
	return hex(await crypto.subtle.digest('SHA-256', new TextEncoder().encode(text)));
}

/** Create a fresh device key (on every login): the public key for the server, and `keep` to store it once the server took
 * it, so a refused sign-in never replaces the key of a session another tab still uses. */
export async function newDeviceKey(): Promise<{ device_key: string; keep: () => Promise<void> }> {
	const pair = await crypto.subtle.generateKey({ name: 'ECDSA', namedCurve: 'P-256' }, false, ['sign', 'verify']);
	const keep = async () => {
		memory = pair;
		try {
			await withStore('readwrite', (s) => s.put(pair, KEY_ID));
		} catch {
			// keep the in-memory key; the session ends on reload, which is the safe failure
		}
	};
	return { device_key: b64url(await crypto.subtle.exportKey('raw', pair.publicKey)), keep };
}

/** Whether this browser still holds a device key (none after signing out). */
export async function hasDeviceKey(): Promise<boolean> {
	return (await loadKey()) !== null;
}

export async function clearDeviceKey(): Promise<void> {
	memory = null;
	try {
		await withStore('readwrite', (s) => s.delete(KEY_ID));
	} catch {
		/* nothing stored */
	}
}

/** Base64url raw r||s signature, or null when this browser holds no device key. */
export async function signMessage(message: string): Promise<string | null> {
	const pair = await loadKey();
	if (!pair) return null;
	const sig = await crypto.subtle.sign(
		{ name: 'ECDSA', hash: 'SHA-256' },
		pair.privateKey,
		new TextEncoder().encode(message)
	);
	return b64url(sig);
}

let fp: Promise<string> | null = null;

/** SHA-256 over traits that stay stable for a browser install (no screen size or zoom). */
export function fingerprint(): Promise<string> {
	fp ??= sha256hex(
		JSON.stringify([
			navigator.userAgent,
			[...(navigator.languages ?? [navigator.language])].join(','),
			Intl.DateTimeFormat().resolvedOptions().timeZone,
			navigator.hardwareConcurrency ?? 0,
			navigator.platform ?? '',
			screen.colorDepth
		])
	);
	return fp;
}

/** The path and query as the request line carries them, which is what the server checks the signature against:
 * `fetch` percent-encodes characters such as `'` that `encodeURIComponent` leaves in a query (`D'Souza`). */
export function wirePath(path: string, origin: string): string {
	const url = new URL(path, origin);
	return url.pathname + url.search;
}
