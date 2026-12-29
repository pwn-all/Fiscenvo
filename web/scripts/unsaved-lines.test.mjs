import assert from 'node:assert/strict';
import test from 'node:test';
import { mountPage } from './mount-page.mjs';

test('a line removed with its button is unsaved work until the save succeeds', async (t) => {
	const { page, url, errors } = await mountPage(t, `
		import { app } from '/src/lib/state.svelte.ts';
		import { askBeforeLeaving } from '/src/lib/unsaved.ts';
		import InvoiceEditor from '/src/lib/components/InvoiceEditor.svelte';
		const line = (description, unit_price) => ({ description, item_type: 'S', quantity: '1', unit_code: 'C62', unit_price, tax_category: 'S' });
		app.company = { id: 'demo', role: 'owner', profile: { address: { country: 'AE', emirate: 'DXB' }, payment_terms_days: 30 } };
		askBeforeLeaving(); // the root layout's part
		mount(InvoiceEditor, { target: document.body, props: { cid: 'demo', invoice: { id: 'one', kind: 'invoice', status: 'draft', customer_id: 'c1',
			issue_date: '2026-12-01', due_date: '2026-12-31', currency: 'AED', transaction_flags: '00000000', payment_means: '30',
			lines: [line('First', '100'), line('Second', '900')], custom_fields: {}, updated_at: 'v1' } } });
	`);
	let release;
	const held = new Promise((done) => (release = done));
	let refuse = true;
	await page.route('**/api/**', async (route) => {
		const path = new URL(route.request().url()).pathname;
		if (route.request().method() === 'PUT') {
			await held;
			return refuse ? route.fulfill({ status: 422, json: { error: 'validation', message: 'invalid', fields: { due_date: 'invalid_date' } } }) : route.fulfill({ json: { id: 'one' } });
		}
		if (path.endsWith('/customers')) return route.fulfill({ json: [{ id: 'c1', name: 'Oasis', kind: 'business', address: { country: 'AE' } }] });
		if (path.endsWith('/stock/locations')) return route.fulfill({ json: { locations: [], default_location_id: null } });
		if (path.endsWith('/projects')) return route.fulfill({ json: { projects: [] } });
		return route.fulfill({ json: [] });
	});
	// Whether leaving now is stopped (closing the tab: no question of ours to answer).
	const stopped = () => page.evaluate(async () => {
		let held = false;
		await window.leaving({ type: 'leave', to: null, cancel: () => (held = true) });
		return held;
	});
	await page.goto(url, { waitUntil: 'networkidle' });
	assert.equal(await stopped(), false, 'nothing changed yet');
	await page.getByRole('button', { name: 'Remove item 2' }).click();
	assert.equal(await stopped(), true);
	const save = page.getByRole('button', { name: 'Save draft' });
	await save.click();
	assert.equal(await stopped(), true, 'not saved yet');
	release();
	await page.getByRole('alert').first().waitFor();
	assert.equal(await stopped(), true, 'refused');
	refuse = false;
	await save.click();
	await page.waitForFunction(() => window.went === '/c/demo/invoices/one');
	assert.equal(await stopped(), false);
	assert.deepEqual(errors, []);
});
