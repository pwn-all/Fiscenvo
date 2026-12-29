// Focused checks of one component on a page of its own, answered by the test instead of a server. They run with
// `npm run test:browser` (in its Chromium, counted by its coverage), or alone with CHROMIUM_PATH set:
// node --test scripts/<name>.test.mjs.
import { resolve } from 'node:path';
import { chromium } from 'playwright-core';
import { createServer } from 'vite';
import { svelte } from '@sveltejs/vite-plugin-svelte';

export async function mountPage(t, entry, stub = () => false) {
	const { E2E_BROWSER, E2E_COVERAGE, CHROMIUM_PATH } = process.env;
	const browser = E2E_BROWSER ? await chromium.connect(E2E_BROWSER) : await chromium.launch({ executablePath: CHROMIUM_PATH || undefined });
	let count = () => {};
	t.after(async () => {
		await count();
		await browser.close();
	});
	const server = await createServer({
		configFile: false,
		resolve: { alias: { '#lib': resolve('src/lib') } },
		plugins: [svelte(), {
			name: 'mount-page',
			enforce: 'pre',
			resolveId(id) {
				if (stub(id)) return '\0empty';
				if (['/mount.svelte.js', '$app/navigation', '$app/state'].includes(id)) return id;
			},
			load(id) {
				if (id === '\0empty') return 'export default function empty() {}';
				if (id === '$app/navigation') return 'export const goto = (to) => { window.went = to; }; export const beforeNavigate = (guard) => { window.leaving = guard; }; export const afterNavigate = () => {};';
				if (id === '$app/state') return 'export const page = { params: { cid:"demo",kind:"vat",start:"2026-01-01" }, url:new URL(location.href) };';
				if (id === '/mount.svelte.js') return "import { mount } from 'svelte';\n" + entry + '\nwindow.mounted = true;';
			}
		}],
		// Nothing is bundled ahead: servers side by side would rewrite the one cache under each other.
		optimizeDeps: { noDiscovery: true },
		server: { host: '127.0.0.1', port: 0, hmr: false }
	});
	t.after(() => server.close());
	await server.listen();
	const page = await browser.newPage();
	page.setDefaultTimeout(30000); // generous, a busy machine is not a defect
	if (E2E_COVERAGE) {
		await page.coverage.startJSCoverage({ resetOnNavigation: false });
		count = async () => {
			const coverage = await import('../e2e/coverage.mjs');
			const ran = await page.coverage.stopJSCoverage();
			coverage.add(ran, (url) => ran.find((r) => r.url === url)?.source);
			coverage.save(E2E_COVERAGE);
		};
	}
	const errors = [];
	page.on('pageerror', (err) => errors.push(err.message));
	const url = server.resolvedUrls.local[0] + 'test.html';
	await page.route(url + '**', (route) => route.fulfill({ contentType: 'text/html', body: '<body><script type="module" src="/mount.svelte.js"></script></body>' }));
	// Nothing asked for a while: `networkidle` holds from its first time on, whatever a click asks for later.
	let [open, last] = [0, 0];
	const moved = (n) => () => ([open, last] = [open + n, Date.now()]);
	page.on('request', moved(1)).on('requestfinished', moved(-1)).on('requestfailed', moved(-1));
	const quiet = async () => {
		for (last = Date.now(); open > 0 || Date.now() - last < 300; ) await page.waitForTimeout(50);
	};
	/** Opens the page, or loads it again: its component is there, and what that asked for is answered. */
	const show = async (address) => {
		await (address ? page.goto(address) : page.reload());
		await page.waitForFunction(() => window.mounted);
		await quiet();
	};
	return { page, url, errors, quiet, show };
}
