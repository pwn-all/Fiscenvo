// The browser objects the tests of src/lib need, in memory: storage, location, navigator, a server behind `fetch`
// and an IndexedDB with real transactions (one at a time, all or nothing).
const define = (name, value) => Object.defineProperty(globalThis, name, { value, configurable: true, writable: true });

/** A Web Storage: its keys are its own properties, as `Object.keys(localStorage)` needs. */
function storage() {
	const s = Object.create({
		getItem: (k) => (Object.hasOwn(s, k) ? s[k] : null),
		setItem: (k, v) => void (s[k] = String(v)),
		removeItem: (k) => void delete s[k]
	});
	return s;
}

/** Installs the globals; `more` adds or replaces some (a test's own fakes). */
export function browser(more = {}) {
	const all = {
		localStorage: storage(),
		sessionStorage: storage(),
		location: new URL('https://app.test/'),
		navigator: { userAgent: 'Test', language: 'en-GB', languages: ['en-GB', 'ar'], hardwareConcurrency: 8, platform: 'Linux', onLine: true },
		screen: { colorDepth: 24 },
		window: globalThis,
		...more
	};
	for (const [name, value] of Object.entries(all)) define(name, value);
}

/**
 * A server behind `fetch`: `answer(request)` gives a Response, `[status, json]`, or a plain value (200 JSON); throwing
 * is a network failure. Returns the requests received, in order.
 */
export function server(answer) {
	const requests = [];
	define('fetch', async (path, init = {}) => {
		const request = { method: 'GET', headers: {}, ...init, path, json: typeof init.body === 'string' ? JSON.parse(init.body) : undefined };
		requests.push(request);
		const a = await answer(request);
		if (a instanceof Response) return a;
		return Array.isArray(a) && typeof a[0] === 'number' ? Response.json(a[1], { status: a[0] }) : Response.json(a ?? null);
	});
	return requests;
}

export const failed = () => {
	throw new TypeError('Failed to fetch');
};

/** `failOpen`: opening fails (private mode). `abortNext`: the next writing transaction aborts at its commit (disk full). */
export function fakeIndexedDB() {
	const databases = new Map();
	let last = Promise.resolve();
	const later = () => new Promise((r) => setImmediate(r));
	const db = {
		failOpen: false,
		abortNext: false,
		open(name) {
			const req = {};
			void later().then(async () => {
				if (db.failOpen) {
					req.error = new DOMException('No storage here', 'InvalidStateError');
					return req.onerror?.();
				}
				const fresh = !databases.has(name);
				if (fresh) databases.set(name, new Map());
				req.result = connection(databases.get(name));
				if (fresh) req.onupgradeneeded?.();
				req.onsuccess?.();
			});
			return req;
		}
	};
	function connection(stores) {
		return {
			createObjectStore: (s) => void stores.set(s, new Map()),
			close() {},
			transaction(_names, mode = 'readonly') {
				const queue = [];
				const tx = { error: null };
				const request = (run) => {
					const req = { transaction: tx };
					queue.push([req, run]);
					return req;
				};
				const write = (run) => {
					if (mode !== 'readwrite') throw new DOMException('Read only', 'ReadOnlyError');
					return request(run);
				};
				tx.objectStore = (s) => {
					const m = () => stores.get(s);
					return {
						get: (k) => request(() => structuredClone(m().get(k))),
						getAllKeys: () => request(() => [...m().keys()].sort()),
						put: (v, k) => ((v = structuredClone(v)), write(() => (m().set(k, v), k))),
						add: (v, k) =>
							write(() => {
								if (m().has(k)) throw new DOMException('Key already exists', 'ConstraintError');
								m().set(k, structuredClone(v));
								return k;
							}),
						delete: (k) => write(() => void m().delete(k))
					};
				};
				last = last.then(async () => {
					const before = [...stores].map(([s, m]) => [s, new Map(m)]);
					const abort = (error) => {
						for (const [s, m] of before) stores.set(s, m);
						tx.error = error;
						tx.onabort?.();
					};
					await later();
					while (queue.length) {
						const [req, run] = queue.shift();
						try {
							req.result = run();
						} catch (e) {
							req.error = e;
							req.onerror?.();
							return abort(e);
						}
						req.onsuccess?.();
						await later();
					}
					if (mode === 'readwrite' && db.abortNext) {
						db.abortNext = false;
						return abort(new DOMException('Disk full', 'QuotaExceededError'));
					}
					tx.oncomplete?.();
				});
				return tx;
			}
		};
	}
	return db;
}
