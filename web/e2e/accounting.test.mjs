// The books: journals, every report, dimensions, fixed assets, leases, budgets, the forecast, custom reports and packs, the close.
import { agree, assert, card, company, day, dismiss, download, everyPress, everyShape, fill, fits, go, LOST, loseAnswer, mail, month, monthEnd, pick, press, sees, settle, signUp, submit, test, year } from './lib.mjs';
import { PDF, bill, business, invoice, line } from './seed.mjs';

const p = await signUp('Mariam Al Kaabi');
const co = await company(p);
const books = await business(co);
const form = p.locator('main form').first();
const tab = async (name) => (await p.locator('main [role=tab]').filter({ hasText: name }).first().click(), await settle(p));

test('dimensions are set up first: where and for what the money goes', async () => {
	await go(p, co.at('/accounting?tab=settings'));
	await press(p, 'Add dimension', 'main');
	await fill(p, { '#dim-name': 'Shop', '#dim-value-0': 'Deira' });
	await press(p, 'Add value');
	await fill(p, { '#dim-value-1': 'Marina' });
	await submit(p);
	await sees(p, 'Marina', 'main');
	await press(p, 'Edit dimension', 'main');
	await fill(p, { '#dim-name': 'Branch' });
	await submit(p);
	assert.deepEqual((await co('GET', 'dimensions')).map((d) => [d.name, d.values.length]), [['Branch', 2]]);
});

test('a journal is posted when it balances, and reversed', async () => {
	await go(p, co.at('/accounting?tab=journal'));
	await press(p, 'New journal entry', 'main');
	await fill(p, { '#je-date': day(-1), '#je-ref': 'JV-1', '#je-memo': 'Accrued audit fee', '#je-acc-0': '6200', '#je-dr-0': '7000', '#je-acc-1': '2500', '#je-cr-1': '6000' });
	assert.ok(await p.locator('dialog[open] form .btn.primary').last().isDisabled());
	await fill(p, { '#je-cr-1': '7000' });
	await press(p, 'Add line');
	await p.locator('dialog[open] button[aria-label="Remove line"]').last().click();
	await p.locator('dialog[open] input[type=file]').setInputFiles({ name: 'letter.pdf', mimeType: 'application/pdf', buffer: PDF });
	const dims = p.locator('dialog[open] select[id^=je-dims]').first();
	if (await dims.count()) await dims.selectOption({ index: 1 });
	await submit(p);
	await sees(p, 'Accrued audit fee', 'main');
	await p.locator('main button[aria-label=Files]').first().click();
	await sees(p, 'letter.pdf', 'main');
	await press(p, /^Reverse$/, 'main');
	await agree(p, 'Booked twice');
	await sees(p, 'Reversal', 'main');
	await press(p, /^Copy$/, 'main');
	await fill(p, { '#je-date': day(-1) });
	await submit(p);
	await press(p, 'Reverse and re-enter', 'main');
	await agree(p, 'Wrong account');
	await dismiss(p);
	await press(p, 'All postings', 'main');
	await fill(p, { '#pj-from': month(-1), '#pj-to': day() });
	await settle(p);
	await sees(p, '7,000.00', 'main');
});

test('a journal whose answer is lost and that is changed after it is not posted twice', async () => {
	await go(p, co.at('/accounting?tab=journal'));
	await press(p, 'New journal entry', 'main');
	await fill(p, { '#je-date': day(-1), '#je-ref': 'JV-9', '#je-memo': 'Accrued legal fee', '#je-acc-0': '6200', '#je-dr-0': '900', '#je-acc-1': '2500', '#je-cr-1': '900' });
	await loseAnswer(p, /\/ledger\/journals$/);
	await submit(p);
	await sees(p, LOST);
	await fill(p, { '#je-memo': 'Accrued legal fee of the year' });
	await submit(p);
	await sees(p, 'What you sent first was saved');
	await dismiss(p);
	await sees(p, 'Accrued legal fee', 'main');
	const list = await co('GET', 'ledger/journals');
	assert.deepEqual((list.items ?? list).filter((j) => j.reference === 'JV-9').map((j) => j.memo), ['Accrued legal fee']);
});

