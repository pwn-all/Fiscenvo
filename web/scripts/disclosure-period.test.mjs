import assert from 'node:assert/strict';
import test from 'node:test';
import { mountPage } from './mount-page.mjs';

test('a new disclosure identifies the effective period of the filed return', async (t) => {
	const { page, url, errors } = await mountPage(t, `
		import { app } from '/src/lib/state.svelte.ts';
		import { page } from '$app/state';
		import Disclosure from '/src/routes/c/[cid]/tax/disclosures/[id]/+page.svelte';
		app.company = { id: 'demo', role: 'owner', profile: { vat_registered: true } };
		page.params.id = 'new';
		mount(Disclosure, { target: document.body });
	`);
	await page.route('**/api/**', (route) => route.fulfill({ json: route.request().url().endsWith('/filings/vat/2026-07-01')
		? { period_start: '2026-07-01', period_end: '2026-09-30', reporting_start: '2026-07-15', reporting_end: '2026-09-05' }
		: [] }));
	await page.goto(url + '?kind=vat&start=2026-07-01', { waitUntil: 'networkidle' });
	assert.deepEqual(errors, []);
	assert.match(await page.locator('h1 + p').innerText(), /15 Jul 2026.*5 Sep 2026/);
});
