// App-shell service worker. API responses are NEVER cached: they carry decrypted company data.
import { self } from '$app/service-worker';
import { assets, immutable } from '$app/manifest';
import { version } from '$app/env';
import onDemand from 'virtual:on-demand-chunks';

const CACHE = `einv-shell-${version}`;
// The on-device OCR engine and model (~7 MB) and the languages other than English and Arabic (~200 KB
// each) are cached on first use instead of at install time.
const OCR_CACHE = 'einv-ocr-tesseract-7';
const ON_DEMAND = new Set(onDemand.map((p) => `/${p}`));
const SHELL = ['/', ...immutable.map((f) => f.path), ...assets.map((f) => f.path)]
	.map((p) => (p.startsWith('/') ? p : `/${p}`))
	.filter((p) => !p.startsWith('/ocr/') && !ON_DEMAND.has(p));
const PRECACHED = new Set(SHELL);

// The cache write is handed to `waitUntil`, so the worker is not stopped before it lands; a failed write
// still returns the fetched response.
function cachedOnUse(event: FetchEvent, name: string, path: string): Promise<Response> {
	return caches.open(name).then(async (cache) => {
		const hit = await cache.match(path);
		if (hit) return hit;
		const res = await fetch(event.request);
		if (res.ok) event.waitUntil(cache.put(path, res.clone()).catch(() => undefined));
		return res;
	});
}

self.addEventListener('install', (event) => {
	event.waitUntil(
		caches
			.open(CACHE)
			.then((cache) => cache.addAll(SHELL))
			.then(() => self.skipWaiting())
	);
});

self.addEventListener('activate', (event) => {
	event.waitUntil(
		caches
			.keys()
			.then((keys) => Promise.all(keys.filter((k) => k !== CACHE && k !== OCR_CACHE).map((k) => caches.delete(k))))
			.then(() => self.clients.claim())
	);
});

self.addEventListener('fetch', (event) => {
	const req = event.request;
	const url = new URL(req.url);
	if (req.method !== 'GET' || url.origin !== self.location.origin || url.pathname.startsWith('/api')) return;

	if (req.mode === 'navigate') {
		// Network first so deployments show up immediately; the cached shell is the offline fallback.
		event.respondWith(fetch(req).catch(async () => (await caches.match('/')) ?? Response.error()));
		return;
	}

	if (url.pathname.startsWith('/ocr/')) {
		event.respondWith(cachedOnUse(event, OCR_CACHE, url.pathname));
		return;
	}
	// Versioned like the shell: a new build's chunks have new names.
	if (ON_DEMAND.has(url.pathname)) {
		event.respondWith(cachedOnUse(event, CACHE, url.pathname));
		return;
	}

	if (PRECACHED.has(url.pathname)) {
		event.respondWith(caches.match(url.pathname).then((hit) => hit ?? fetch(req)));
	}
});