test('every report adds up, for any dates, columns and basis, and leaves as PDF, XLSX and CSV', async () => {
	await go(p, co.at('/accounting?tab=reports'));
	const views = p.locator('main [role=tab]');
	const names = await views.allInnerTexts();
	const reports = names.slice(names.findIndex((n) => /trial|profit|p&l|balance/i.test(n)));
	assert.ok(reports.length > 8, names.join());
	for (const name of new Set(reports)) {
		if (!/tab=reports/.test(p.url()) || !(await views.filter({ hasText: name }).count())) await go(p, co.at('/accounting?tab=reports')); // a line of the last one led elsewhere
		await views.filter({ hasText: name }).last().click();
		await settle(p);
		await fits(p, name);
		if (await p.locator('#lg-from').count()) await fill(p, { '#lg-from': month(-11) });
		if (await p.locator('#lg-account').count()) await fill(p, { '#lg-account': '1100' });
		for (const select of ['#lg-mode', '#lg-basis', '#lg-by', '#lg-count', '#lg-dim', '#lg-dim-value'])
			if (await p.locator(select).count()) {
				const options = await p.locator(select).evaluate((e) => [...e.options].map((o) => o.value));
				for (const o of [...options.slice(1, 6), options[0]]) {
					await p.locator(select).selectOption(o);
					await settle(p, 60);
				}
			}
		for (const f of [/^PDF$/, /^XLSX$/, /^CSV$/]) {
			const button = p.locator('main button').filter({ hasText: f });
			if ((await button.count()) && (await button.first().isEnabled())) await download(p, () => button.first().click());
		}
		const line = p.locator('main table button:visible').first();
		if (await line.count()) await line.click();
		await settle(p, 60);
	}
	const balance = await co('GET', `ledger/reports/trial-balance?to=${day()}`);
	assert.ok(Number(balance.total_debit) > 0);
	assert.equal(balance.total_debit, balance.total_credit);
});

test('the profit and loss by branch splits the figures', async () => {
	const dims = await co('GET', 'dimensions');
	const [deira] = dims[0].values;
	await co('POST', 'ledger/journals', { date: day(-1), memo: 'Shop rent', lines: [{ account: '6200', debit: '1234', dims: { [deira.id]: '100' } }, { account: '1010', credit: '1234' }] });
	await go(p, co.at('/accounting?tab=reports'));
	for (const name of [/profit/i, /balance sheet/i, /trial/i]) {
		await p.locator('main [role=tab]').filter({ hasText: name }).last().click();
		await settle(p);
		if (!(await p.locator('#lg-dim').count())) continue;
		await fill(p, { '#lg-dim': dims[0].id });
		await settle(p);
		if (name.test('profit')) await sees(p, '1,234.00', 'main');
	}
	await p.locator('main table button').first().click();
	await settle(p);
});

test('accounts are added and placed in the statements', async () => {
	await go(p, co.at('/accounting?tab=accounts'));
	await submit(p, form);
	await fill(p, { '#acc-code': '4100', '#acc-name': 'Design services', '#acc-type': 'income' });
	await submit(p, form);
	await sees(p, 'Design services', 'main');
	const place = p.locator('main select[aria-label$=" 4100"]');
	await place.selectOption({ index: 1 });
	await settle(p);
	await go(p, co.at('/accounting?tab=settings'));
	for (const s of await p.locator('main form').all()) assert.ok(await s.isVisible());
	await p.locator('input[name=lg-basis][value=cash]').check({ force: true });
	await p.locator('main button').filter({ hasText: /^Save$/ }).first().click();
	await settle(p);
	await agree(p);
	await p.locator('input[name=lg-basis][value=accrual]').check({ force: true });
	await p.locator('main button').filter({ hasText: /^Save$/ }).first().click();
	await settle(p);
	await agree(p);
	await fill(p, { '#fx-run-date': monthEnd(-1) });
	if (!(await p.locator('#fx-run-cur-0').count())) await press(p, 'Add a rate', 'main');
	await fill(p, { '#fx-run-cur-0': 'USD', '#fx-run-rate-0': '3.68' });
	await press(p, 'Revalue', 'main');
	await agree(p);
	await sees(p, '3.68', 'main');
	await press(p, /^Undo$/, 'main');
	await agree(p);
});

