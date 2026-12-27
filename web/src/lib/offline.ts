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

type Settlement = {
	counter: string;
	key: string;
	seq: number;
	ticket?: string;
	outcome: 'issued' | 'refused' | 'waiting';
};

type CloseMark = 'closed' | 'uncertain' | number | { id: string; at: number; retry: boolean };

export type Store = {
	readonly durable: boolean;
	get<T>(store: string, key: string): Promise<T | undefined>;
	put(store: string, key: string, value: unknown): Promise<void>;
	/** Reads, changes and writes one record in one transaction (tabs of one browser never interleave). */
	update<T>(store: string, key: string, change: (old: T | undefined) => T): Promise<T>;
	del(store: string, key: string): Promise<void>;
	keys(store: string): Promise<string[]>;
	/**
	 * In one transaction: takes number `seq` of the counter `meta[counter]` (only if the counter is below it) and
	 * adds the queue record under `key` (never replacing one), unless the register is closing or closed
	 * (`'closing'`). `'taken'`: another tab took the number first; nothing was written.
	 */
	claim(c: { counter: string; closing: string; seq: number; key: string; value: unknown }): Promise<'ok' | 'taken' | 'closing'>;
	/** Only the owner of the reservation can release an unprinted number, and only if it is still last. */
	settle(c: Settlement): Promise<boolean>;
	/** In one transaction: marks `meta[flag]` with the time when no queue key starts with `prefix` (`false` otherwise). */
	closing(flag: string, prefix: string, id: string): Promise<boolean>;
};

const STORES = ['meta', 'cache', 'queue', 'log'];
// A crashed tab may have sent the close before disappearing. After two minutes another
// tab may finish closing, but no receipt can be issued against an uncertain register.
function startClose(mark: CloseMark | undefined, id: string) {
	if (mark === 'closed') return;
	const at = typeof mark === 'number' ? mark : typeof mark === 'object' ? mark.at : 0;
	if (at && Date.now() - at < 120_000) return;
	return { id, at: Date.now(), retry: !!mark };
}

/**
 * The browser's IndexedDB (database `fiscenvo-pos`). Every call is one transaction and settles only when the
 * transaction does. Ask for a disk flush before completion. A transaction that aborts (quota, disk) rejects.
 */
