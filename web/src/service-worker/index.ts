// App-shell service worker. API responses are NEVER cached: they carry decrypted company data.
import { self } from '$app/service-worker';
import { assets, immutable } from '$app/manifest';
import { version } from '$app/env';

const CACHE = `einv-shell-${version}`;
// The on-device OCR engine and model (~7 MB) are cached on first use instead of at install time.
const OCR_CACHE = 'einv-ocr-tesseract-7';
const SHELL = ['/', ...immutable.map((f) => f.path), ...assets.map((f) => f.path)]
	.map((p) => (p.startsWith('/') ? p : `/${p}`))
	.filter((p) => !p.startsWith('/ocr/'));
const PRECACHED = new Set(SHELL);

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
		event.respondWith(
			caches.open(OCR_CACHE).then(async (cache) => {
				const hit = await cache.match(url.pathname);
				if (hit) return hit;
				const res = await fetch(req);
				if (res.ok) cache.put(url.pathname, res.clone());
				return res;
			})
		);
		return;
	}

	if (PRECACHED.has(url.pathname)) {
		event.respondWith(caches.match(url.pathname).then((hit) => hit ?? fetch(req)));
	}
});