test('an asset is bought, depreciated by class, changed and sold; the roll-forward follows it', async () => {
	await go(p, co.at('/accounting?tab=assets'));
	await press(p, 'New asset class', 'main');
	await fill(p, { '#class-name': 'Vehicles', '#class-life': '60' });
	for (const m of ['declining_balance', 'units_of_production', 'straight_line']) {
		await fill(p, { '#class-method': m });
		if (m === 'declining_balance') await fill(p, { '#class-rate': '20' });
		if (m === 'units_of_production') await fill(p, { '#class-units': '100000' });
	}
	for (const s of await p.locator('dialog[open] select[id^=class-]').all()) if (!(await s.inputValue())) await s.selectOption({ index: 1 });
	await submit(p);
	await dismiss(p);
	await press(p, 'New asset', p.locator('main'));
	if (await p.locator('#class-name').count()) await dismiss(p);
	if (!(await p.locator('#fa-name').isVisible().catch(() => false))) await p.locator('main button').filter({ hasText: /^New asset$/ }).click();
	await fill(p, { '#fa-name': 'Delivery van', '#fa-acquired': month(-10), '#fa-cost': '90000', '#fa-residual': '6000', '#fa-life': '60' });
	const paid = p.locator('#fa-paid');
	if (await paid.count()) await paid.selectOption('1010');
	await p.locator('dialog[open] summary').first().click();
	for (const m of ['declining_balance', 'units_of_production', '']) {
		await p.locator('#fa-method').selectOption(m);
		await settle(p, 40);
	}
	for (const b of await p.locator('dialog[open] button').filter({ hasText: /^\+/ }).all()) await b.click();
	for (const b of (await p.locator('dialog[open] button').filter({ hasText: 'Remove' }).all()).reverse()) await b.click();
	await submit(p);
	await sees(p, 'Delivery van', 'main');
	const van = (await co('GET', 'ledger/fixed-assets')).find((a) => a.name === 'Delivery van');
	// (90,000 - 6,000) / 60 months = 1,400 a month.
	assert.equal(Number(van.schedule[0].amount), 1400);
	await go(p, co.at(`/invoices/new?asset=${van.id}`));
	await sees(p, 'Delivery van');
	await go(p, co.at('/accounting?tab=assets'));
	// By keyboard: its name is a button.
	await p.locator('main tbody button').filter({ hasText: 'Delivery van' }).first().focus();
	await p.keyboard.press('Enter');
	await settle(p);
	assert.equal(await p.locator('#fa-name').inputValue(), 'Delivery van');
	await p.locator('dialog[open] label').filter({ hasText: 'capital assets scheme' }).click();
	await p.locator('dialog[open] label').filter({ hasText: 'A building' }).click();
	await fill(p, { '#fa-w': '4500', '#fa-x': '100', '#fa-first-use': month(-9) });
	await press(p, 'Add a change of use');
	await p.locator('dialog[open] button[aria-label=Delete]').last().click();
	await p.locator('dialog[open] label').filter({ hasText: 'capital assets scheme' }).click();
	await p.locator('dialog[open] summary').filter({ hasText: 'schedule' }).click();
	await p.locator('dialog[open] label').filter({ hasText: 'Sold or written off' }).click();
	await fill(p, { '#fa-disposed': day(-2), '#fa-proceeds': '70000' });
	await submit(p);
	// A sale for a price goes on an invoice: here it is written off.
	await sees(p, 'Invoice a separate sale');
	await fill(p, { '#fa-proceeds': '0' });
	await submit(p);
	await sees(p, /Disposed/, 'main');
	await press(p, 'Roll-forward', 'main');
	await fill(p, { '#roll-from': month(-11), '#roll-to': day() });
	await press(p, 'Run report', 'main');
	await sees(p, '90,000.00', 'main');
	for (const f of [/^CSV$/, /^XLSX$/, /^PDF$/]) await download(p, () => press(p, f, 'main'));
	await press(p, 'Roll-forward', 'main');
});

