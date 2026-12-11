// Offline sales at the till (docs/POS.md, "Offline sales"). While the network is down the till keeps selling to
// walk-in customers for cash or a manually recorded card: each sale takes the register's next receipt number,
// is printed at once and waits in IndexedDB until it can be sent, in order, to `POST /pos/sales` (`offline`).
//
// At rest everything here (the queue, the sync log and the till's copy of the catalogue and session) is
// AES-256-GCM ciphertext under a key made for the register session in WebCrypto as non-extractable: scripts can
// use it but never read it, and it is dropped with the session, which shreds whatever is left. Like the device key
// (device.ts), the browser keeps that key in this profile: encryption keeps business data out of plain IndexedDB
// dumps, backups and other origins, not away from malware running as the user or a script injected into the app.
// The server repeats every check when a sale arrives.

export type Store = {
	get<T>(store: string, key: string): Promise<T | undefined>;
	put(store: string, key: string, value: unknown): Promise<void>;
	/** Stores a new record: rejects when the key is taken, never replaces one. */
	add(store: string, key: string, value: unknown): Promise<void>;
	/** Reads, changes and writes one record in one transaction (tabs of one browser never interleave). */
	update<T>(store: string, key: string, change: (old: T | undefined) => T): Promise<T>;
	del(store: string, key: string): Promise<void>;
	keys(store: string): Promise<string[]>;
};

const STORES = ['meta', 'cache', 'queue', 'log'];

/** The browser's IndexedDB (database `fiscenvo-pos`). */
export function idbStore(): Store {
	const open = () =>
		new Promise<IDBDatabase>((resolve, reject) => {
			const req = indexedDB.open('fiscenvo-pos', 1);
			req.onupgradeneeded = () => STORES.forEach((s) => req.result.createObjectStore(s));
			req.onerror = () => reject(req.error);
			req.onsuccess = () => resolve(req.result);
		});
	const run = <T>(store: string, mode: IDBTransactionMode, fn: (s: IDBObjectStore) => IDBRequest) =>
		open().then(
			(db) =>
				new Promise<T>((resolve, reject) => {
					const req = fn(db.transaction(store, mode).objectStore(store));
					req.onsuccess = () => resolve(req.result as T);
					req.onerror = () => reject(req.error);
					req.transaction!.oncomplete = () => db.close();
				})
		);
	return {
		get: (store, key) => run(store, 'readonly', (s) => s.get(key)),
		put: (store, key, value) => run<IDBValidKey>(store, 'readwrite', (s) => s.put(value, key)).then(() => {}),
		add: (store, key, value) => run<IDBValidKey>(store, 'readwrite', (s) => s.add(value, key)).then(() => {}),
		update: <T>(store: string, key: string, change: (old: T | undefined) => T) =>
			open().then(
				(db) =>
					new Promise<T>((resolve, reject) => {
						const tx = db.transaction(store, 'readwrite');
						const s = tx.objectStore(store);
						let value: T;
						const read = s.get(key);
						read.onsuccess = () => s.put((value = change(read.result as T | undefined)), key);
						tx.oncomplete = () => (db.close(), resolve(value));
						tx.onerror = tx.onabort = () => (db.close(), reject(tx.error));
					})
			),
		del: (store, key) => run(store, 'readwrite', (s) => s.delete(key)),
		keys: (store) => run<IDBValidKey[]>(store, 'readonly', (s) => s.getAllKeys()).then((k) => k.map(String))
	};
}

/** A store in memory (self-checks, and browsers without IndexedDB, where nothing survives a reload). */
export function memoryStore(): Store {
	const data = new Map<string, unknown>();
	const k = (s: string, key: string) => `${s}\u0000${key}`;
	return {
		get: async <T>(s: string, key: string) => data.get(k(s, key)) as T | undefined,
		put: async (s, key, value) => void data.set(k(s, key), value),
		add: async (s, key, value) => {
			if (data.has(k(s, key))) throw new DOMException('Key already exists', 'ConstraintError');
			data.set(k(s, key), value);
		},
		update: async <T>(s: string, key: string, change: (old: T | undefined) => T) => {
			const value = change(data.get(k(s, key)) as T | undefined);
			data.set(k(s, key), value);
			return value;
		},
		del: async (s, key) => void data.delete(k(s, key)),
		keys: async (s) => [...data.keys()].filter((x) => x.startsWith(`${s}\u0000`)).map((x) => x.slice(s.length + 1))
	};
}

/** This till's own id, kept on the device; a register session takes sales from the device that opened it only. */
export async function deviceId(store: Store): Promise<string> {
	let id = await store.get<string>('meta', 'device');
	if (!id) {
		id = crypto.randomUUID();
		await store.put('meta', 'device', id);
	}
	return id;
}

/** The session's key: made once in WebCrypto, non-extractable. */
export async function sessionKey(store: Store, session: string): Promise<CryptoKey> {
	const name = `key:${session}`;
	let key = await store.get<CryptoKey>('meta', name);
	if (!key) {
		key = await crypto.subtle.generateKey({ name: 'AES-GCM', length: 256 }, false, ['encrypt', 'decrypt']);
		await store.put('meta', name, key);
	}
	return key;
}

export type Sealed = { iv: Uint8Array<ArrayBuffer>; data: ArrayBuffer };
const AAD = (label: string) => new TextEncoder().encode(`fiscenvo-pos:${label}`);

/** Encrypts a value, bound to its label (a record cannot be moved to another key in the store). */
export async function seal(key: CryptoKey, label: string, value: unknown): Promise<Sealed> {
	const iv = crypto.getRandomValues(new Uint8Array(12));
	const data = await crypto.subtle.encrypt({ name: 'AES-GCM', iv, additionalData: AAD(label) }, key, new TextEncoder().encode(JSON.stringify(value)));
	return { iv, data };
}