export function idbStore(): Store {
	const open = () =>
		new Promise<IDBDatabase>((resolve, reject) => {
			const req = indexedDB.open('fiscenvo-pos', 1);
			req.onupgradeneeded = () => STORES.forEach((s) => req.result.createObjectStore(s));
			req.onerror = () => reject(req.error);
			req.onsuccess = () => resolve(req.result);
		});
	/** `body` starts the requests and returns how to read the result once the transaction completed. */
	const run = <T>(stores: string[], mode: IDBTransactionMode, body: (t: IDBTransaction) => () => T) =>
		open().then(
			(db) =>
				new Promise<T>((resolve, reject) => {
					const t = db.transaction(stores, mode, mode === 'readwrite' ? { durability: 'strict' } : undefined);
					const result = body(t);
					t.oncomplete = () => (db.close(), resolve(result()));
					t.onabort = () => (db.close(), reject(t.error ?? new DOMException('Transaction aborted', 'AbortError')));
				})
		);
	const one = <T>(store: string, mode: IDBTransactionMode, fn: (s: IDBObjectStore) => IDBRequest) =>
		run<T>([store], mode, (t) => {
			const req = fn(t.objectStore(store));
			return () => req.result as T;
		});
	return {
		durable: true,
		get: (store, key) => one(store, 'readonly', (s) => s.get(key)),
		put: (store, key, value) => one<unknown>(store, 'readwrite', (s) => s.put(value, key)).then(() => {}),
		update: <T>(store: string, key: string, change: (old: T | undefined) => T) =>
			run<T>([store], 'readwrite', (t) => {
				const s = t.objectStore(store);
				let value: T;
				const read = s.get(key);
				read.onsuccess = () => s.put((value = change(read.result as T | undefined)), key);
				return () => value;
			}),
		del: (store, key) => one<unknown>(store, 'readwrite', (s) => s.delete(key)).then(() => {}),
		keys: (store) => one<IDBValidKey[]>(store, 'readonly', (s) => s.getAllKeys()).then((k) => k.map(String)),
		claim: (c) =>
			run(['meta', 'queue'], 'readwrite', (t) => {
				const meta = t.objectStore('meta');
				let out: 'ok' | 'taken' | 'closing' = 'taken';
				const last = meta.get(c.counter);
				last.onsuccess = () => {
					const mark = meta.get(c.closing);
					mark.onsuccess = () => {
						if (mark.result) return void (out = 'closing');
						if (((last.result as number | undefined) ?? 0) >= c.seq) return; // taken by another tab
						meta.put(c.seq, c.counter);
						t.objectStore('queue').add(c.value, c.key); // a key already there aborts it all
						out = 'ok';
					};
				};
				return () => out;
			}),
		settle: (c) =>
			run(['meta', 'queue'], 'readwrite', (t) => {
				let done = false;
				const meta = t.objectStore('meta');
				const queue = t.objectStore('queue');
				const read = queue.get(c.key);
				read.onsuccess = () => {
					const value = read.result as QueuedRecord | undefined;
					if (!value || value.ticket !== c.ticket) return;
					const last = meta.get(c.counter);
					last.onsuccess = () => {
						done = settleRecord(c, value, last.result, (v) => queue.put(v, c.key),
							() => queue.delete(c.key), (n) => meta.put(n, c.counter));
					};
				};
				return () => done;
			}),
		closing: (flag, prefix, id) =>
			run(['meta', 'queue'], 'readwrite', (t) => {
				let out = false;
				const keys = t.objectStore('queue').getAllKeys();
				keys.onsuccess = () => {
					if (keys.result.some((k) => String(k).startsWith(prefix))) return;
					const meta = t.objectStore('meta');
					const current = meta.get(flag);
					current.onsuccess = () => {
						const mark = startClose(current.result, id);
						if (!mark) return;
						meta.put(mark, flag);
						out = true;
					};
				};
				return () => out;
			})
	};
}

/**
 * A store in memory (self-checks, and browsers without IndexedDB, where nothing survives a reload). `abortNext`
 * makes the next writing call fail as an aborted transaction does: it rejects and writes nothing.
 */
export function memoryStore(): Store & { abortNext(): void } {
	const data = new Map<string, unknown>();
	const k = (s: string, key: string) => `${s}\u0000${key}`;
	let abort = false;
	const write = <T>(fn: () => T): Promise<T> => {
		if (abort) {
			abort = false;
			return Promise.reject(new DOMException('Transaction aborted', 'AbortError'));
		}
		try {
			return Promise.resolve(fn());
		} catch (e) {
			return Promise.reject(e);
		}
	};
	return {
		durable: false,
		abortNext: () => void (abort = true),
		get: async <T>(s: string, key: string) => data.get(k(s, key)) as T | undefined,
		put: (s, key, value) => write(() => void data.set(k(s, key), value)),
		update: <T>(s: string, key: string, change: (old: T | undefined) => T) =>
			write(() => {
				const value = change(data.get(k(s, key)) as T | undefined);
				data.set(k(s, key), value);
				return value;
			}),
		del: (s, key) => write(() => void data.delete(k(s, key))),
		keys: async (s) => [...data.keys()].filter((x) => x.startsWith(`${s}\u0000`)).map((x) => x.slice(s.length + 1)),
		claim: (c) =>
			write(() => {
				if (data.get(k('meta', c.closing))) return 'closing' as const;
				if (((data.get(k('meta', c.counter)) as number | undefined) ?? 0) >= c.seq) return 'taken' as const;
				if (data.has(k('queue', c.key))) throw new DOMException('Key already exists', 'ConstraintError');
				data.set(k('meta', c.counter), c.seq);
				data.set(k('queue', c.key), c.value);
				return 'ok' as const;
			}),
		settle: (c) =>
			write(() => {
				const key = k('queue', c.key);
				const counter = k('meta', c.counter);
				const value = data.get(key) as QueuedRecord | undefined;
				if (!value || value.ticket !== c.ticket) return false;
				return settleRecord(c, value, data.get(counter), (v) => data.set(key, v),
					() => data.delete(key), (n) => data.set(counter, n));
			}),
		closing: (flag, prefix, id) =>
			write(() => {
				if ([...data.keys()].some((x) => x.startsWith(`queue\u0000${prefix}`))) return false;
				const mark = startClose(data.get(k('meta', flag)) as CloseMark | undefined, id);
				if (!mark) return false;
				data.set(k('meta', flag), mark);
				return true;
			})
	};
}