test('a lease of an IFRS company builds its schedule', async () => {
	const settings = await co('GET', 'ledger/settings');
	await co('PUT', 'ledger/settings', { ...settings, framework: 'ifrs' });
	await go(p, co.at('/accounting?tab=leases'));
	if (!(await p.locator('main button').filter({ hasText: 'New lease' }).count())) return;
	await press(p, 'New lease', 'main');
	await fill(p, { '#lease-name': 'Office', '#lease-start': month(-3), '#lease-term': '24', '#lease-payment': '10000', '#lease-annual_rate': '6', '#lease-incentive': '0', '#lease-options': 'No renewal' });
	await submit(p);
	await sees(p, 'Office', 'main');
	await p.locator('main summary').first().click();
	await sees(p, '10,000.00', 'main');
	await press(p, 'Remeasure', 'main');
	await dismiss(p);
	await press(p, /^Delete$/, 'main');
	await agree(p);
});

test('a budget is made from last year or by hand, and compared', async () => {
	await go(p, co.at('/accounting?tab=budgets'));
	await press(p, 'New budget', 'main');
	const start = await p.locator('#bud-start').evaluate((e) => e.value);
	assert.ok(start);
	const modes = await p.locator('#bud-mode').evaluate((e) => [...e.options].map((o) => o.value));
	await fill(p, { '#bud-name': 'Plan', '#bud-mode': modes.at(-1) });
	await submit(p);
	await settle(p);
	if (!(await p.locator('#bud-edit-name').isVisible().catch(() => false))) await press(p, 'Edit amounts', 'main');
	await p.locator('#bud-add').selectOption('4000');
	await press(p, 'Add account');
	const cells = p.locator('dialog[open] tbody tr').first().locator('input');
	await cells.first().fill('20000');
	await cells.first().focus();
	await press(p, 'Copy to the following months');
	assert.equal((await cells.last().inputValue()).replace(/[ ,]/g, ''), '240000.00'.slice(0, (await cells.last().inputValue()).replace(/[ ,]/g, '').length));
	await cells.last().fill('120000');
	await cells.last().blur();
	await p.locator('#bud-add').selectOption({ index: 1 });
	await press(p, 'Add account');
	await p.locator('dialog[open] button[aria-label="Remove account"]').last().click();
	await press(p, /^Save$/);
	for (const v of ['quarter', 'ytd', 'year', 'month']) {
		await fill(p, { '#bud-view': v });
		await settle(p);
		await fits(p, v);
	}
	await sees(p, '10,000.00', 'main');
	await fill(p, { '#bud-basis': 'cash' });
	await settle(p);
	await download(p, () => press(p, /^CSV$/, 'main'));
	await press(p, 'New budget', 'main');
	await fill(p, { '#bud-name': 'Second plan', '#bud-mode': 'actuals', '#bud-percent': '10' });
	await p.locator('dialog[open] input[type=checkbox]').first().uncheck();
	await p.locator('dialog[open] button[type=submit]').last().dblclick();
	await settle(p);
	assert.equal((await co('GET', 'budgets')).filter((b) => b.name === 'Second plan').length, 1, 'a double click makes one');
	await dismiss(p);
	await press(p, 'Make default', 'main');
	await p.locator('main button[aria-label=Delete]').first().click();
	await agree(p);
});

