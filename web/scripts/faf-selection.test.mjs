// Run from web with node --test scripts/faf-selection.test.mjs. Uses the same optional
// PLAYWRIGHT_MODULE and CHROMIUM_PATH as scripts/fta-screens.mjs.
import assert from 'node:assert/strict';
import test from 'node:test';
import { resolve } from 'node:path';
import { createServer } from 'vite';
import { svelte } from '@sveltejs/vite-plugin-svelte';

test('a late VAT check cannot replace the selected Excise file', async (t) => {
	const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || 'playwright');
	const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH || undefined });
	t.after(() => browser.close());
	const server = await createServer({
		configFile: false,
		resolve: { alias: { '#lib': resolve('src/lib') } },
		plugins: [svelte(), {
			name: 'faf-test',
			resolveId: (id) => ['/mount.js', '$app/navigation', '$app/state'].includes(id) ? id : null,
			load(id) {
				if (id === '$app/navigation') return 'export const goto = () => {};';
				if (id === '$app/state') return 'export const page = { params: {} };';
				if (id === '/mount.js') return `
					import { mount } from 'svelte';
					import FafExport from '/src/lib/components/FafExport.svelte';
					mount(FafExport, { target: document.body, props: { cid: 'demo', excise: true } });
				`;
			}
		}],
		server: { host: '127.0.0.1', port: 0, hmr: false }
	});
	t.after(() => server.close());
	await server.listen();
	const page = await browser.newPage();
	const errors = [];
	page.on('pageerror', (err) => errors.push(err.message));
	await page.route('**/test.html', (route) => route.fulfill({ contentType: 'text/html', body: '<body><script type="module" src="/mount.js"></script></body>' }));
	const pending = Promise.withResolvers();
	await page.route('**/api/**/faf/check?*', (route) => pending.resolve(route));
	await page.goto(server.resolvedUrls.local[0] + 'test.html');
	const check = page.locator('#faf-to').locator('xpath=ancestor::section').locator('button.btn').first();
	await check.click({ timeout: 10000 });
	const route = await pending.promise;
	await page.getByRole('tab').last().click();
	const part = { ok: true, lines: 1 };
	await route.fulfill({ json: { ok: true, supplies: part, purchases: part, ledger: part, warnings: [] } });
	await page.waitForLoadState('networkidle');
	assert.deepEqual(errors, []);
	assert.equal(await page.locator('tbody tr').count(), 0);
	assert.ok(await check.isEnabled());
});
