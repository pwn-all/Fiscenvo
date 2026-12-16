// Call with a signed-in Playwright owner page on Settings → Import / Export at desktop width.
// Mock the comparison so the check can run without an opening journal.
import assert from 'node:assert/strict';

export async function checkOpeningPreview(page) {
	const card = page.locator('section.card').filter({ has: page.locator('[id^="ob-"], dl.checks') }).first();
	const step = (n) => card.locator('nav.progress button').nth(n - 1);
	const next = card.locator('button.primary').last();
	const file = {
		name: 'opening.csv',
		mimeType: 'text/csv',
		buffer: Buffer.from('Number,Date,Contact,Balance,IsCredit\nB-1,2026-03-01,Atlas,5000,FALSE\n')
	};
	const path = '**/opening-items/preview';
	let hold;
	let requests = 0;
	const compare = async (route) => {
		const { kind, cutover } = route.request().postDataJSON();
		requests++;
		if (hold) await hold;
		await route.fulfill({
			json: {
				kind, cutover, new: 1, customers_new: 0, already: 0, amount: '5000.00',
				checks: { account: kind === 'bills' ? '2000' : '1100', journal: '5000.00', documents: '5000.00', difference: '0.00', matches: true }
			}
		});
	};
	const preview = async () => {
		await next.click();
		await card.locator('dl.checks').waitFor();
	};
	let release;
	await page.route(path, compare);
	try {
		await card.locator('#ob-cutover').fill('2026-03-31');
		await next.click();
		await card.locator('input[type=file]').setInputFiles(file);
		await card.locator('#ob-map-number').waitFor();
		await preview();
		await step(1).click();
		await card.locator('#ob-kind').selectOption('bills');
		assert.equal(await step(4).isDisabled(), true, 'a receivables preview cannot confirm bills');
		await step(3).click();
		await preview();
		await step(1).click();
		await card.locator('#ob-cutover').fill('2026-04-01');
		assert.equal(await step(4).isDisabled(), true, 'the cut-over changed');
		await step(3).click();
		await preview();
		await step(2).click();
		await card.locator('#ob-date').selectOption('MDY');
		assert.equal(await step(4).isDisabled(), true, 'the date mapping changed');
		await step(3).click();
		await preview();
		await step(3).click();
		await card.locator('#ob-map-credit').selectOption('-1');
		assert.equal(await step(4).isDisabled(), true, 'the column mapping changed');

		hold = new Promise((resolve) => { release = resolve; });
		const pending = page.waitForRequest(path);
		await next.click();
		await pending;
		assert.equal(await step(1).isDisabled(), true, 'keep inputs fixed during the check');
		release();
		await card.locator('dl.checks').waitFor();
		assert.equal(requests, 5);
	} finally {
		release?.();
		await page.unroute(path, compare);
	}
}