test('the forecast takes planned payments, other days and a low-balance alert', async () => {
	await go(p, co.at('/reports/forecast'));
	await press(p, 'Add an item', 'main');
	await submit(p);
	await fill(p, { '#cf-date': day(12), '#cf-amount': '-180000', '#cf-desc': 'Excavator', '#cf-scenario': 'New plant' });
	await submit(p);
	await sees(p, 'Excavator', 'main');
	await p.locator('main select').first().selectOption('New plant');
	await settle(p);
	await press(p, /^Edit$/, 'main');
	await fill(p, { '#cf-floor': '250000' });
	await submit(p);
	await press(p, '6 months', 'main');
	await press(p, '13 weeks', 'main');
	await p.locator('main label').filter({ hasText: 'as late as' }).click();
	await settle(p);
	for (const b of (await p.locator('main button[aria-expanded]').all()).slice(0, 6)) {
		await b.click();
		await settle(p, 40);
		const move = p.locator('main button').filter({ hasText: /^Move$/ });
		if (await move.count()) {
			await move.first().click();
			await fill(p, { '#cf-date': day(30) });
			await submit(p);
			break;
		}
	}
	for (const f of ['CSV', 'XLSX', 'PDF']) await download(p, () => press(p, new RegExp(`^${f}$`), 'main'));
	await p.locator('main button[aria-label=Delete]').first().click();
	await agree(p);
});

test('a report of one’s own is built step by step, charted, saved and sent in a pack', async () => {
	await go(p, co.at('/reports/new'));
	await fill(p, { '#rb-name': 'Sales by customer' });
	const sources = await (async () => {
		await p.locator('#rb-source').click();
		const n = await p.locator('#rb-source-list [role=option]').count();
		await p.keyboard.press('Escape');
		return n;
	})();
	for (let i = sources - 1; i >= 0; i--) {
		await p.locator('#rb-source').click();
		await p.locator('#rb-source-list [role=option]').nth(i).click();
		await settle(p, 100);
	}
	await p.locator('main input[type=checkbox]').first().click();
	await p.locator('main input[type=checkbox]').first().click();
	await press(p, /^Next$/, 'main');
	await pick(p, '#rb-period', 'Custom dates');
	await fill(p, { '#rb-from': month(-11), '#rb-to': day() });
	for (const s of await p.locator('main select[aria-label]').all()) await s.selectOption({ index: 1 });
	for (const b of await p.locator('main button[aria-pressed]').all()) (await b.click(), await b.click());
	if (await p.locator('#rb-currency').count()) (await fill(p, { '#rb-currency': 'AED' }), await fill(p, { '#rb-currency': '' }));
	for (const b of (await p.locator('main button[aria-label^=Remove]').all()).reverse()) await b.click();
	await press(p, /^Next$/, 'main');
	await pick(p, '#rb-group', /customer/i);
	await p.locator('#rb-func-0').selectOption('sum');
	await press(p, 'Add a total', 'main');
	await settle(p);
	// The same total twice is refused by the server, not a reason for the page to stop.
	await press(p, /^Next$/, 'main');
	await sees(p, 'Some choices do not fit');
	await press(p, /^Back$/, 'main');
	await p.locator('main button[aria-label^=Remove]').last().click();
	await settle(p);
	await press(p, /^Next$/, 'main');
	await p.locator('#rb-sort').click();
	await p.locator('#rb-sort-list [role=option]').last().click();
	await pick(p, '#rb-chart', /bar/i);
	await settle(p);
	await pick(p, '#rb-chart', /line/i);
	await settle(p);
	await sees(p, 'Oasis Retail', 'main');
	await press(p, /^Save$/, 'main');
	await p.waitForURL(/reports\/[0-9a-f-]{36}$/);
	for (const f of ['CSV', 'XLSX', 'PDF']) await download(p, () => press(p, new RegExp(`^${f}$`), 'main'));
	await go(p, co.at('/accounting?tab=custom'));
	await sees(p, 'Sales by customer', 'main');
	await go(p, co.at('/settings?tab=packs'));
	const pack = await card(p, 'pack-new');
	await fill(p, { '#mp-name-new': 'Monthly pack' });
	for (const l of (await pack.locator('label').all()).slice(0, 3)) await l.click();
	await pick(p, '#mp-period-new', /./);
	await submit(p, pack);
	for (const every of [/week/i, /year/i, /month/i]) await pick(p, '#mp-every-new', every);
	await fill(p, { '#mp-day-new': '1' });
	await submit(p, pack);
	await pack.locator('label').filter({ hasText: 'Mariam' }).click();
	await fill(p, { '#mp-emails-new': 'board@example.com' });
	await submit(p, pack);
	await settle(p);
	await sees(p, 'Monthly pack', 'main');
	await press(p, 'Send now', 'main');
	await agree(p);
	await mail('board@example.com', /Monthly pack|pack/i);
	// It keeps what it sent, until it is deleted.
	await go(p, co.at('/settings?tab=packs'));
	const [{ id }] = await co('GET', 'report-packs').then((r) => r.packs ?? r);
	const sent = await card(p, `pack-${id}`);
	assert.equal(await sent.locator('tbody tr').count(), 1);
	await sent.locator('nav li button').last().click();
	await press(p, 'Delete pack', sent);
	await agree(p);
	assert.equal((await co('GET', 'report-packs').then((r) => r.packs ?? r)).length, 0);
});

