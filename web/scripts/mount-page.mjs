// Focused component checks use the same optional PLAYWRIGHT_MODULE and CHROMIUM_PATH
// as scripts/fta-screens.mjs. Run from web with node --test scripts/<name>.test.mjs.
import { resolve } from 'node:path';
import { createServer } from 'vite';
import { svelte } from '@sveltejs/vite-plugin-svelte';

export async function mountPage(t, entry, stub = () => false) {
	const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || 'playwright');
	const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH || undefined });
	t.after(() => browser.close());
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
				if (id === '$app/navigation') return 'export const goto = (to) => { window.went = to; }; export const beforeNavigate = (guard) => { window.leaving = guard; };';
				if (id === '$app/state') return 'export const page = { params: { cid:"demo",kind:"vat",start:"2026-01-01" }, url:new URL(location.href) };';
				if (id === '/mount.svelte.js') return "import { mount } from 'svelte';\n" + entry;
			}
		}],
		server: { host: '127.0.0.1', port: 0, hmr: false }
	});
	t.after(() => server.close());
	await server.listen();
	const page = await browser.newPage();
	page.setDefaultTimeout(10000);
	const errors = [];
	page.on('pageerror', (err) => errors.push(err.message));
	const url = server.resolvedUrls.local[0] + 'test.html';
	await page.route(url + '**', (route) => route.fulfill({ contentType: 'text/html', body: '<body><script type="module" src="/mount.svelte.js"></script></body>' }));
	return { page, url, errors };
}