/** This till's own id, kept on the device; a register session takes sales from the device that opened it only. */
export async function deviceId(store: Store): Promise<string> {
	const id = await store.get<string>('meta', 'device');
	// Created if absent in one transaction: two tabs opening at once end up with the same id.
	return id ?? store.update<string>('meta', 'device', (old) => old ?? crypto.randomUUID());
}

/** The session's key: made once in WebCrypto, non-extractable. */
export async function sessionKey(store: Store, session: string): Promise<CryptoKey> {
	const name = `key:${session}`;
	const key = await store.get<CryptoKey>('meta', name);
	if (key) return key;
	// Created if absent in one transaction: when two tabs make one at once, both use the one stored first.
	const fresh = await crypto.subtle.generateKey({ name: 'AES-GCM', length: 256 }, false, ['encrypt', 'decrypt']);
	return store.update<CryptoKey>('meta', name, (old) => old ?? fresh);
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

type QueuedRecord = Sealed & { ticket?: string; sendingUntil?: number; refused?: boolean };

/** A later receipt already printed needs its predecessor voided. Never reuse that earlier number. */
function settleRecord(c: Settlement, value: QueuedRecord, last: unknown,
	put: (entry: QueuedRecord) => void, remove: () => void, setLast: (n: number) => void) {
	if (c.outcome === 'waiting') {
		put({ ...value, sendingUntil: undefined });
		return true;
	}
	if (c.outcome === 'refused') {
		if (last !== c.seq) {
			put({ ...value, refused: true, sendingUntil: undefined });
			return false;
		}
		setLast(c.seq - 1);
	}
	remove();
	return true;
}

/** A numbered sale waiting for a reply or for the network. The random ticket identifies this write only. */
export type Queued<B = unknown, R = unknown> = {
	seq: number; body: B; receipt: R; ticket?: string; sendingUntil?: number; refused?: boolean;
};
export type Reservation = Pick<Queued, 'seq' | 'ticket'>;
export type LogEntry = { at: string; number: string; status: 'queued' | 'synced' | 'failed'; message?: string };

const pad = (n: number) => String(n).padStart(6, '0');

export class Till {
	private store: Store;
	private key: CryptoKey;
	private session: string;
	constructor(store: Store, key: CryptoKey, session: string) {
		this.store = store;
		this.key = key;
		this.session = session;
	}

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

	/** A number the server gave an online sale: offline numbers continue after it, even after a reload. */
	async seen(seq: number) {
		await this.store.update<number>('meta', `seq:${this.session}`, (last) => Math.max(last ?? 0, seq));
	}

	/**
	 * Queues an offline sale under the register's next number: `build` makes the sale for a number, and the
	 * number and the queued sale are stored in one transaction, so a number is never taken without its sale
	 * (a closed browser, a full disk) nor by two tabs, and a queued sale is never replaced. `next` is the
	 * server's next number, which the counter never falls behind. Refused while the register is closing.
	 */
	async enqueue<B, R>(next: number, build: (seq: number) => Promise<{ entry: Queued<B, R>; number: string }>, online = false) {
		if (!this.store.durable && !online) throw new DOMException('Offline receipts require durable storage', 'InvalidStateError');
		const counter = `seq:${this.session}`;
		for (;;) {
			const seq = Math.max(((await this.store.get<number>('meta', counter)) ?? 0) + 1, next);
			const { entry, number } = await build(seq);
			const key = this.label('queue', pad(seq));
			const ticket = crypto.randomUUID();
			const value: QueuedRecord = {
				...await seal(this.key, key, { ...entry, seq }), ticket,
				// Let the initiating tab send first. A reload can recover an interrupted request.
				sendingUntil: online ? Date.now() + 30_000 : undefined
			};
			const got = await this.store.claim({ counter, closing: `closing:${this.session}`, seq, key, value });
			if (got === 'closing') throw new DOMException('The register is closing', 'InvalidStateError');
			if (got === 'ok') {
				if (!online) await this.log({ at: new Date().toISOString(), number, status: 'queued' }).catch(() => {});
				return { ...entry, seq, ticket };
			}
		}
	}

	settle(q: Reservation, outcome: Settlement['outcome']) {
		return this.store.settle({
			key: this.label('queue', pad(q.seq)), counter: `seq:${this.session}`, seq: q.seq, ticket: q.ticket, outcome
		});
	}

	private closeAttempt?: string;

	async closing() {
		return !!(await this.store.get<CloseMark>('meta', `closing:${this.session}`));
	}

	/** Marks the register closing in the same transaction that checks the queue. */
	async beginClose(): Promise<boolean> {
		const id = crypto.randomUUID();
		if (!await this.store.closing(`closing:${this.session}`, this.label('queue', ''), id)) return false;
		this.closeAttempt = id;
		return true;
	}

	/** The register is closed on the server: no tab, however stale, queues a sale for it again. */
	async markClosed() {
		await this.store.put('meta', `closing:${this.session}`, 'closed');
	}

	/** Only a definite refusal of the original attempt permits another sale. */
	async endClose(refused = true) {
		await this.store.update<CloseMark>('meta', `closing:${this.session}`, (mark) => {
			if (typeof mark !== 'object' || mark.id !== this.closeAttempt) return mark ?? 0;
			return refused && !mark.retry ? 0 : 'uncertain';
		});
	}

	/** Sales waiting, in the register's order. */
	async pending<B, R>(): Promise<Queued<B, R>[]> {
		const prefix = this.label('queue', '');
		const keys = (await this.store.keys('queue')).filter((k) => k.startsWith(prefix)).sort();
		const out: Queued<B, R>[] = [];
		for (const k of keys) {
			const sealed = await this.store.get<QueuedRecord>('queue', k);
			if (sealed) {
				const { ticket, sendingUntil, refused } = sealed;
				out.push({ ...await unseal<Queued<B, R>>(this.key, k, sealed), ticket, sendingUntil, refused });
			}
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
	): Promise<{ sent: number; failed: Reservation | null }> {
		let sent = 0;
		for (const q of await this.pending<B, R>()) {
			if (q.refused) return { sent, failed: { seq: q.seq, ticket: q.ticket } };
			if (q.sendingUntil && q.sendingUntil > Date.now()) break;
			try {
				const r = await send(q.body);
				await this.settle(q, 'issued');
				const message = r.conflicts?.length ? r.conflicts.join('; ') : undefined;
				await this.log({ at: new Date().toISOString(), number: r.number, status: 'synced', message });
				sent++;
			} catch (e) {
				if (isNetwork(e)) return { sent, failed: null };
				await this.log({ at: new Date().toISOString(), number: numberOf(q), status: 'failed', message: describe(e) });
				return { sent, failed: { seq: q.seq, ticket: q.ticket } };
			}
		}
		return { sent, failed: null };
	}

	/** Drops one waiting sale (a manager's decision after a refusal); it stays in the log. */
	async drop(q: Reservation, number: string, reason: string) {
		// A different tab may have resolved the failure and reused its unprinted number.
		if (!await this.settle(q, 'issued')) return;
		await this.log({ at: new Date().toISOString(), number, status: 'failed', message: reason });
	}

	/** Forgets the session's key and records: once its queue is empty and it is closed. */
	async shred() {
		for (const s of ['cache', 'queue', 'log']) {
			for (const k of await this.store.keys(s)) if (k.includes(`:${this.session}:`)) await this.store.del(s, k);
		}
		// The closed mark stays (a few bytes per session): a tab opened before the close must still be refused.
		for (const k of ['key', 'seq']) await this.store.del('meta', `${k}:${this.session}`);
	}
}
