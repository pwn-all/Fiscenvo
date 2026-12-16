import assert from 'node:assert/strict';
import test from 'node:test';
import { mountPage } from './mount-page.mjs';

test('an unfinished return cannot be marked filed or submitted', async (t) => {
	const { page, url, errors } = await mountPage(t, `
		import { app } from '/src/lib/state.svelte.ts';
		import ReturnPage from '/src/routes/c/[cid]/tax/[kind]/[start]/+page.svelte';
		app.company = { id: 'demo', role: 'owner', profile: { vat_registered: true } };
		mount(ReturnPage, { target: document.body });
	`, (id) => /\/components\/[^/]+\.svelte$/.test(id));
	let provider = 'manual';
	let reporting_end;
	await page.route('**/api/**', (route) => {
		const path = new URL(route.request().url()).pathname;
		let json = {};
		if (path.endsWith('/filing-provider')) json = { provider };
		if (path.endsWith('/plugins/providers')) json = [];
		if (path.endsWith('/filings/vat/2026-01-01')) json = {
			kind: 'vat', status: 'approved', period_start: '2026-01-01', period_end: '2099-12-31',
			reporting_end, due_date: '2100-01-28', checklist: [], checks: [], adjustments: {}
		};
		return route.fulfill({ json });
	});
	const manual = page.getByRole('button', { name: 'Mark as filed' });
	const send = page.getByRole('button', { name: 'Submit to tax integrator' });
	await page.goto(url, { waitUntil: 'networkidle' });
	assert.deepEqual(errors, []);
	assert.ok(await manual.isDisabled());
	assert.doesNotMatch(await page.locator('body').innerText(), /File this return on EmaraTax/);
	provider = 'http';
	await page.reload({ waitUntil: 'networkidle' });
	assert.ok(await send.isDisabled());
	reporting_end = '2026-01-08';
	await page.reload({ waitUntil: 'networkidle' });
	assert.ok(await send.isEnabled());
	assert.ok(await manual.isEnabled());
	assert.deepEqual(errors, []);
});