export async function unseal<T>(key: CryptoKey, label: string, sealed: Sealed): Promise<T> {
	const plain = await crypto.subtle.decrypt({ name: 'AES-GCM', iv: sealed.iv, additionalData: AAD(label) }, key, sealed.data);
	return JSON.parse(new TextDecoder().decode(plain)) as T;
}

/** A sale waiting to be sent: the request body (with `offline.seq` and `sold_at`) and the receipt printed. */
export type Queued<B = unknown, R = unknown> = { seq: number; body: B; receipt: R };
export type LogEntry = { at: string; number: string; status: 'queued' | 'synced' | 'failed'; message?: string };

const pad = (n: number) => String(n).padStart(6, '0');

export class Till {
	constructor(
		private store: Store,
		private key: CryptoKey,
		private session: string
	) {}

	static async open(store: Store, session: string) {
		return new Till(store, await sessionKey(store, session), session);
	}

	private label = (kind: string, id: string) => `${kind}:${this.session}:${id}`;

	async cache<T>(name: string, value?: T): Promise<T | undefined> {
		const label = this.label('cache', name);
		if (value !== undefined) {
			await this.store.put('cache', label, await seal(this.key, label, value));
			return value;
		}
		const sealed = await this.store.get<Sealed>('cache', label);
		return sealed ? unseal<T>(this.key, label, sealed) : undefined;
	}

	/**
	 * Takes the register's next number for an offline sale: one counter per session in one IndexedDB
	 * transaction, so two tabs never take the same number and a dropped sale's number is never taken again.
	 * `next` is the server's next number, which the counter never falls behind.
	 */
	async allocate(next: number): Promise<number> {
		return this.store.update<number>('meta', `seq:${this.session}`, (last) => Math.max((last ?? 0) + 1, next));
	}

	/** A number the server gave an online sale: offline numbers continue after it, even after a reload. */
	async seen(seq: number) {
		await this.store.update<number>('meta', `seq:${this.session}`, (last) => Math.max(last ?? 0, seq));
	}

	/** Queues a sale under its number; a number already queued is refused, never replaced. */
	async enqueue(entry: Queued, number: string) {
		const label = this.label('queue', pad(entry.seq));
		await this.store.add('queue', label, await seal(this.key, label, entry));
		await this.log({ at: new Date().toISOString(), number, status: 'queued' });
	}

	/** Sales waiting, in the register's order. */
	async pending<B, R>(): Promise<Queued<B, R>[]> {
		const prefix = this.label('queue', '');
		const keys = (await this.store.keys('queue')).filter((k) => k.startsWith(prefix)).sort();
		const out: Queued<B, R>[] = [];
		for (const k of keys) {
			const sealed = await this.store.get<Sealed>('queue', k);
			if (sealed) out.push(await unseal<Queued<B, R>>(this.key, k, sealed));
		}
		return out;
	}

	async log(entry: LogEntry) {
		// Two entries of one number in the same millisecond (refused, then dropped) both stay.
		const label = this.label('log', `${entry.at}:${entry.number}:${crypto.randomUUID().slice(0, 8)}`);
		await this.store.put('log', label, await seal(this.key, label, entry));
	}

	async history(): Promise<LogEntry[]> {
		const prefix = this.label('log', '');
		const keys = (await this.store.keys('log')).filter((k) => k.startsWith(prefix)).sort().reverse();
		const out: LogEntry[] = [];
		for (const k of keys.slice(0, 200)) {
			const sealed = await this.store.get<Sealed>('log', k);
			if (sealed) out.push(await unseal<LogEntry>(this.key, k, sealed));
		}
		return out;
	}

	/**
	 * Sends waiting sales in order. A network failure stops and keeps the rest for later; a refusal by the
	 * server (the session closed, another device, a price the server cannot accept…) stops too and is logged,
	 * since every later number depends on it: the manager decides. Answers how many went through.
	 */
	async sync<B, R>(
		send: (body: B) => Promise<{ number: string; conflicts?: string[] }>,
		numberOf: (q: Queued<B, R>) => string,
		isNetwork: (e: unknown) => boolean,
		describe: (e: unknown) => string
	): Promise<{ sent: number; failed: boolean }> {
		let sent = 0;
		for (const q of await this.pending<B, R>()) {
			try {
				const r = await send(q.body);
				await this.store.del('queue', this.label('queue', pad(q.seq)));
				const message = r.conflicts?.length ? r.conflicts.join('; ') : undefined;
				await this.log({ at: new Date().toISOString(), number: r.number, status: 'synced', message });
				sent++;
			} catch (e) {
				if (isNetwork(e)) return { sent, failed: false };
				await this.log({ at: new Date().toISOString(), number: numberOf(q), status: 'failed', message: describe(e) });
				return { sent, failed: true };
			}
		}
		return { sent, failed: false };
	}

	/** Drops one waiting sale (a manager's decision after a refusal); it stays in the log. */
	async drop(seq: number, number: string, reason: string) {
		await this.store.del('queue', this.label('queue', pad(seq)));
		await this.log({ at: new Date().toISOString(), number, status: 'failed', message: reason });
	}

	/** Forgets the session's key and records: once its queue is empty and it is closed. */
	async shred() {
		for (const s of ['cache', 'queue', 'log']) {
			for (const k of await this.store.keys(s)) if (k.includes(`:${this.session}:`)) await this.store.del(s, k);
		}
		await this.store.del('meta', `key:${this.session}`);
		await this.store.del('meta', `seq:${this.session}`);
	}
}