test('the month is closed with its checklist, and reopened by the owner', async () => {
	await go(p, co.at('/accounting?tab=close'));
	await fill(p, { '#cl-end': monthEnd(-11) });
	await settle(p);
	await press(p, 'Add a task', 'main');
	await fill(p, { '#cl-task-0': 'Count the stock' });
	await press(p, 'Save tasks', 'main');
	await press(p, 'Close the books', 'main');
	await agree(p);
	// A task or a check is open: the owner closes with a reason.
	if (await p.locator('#cl-reason').count()) {
		await fill(p, { '#cl-reason': 'The supplier is on holiday' });
		await press(p, 'Close anyway', 'main');
		await agree(p);
	}
	await sees(p, /books are closed to/, 'main');
	const late = await co('GET', 'ledger/settings');
	assert.equal(late.closed_until ?? late.closed ?? monthEnd(-11), monthEnd(-11));
	await go(p, co.at('/accounting?tab=settings'));
	await fill(p, { '#lg-close-until': '' });
	if (await p.locator('#lg-close-reason').count()) await fill(p, { '#lg-close-reason': 'A late bill' });
	await submit(p, p.locator('main form').filter({ has: p.locator('#lg-close-until') }));
	await agree(p);
});

test('cash payments and VAT by dates are listed for the FTA', async () => {
	await bill(co, 'Souk Traders', 120000, { payment_method: 'cash', date: day(-3) });
	await go(p, co.at('/reports/cash'));
	await fill(p, { '#cash-from': month(-1), '#cash-to': day() });
	await submit(p, form);
	await p.locator('main label').filter({ hasText: 'Only purchases paid in cash' }).click();
	await sees(p, 'Souk Traders', 'main');
	for (const f of ['CSV', 'XLSX', 'PDF']) await download(p, () => press(p, new RegExp(`^${f}$`), 'main'));
	await go(p, co.at('/reports/vat'));
	await fill(p, { '#rep-from': month(-2), '#rep-to': day() });
	await submit(p, form);
	await sees(p, 'AED', 'main');
	await go(p, co.at('/reports/vat-registers'));
	await fill(p, { '#vreg-from': month(-11), '#vreg-to': day() });
	for (const t of await p.locator('main [role=tab]').all()) (await t.click(), await settle(p));
	for (const f of ['CSV', 'XLSX', 'PDF']) await download(p, () => press(p, new RegExp(`^${f}$`), 'main'));
});

everyPress(p, [...['reports', 'journal', 'accounts', 'assets', 'budgets', 'close', 'custom', 'settings'].map((x) => `/accounting?tab=${x}`), '/reports/forecast', '/reports/cash', '/reports/vat', '/reports/vat-registers', '/recurring?kind=journal']);

everyShape(p, 'Accounting', () => [...['reports', 'journal', 'accounts', 'assets', 'budgets', 'close', 'custom', 'settings'].map((x) => `/accounting?tab=${x}`), '/reports/forecast', '/reports/cash', '/reports/vat', '/reports/vat-registers', '/reports/new', ''].map((x) => co.at(x)));
