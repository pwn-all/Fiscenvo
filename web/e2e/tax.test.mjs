// Tax: a VAT return from open to filed, its payment, the FTA account and a disclosure; Corporate Tax with its schedules;
// excise with stamps; related parties; tax and VAT groups.
import { agree, assert, books, card, closed, company, confirm, contents, day, dismiss, download, everyControl, everyPress, everyShape, fill, fits, go, LOST, month, monthEnd, pick, press, sees, settle, signUp, submit, test, unfold, year } from './lib.mjs';
import { DUBAI, PDF, bill, business, contacts, invoice, line } from './seed.mjs';

const p = await signUp('Sara Haddad');
const co = await company(p);
const main = p.locator('main');
const dialog = p.locator('dialog[open]').last();
const form = p.locator('main form').first();
const who = await business(co);
// The last quarter that ended, and last year's Corporate Tax period.
const quarter = month(-((Number(day().slice(5, 7)) - 1) % 3) - 3);
const ct = `${year(-1)}-01-01`;
const check = async (kind, start, of = co) => {
	const all = async () => (await of('GET', `filings/${kind}/${start}`)).checklist.filter((c) => !c.confirmed_by);
	for (let n = (await all()).length; n > 0; n--) {
		await main.locator('button').filter({ hasText: /^Confirm$/ }).first().click();
		await fill(p, { '#confirm-note': 'Reviewed' });
		await submit(p);
	}
	assert.equal((await all()).length, 0);
};

test('a VAT return is adjusted, reviewed, approved and marked filed', async () => {
	await go(p, co.at('/tax'));
	await sees(p, 'VAT returns');
	await go(p, co.at(`/tax/vat/${quarter}`));
	const before = await co('GET', `filings/vat/${quarter}`);
	const net = Number(before.vat.payable);
	const box = main.locator('input[aria-label$=" 9"]').last();
	await box.fill('nonsense');
	await press(p, 'Save changes', 'main');
	assert.ok(await main.locator('[aria-invalid=true]').count());
	await box.fill('-100');
	await press(p, 'Add a correction', 'main');
	if (await p.locator('#vc-period-0').count()) {
		await fill(p, { '#vc-period-0': `${year(-1)}-01-01`, '#vc-box-0': '1b', '#vc-found-0': day(-1), '#vc-amount-0': '200', '#vc-vat-0': '10', '#vc-note-0': 'A till roll left out' });
		await fill(p, { '#fw-notes': 'Checked with the bank' });
		await press(p, 'Save changes', 'main');
		await main.locator('button').filter({ hasText: 'Remove' }).first().click();
	}
	if (await p.locator('#vbx-7-amount').count()) {
		await fill(p, { '#vbx-7-amount': '0', '#vbx-7-vat': '0', '#vbx-7-note': 'Nothing imported' });
		if (await p.locator('#vbx-2-amount').count()) await fill(p, { '#vbx-2-amount': '0', '#vbx-2-vat': '0' });
		if (await p.locator('#vbx-6-amount').count()) await fill(p, { '#vbx-6-amount': '0', '#vbx-6-vat': '0' });
	}
	await press(p, 'Save changes', 'main');
	const after = await co('GET', `filings/vat/${quarter}`);
	assert.equal(Number(after.vat.payable).toFixed(2), (net + 100).toFixed(2));
	await press(p, 'Request review', 'main');
	await check('vat', quarter);
	await main.locator('button').filter({ hasText: /^Undo$/ }).first().click();
	await settle(p);
	await check('vat', quarter);
	await press(p, /^Approve$/, 'main');
	await confirm(p);
	for (const f of ['JSON', 'CSV', 'XLSX', 'XML']) await download(p, () => press(p, f, 'main'));
	await press(p, 'Reopen', 'main');
	await confirm(p);
	await press(p, /^Approve$/, 'main');
	await confirm(p);
	await press(p, 'Mark as filed', 'main');
	await fill(p, { '#filed-ref': '', '#filed-at': '2020-01-01' });
	await submit(p);
	assert.ok(await p.locator('dialog[open] [role=alert]').count());
	await fill(p, { '#filed-ref': 'VAT-Q', '#filed-at': day() });
	await submit(p);
	assert.equal((await co('GET', `filings/vat/${quarter}`)).status, 'filed');
	if (await p.locator('#pay-amount').count()) {
		await fill(p, { '#pay-amount': '500', '#pay-date': day(), '#pay-ref': 'GIBAN-1' });
		await press(p, /^Record$/, 'main');
	}
	await press(p, 'Archive again', 'main');
	await main.locator('input[type=file][accept^=".xlsx"]').setInputFiles({ name: 'template.xlsx', mimeType: 'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet', buffer: Buffer.from('not a workbook') });
	await settle(p);
});

test('a filed return is corrected by a voluntary disclosure', async () => {
	await go(p, co.at(`/tax/vat/${quarter}`));
	await press(p, 'Prepare a voluntary disclosure', 'main');
	await p.waitForURL(/disclosures\/new/);
	await settle(p);
	await press(p, 'Save draft', 'main');
	assert.ok(await main.locator('[role=alert]').count());
	await fill(p, { '#vd-box-0': '1b', '#vd-amount-0': '300000', '#vd-tax-0': '15000', '#vd-note-0': 'A contract left out', '#vd-reason': 'An invoice was found in a drawer', '#vd-aware': day() });
	await press(p, 'Add a', 'main');
	const rows = main.locator('button').filter({ hasText: /^Remove$/ });
	if (await rows.count()) await rows.last().click();
	await press(p, 'Save draft', 'main');
	await p.waitForURL(/disclosures\/[0-9a-f-]{36}/);
	const id = /disclosures\/([0-9a-f-]{36})/.exec(p.url())[1];
	await sees(p, '15,000.00', 'main');
	for (const f of ['CSV', 'XLSX', 'PDF', 'JSON']) await download(p, () => press(p, new RegExp(`^${f}$`), 'main'));
	await press(p, /^Approve/, 'main');
	await agree(p);
	await main.locator('button.primary').last().click();
	await settle(p);
	if (await p.locator('#vd-ref').count()) {
		await fill(p, { '#vd-ref': 'VD-1' });
		await settle(p, 400);
		await p.locator('dialog[open] button.primary, dialog[open] button').last().click();
		await settle(p);
	}
	const d = await co('GET', `disclosures/${id}`);
	assert.ok(['approved', 'submitted'].includes(d.status), d.status);
	if (await p.locator('#vd-assessed-late').count()) {
		await fill(p, { '#vd-assessed-late': day() });
		await press(p, 'Record the assessment', 'main');
	}
	await go(p, co.at('/tax?tab=disclosures'));
	await sees(p, /15,000\.00|VAT/, 'main');
});

test('a disclosure someone changed meanwhile is shown again; one after an audit notice waits for the day of the assessment', async () => {
	const its = await company(p, { legal_name: 'Old Errors LLC', legal_id: '7654344', trn: '100321456900003' }, { vat_first_period_start: '2025-01-01' });
	const buyer = await its('POST', 'customers', { kind: 'business', name: 'Oasis Retail LLC', legal_name: 'Oasis Retail LLC', trn: '100765432100003', address: DUBAI });
	await invoice(its, buyer, [line('Fit-out', '50000')], { issue_date: '2025-02-10' });
	await bill(its, 'Slow Payer', 2000, { date: '2025-02-20', due_date: '2025-03-01', pay_later: true });
	const ret = 'filings/vat/2025-01-01';
	for (const c of (await its('GET', ret)).checklist) await its('POST', `${ret}/confirm`, { item: c.item });
	await its('POST', `${ret}/approve`, {});
	await its('POST', `${ret}/mark-filed`, { reference: 'VAT-OLD', filed_at: '2025-04-20' });
	await go(p, its.at('/tax/disclosures/new?kind=vat&start=2025-01-01'));
	await fill(p, { '#vd-box-0': '1b', '#vd-amount-0': '400000', '#vd-tax-0': '20000', '#vd-reason': 'Found by the inspector', '#vd-aware': '2026-02-01' });
	await main.locator('label').filter({ hasText: 'audit' }).locator('input[type=checkbox]').check();
	await press(p, 'Save draft', 'main');
	await p.waitForURL(/disclosures\/[0-9a-f-]{36}/);
	const id = /disclosures\/([0-9a-f-]{36})/.exec(p.url())[1];
	const d = await its('GET', `disclosures/${id}`);
	await its('PUT', `disclosures/${id}`, { rows: d.rows, reason: 'Found by a colleague', aware_on: d.aware_on, audit_notified: true, book_to: d.book_to, revision: d.revision });
	await press(p, /^Approve/, 'main');
	await agree(p);
	await sees(p, 'Found by a colleague', 'main');
	assert.equal((await its('GET', `disclosures/${id}`)).status, 'draft', 'what the screen did not show is not approved');
	await press(p, /^Approve/, 'main');
	await agree(p);
	await main.locator('button.primary').last().click();
	await fill(p, { '#vd-ref': 'VD-OLD', '#vd-on': '2026-02-10' });
	await settle(p, 400);
	await dialog.locator('button.primary').last().click();
	await settle(p);
	await fill(p, { '#vd-assessed-late': '2026-03-10' });
	await press(p, /^Record/, 'main');
	const done = await its('GET', `disclosures/${id}`);
	// Half of the 20,000, and 4% of it for each month or part from 28 April 2025 to 10 March 2026: eleven.
	assert.deepEqual([done.status, !!done.penalty.provisional, Number(done.penalty.amount)], ['submitted', false, 18800]);
	// A bill of 2,000 due on 1 March and never paid gives its 100 back in the quarter of 1 September; 250 of a new one are claimed.
	await bill(its, 'Fast Payer', 5000, { date: '2025-08-10' });
	await go(p, its.at('/tax/vat/2025-07-01'));
	await sees(p, 'Unpaid bills and cash payments', 'main');
	assert.equal(Number((await its('GET', 'filings/vat/2025-07-01')).vat.payable), -150);
	await main.locator('input[name=refund]').first().check({ force: true });
	await press(p, 'Save changes', 'main');
	await go(p, its.at('/tax/vat/2025-07-01'));
	assert.ok(await main.locator('input[name=refund]').first().isChecked());
});

test('sales billed before a registration are declared: one with its VAT inside the price, one outside the scope', async () => {
	const late = await company(p, { legal_name: 'Late Register LLC', legal_id: '7654355', vat_registered: false, trn: undefined, tin: '1003214567' }, null);
	const buyer = await late('POST', 'customers', { kind: 'business', name: 'Oasis Retail LLC', legal_name: 'Oasis Retail LLC', trn: '100765432100003', legal_id: 'CN-55', legal_id_type: 'TL', legal_id_authority: 'DET', address: DUBAI });
	const on = (d) => month(-4).slice(0, 8) + d;
	const sell = (text, price, date) => invoice(late, buyer, [line(text, price, '1', { tax_category: 'O' })], { issue_date: date });
	const [taxed, other] = [await sell('Fit-out', '10500', on('10')), await sell('Work abroad', '2000', on('20'))];
	const { profile } = await late('GET', '');
	await late('PUT', '', { profile: { ...profile, vat_registered: true, trn: '100321456700003' } });
	await late('PUT', 'tax-settings', { vat_period_months: 3, vat_first_period_start: month(-4), vat_first_period_end: monthEnd(-2), ct_year_end_month: 12 });
	await go(p, late.at(`/tax/vat/${month(-4)}`));
	await sees(p, 'Sales billed before you were registered', 'main');
	await fill(p, { [`#urs-${taxed.id}`]: 'the price includes the VAT', [`#urs-${other.id}`]: 'Outside the scope of VAT' });
	await press(p, 'Declare them', 'main');
	await confirm(p);
	await main.locator('#sales-before-registration').waitFor({ state: 'detached' });
	const { boxes } = (await late('GET', `filings/vat/${month(-4)}`)).vat;
	const box = boxes.find((b) => b.box === '1b' || b.id === '1b');
	assert.deepEqual([Number(box.amount), Number(box.vat)], [10000, 500]);
});

let moved;
test('the return of the period a company moved in takes the figures of its previous app', async () => {
	const its = await company(p, { legal_name: 'Moved House LLC', legal_id: '7654366', trn: '100321456800003' });
	const cut = new Date(Date.parse(quarter) + 44 * 86400_000).toISOString().slice(0, 10);
	moved = its.id;
	await its('POST', 'ledger/journals', { date: cut, memo: 'Opening balances', lines: [{ account: '1100', debit: '1000' }, { account: '3000', credit: '1000' }] });
	await go(p, its.at(`/tax/vat/${quarter}`));
	const own = main.locator('#previous-app');
	await sees(p, 'From your previous app', own);
	await own.locator('input[type=checkbox]').check();
	assert.equal(await own.locator('table').count(), 0);
	await own.locator('input[type=checkbox]').uncheck();
	const [amount, vat] = await own.locator('tr').filter({ hasText: /^\s*1b/ }).locator('input').all();
	await amount.fill('100000');
	await vat.fill('5000');
	await press(p, 'Save changes', 'main');
	await go(p, its.at(`/tax/vat/${quarter}`));
	assert.equal(Number(await vat.inputValue()), 5000);
	assert.equal(Number((await its('GET', `filings/vat/${quarter}`)).vat.payable), 5000);
	await fits(p);
});

test('a filed mark is corrected, and taken back when it was set by mistake', async () => {
	const its = books(p, moved);
	const ret = `filings/vat/${quarter}`;
	for (const c of (await its('GET', ret)).checklist) await its('POST', `${ret}/confirm`, { item: c.item });
	await go(p, its.at(`/tax/vat/${quarter}`));
	await press(p, /^Approve$/, 'main');
	await confirm(p);
	await press(p, 'Mark as filed', 'main');
	await fill(p, { '#filed-ref': 'VAT-1', '#filed-at': day() });
	await submit(p);
	await press(p, 'Correct reference or date', 'main');
	await fill(p, { '#fix-ref': '', '#fix-at': '2020-01-01' });
	await submit(p);
	assert.equal(await p.locator('dialog[open] [aria-invalid=true]').count(), 3);
	await fill(p, { '#fix-ref': 'VAT-2', '#fix-at': day(), '#fix-reason': 'A digit was wrong' });
	await submit(p);
	assert.equal((await its('GET', ret)).filing.reference, 'VAT-2');
	// A payment recorded against it goes first.
	await fill(p, { '#pay-amount': '500', '#pay-date': day(), '#pay-ref': 'GIBAN-7' });
	await press(p, /^Record$/, 'main');
	await press(p, 'Take back', 'main');
	await confirm(p, 'It was not sent');
	await sees(p, 'GIBAN-7', main.locator('.hung'));
	await go(p, its.at('/tax?tab=account'));
	await main.locator('button').filter({ hasText: /^Remove$/ }).first().click();
	await agree(p);
	await go(p, its.at(`/tax/vat/${quarter}`));
	await press(p, 'Take back', 'main');
	await confirm(p, 'It was not sent');
	assert.equal((await its('GET', ret)).status, 'approved');
	await sees(p, 'It was not sent', 'main');
});

test('the FTA account takes payments, a credit brought in and a refund', async () => {
	await go(p, co.at('/tax?tab=account'));
	const entry = async (what, fields) => {
		await press(p, /^Record$/, 'main');
		await fill(p, { '#fa-entry': what });
		await settle(p, 60);
		await fill(p, fields);
		await p.locator('dialog[open] button.primary').click();
		await settle(p);
		await agree(p); // a date more than a year ago
		const refused = await p.locator('dialog[open]').count();
		if (refused) await dismiss(p);
		return !refused;
	};
	const kinds = await (async () => {
		await press(p, /^Record$/, 'main');
		const all = await p.locator('#fa-entry').evaluate((e) => [...e.options].map((o) => o.value));
		for (const k of all) (await fill(p, { '#fa-entry': k }), await settle(p, 40));
		await dismiss(p);
		return all;
	})();
	assert.ok(kinds.includes('payment') && kinds.includes('opening'));
	assert.ok(await entry('opening', { '#fa-origin': `${year(-2)}-12-31`, '#fa-date': `${year(-1)}-01-01`, '#fa-amount': '2000', '#fa-ref': 'Credit' }));
	await entry('payment', { '#fa-date': day(), '#fa-amount': '100', '#fa-ref': 'GIBAN-2' });
	await sees(p, '2,000.00', 'main');
	const refund = kinds.find((k) => /refund_(claimed|applied|requested|application)/.test(k)) ?? kinds.find((k) => /refund/.test(k));
	await entry(refund, { '#fa-date': day(), '#fa-amount': '300' });
	await main.locator('button').filter({ hasText: /^Remove$/ }).first().click();
	await settle(p);
	await agree(p);
	await go(p, co.at('/tax?tab=archive'));
	await sees(p, /VAT|archive/i, 'main');
});

test('the FTA audit file is checked, sealed and read back', async () => {
	await go(p, co.at('/tax'));
	await fill(p, { '#faf-from': month(-3), '#faf-to': monthEnd(-1) });
	await press(p, /^Check$/, 'main');
	await sees(p, /VAT/, 'main');
	const faf = await download(p, () => press(p, 'Download FAF', 'main'));
	const file = { name: faf.suggestedFilename(), mimeType: 'text/csv', buffer: await contents(faf) };
	await press(p, 'Download the seal', 'main');
	await download(p, () => press(p, 'Master files', 'main'));
	const files = main.locator('input[type=file]');
	if (await files.count()) await files.last().setInputFiles(file);
	await settle(p);
});

let person;
test('the Corporate Tax return: profile, adjustments, participations, foreign tax, errors, audit, approval', async () => {
	await go(p, co.at('/settings?tab=tax'));
	await p.locator('main label').filter({ hasText: 'multinational group' }).click();
	await fill(p, { '#ctp-mne-rev': '1000000' });
	await p.locator('main label').filter({ hasText: 'multinational group' }).click();
	await p.locator('main label').filter({ hasText: 'Exempt Person' }).click();
	await p.locator('#ctp-ex-cat').selectOption({ index: 1 });
	await p.locator('main label').filter({ hasText: 'Exempt Person' }).click();
	await press(p, 'Add a loss', 'main');
	await fill(p, { '#ctp-loss-end-0': `${year(-2)}-12-31`, '#ctp-loss-amt-0': '50000' });
	await press(p, 'Add a period', 'main');
	await fill(p, { '#ctp-h-start-0': `${year(-2)}-01-01`, '#ctp-h-end-0': `${year(-2)}-12-31`, '#ctp-h-rev-0': '4000000' });
	for (const pickOne of ['#ctp-int-acc', '#ctp-real-acc']) if (await p.locator(pickOne).count()) await p.locator(pickOne).selectOption({ index: 1 });
	await submit(p, p.locator('main form').filter({ has: p.locator('#ctp-entity') }));
	await press(p, 'Add a participation', 'main');
	await fill(p, { '#pt-name': 'Falcon GmbH', '#pt-country': 'DE', '#pt-pct': '25', '#pt-cost': '400000', '#pt-acq': `${year(-3)}-01-01`, '#pt-rate': '15' });
	for (const l of ['12 months', 'at least 5%', 'at most 50%']) await p.locator('dialog[open] label').filter({ hasText: l }).first().click();
	await submit(p);
	assert.equal(await p.locator('dialog[open]').count(), 0);
	await go(p, co.at(`/tax/ct/${ct}`));
	await press(p, 'Cash', main.locator('[role=tablist], .tabs, main').first());
	await main.locator('[role=tab]').first().click();
	await settle(p);
	for (const f of (await main.locator('input[id^=ct-]:not([type=radio])').all()).slice(0, 3)) await f.fill('1000');
	await press(p, 'Add income', 'main');
	await p.locator('#ctp-pi-p-0').selectOption({ index: 1 });
	await p.locator('#ctp-pi-k-0').selectOption({ index: 1 });
	await fill(p, { '#ctp-pi-d-0': `${year(-1)}-06-01`, '#ctp-pi-a-0': '30000' });
	await press(p, 'Add a source', 'main');
	await fill(p, { '#ftc-c-0': 'DE', '#ftc-i-0': '20000', '#ftc-t-0': '1500', '#ftc-e-0': 'Assessment 2025' });
	await press(p, 'Add an error', 'main');
	await fill(p, { '#cte-period-0': `${year(-2)}-01-01`, '#cte-increase-0': '500', '#cte-desc-0': 'Late invoice' });
	await press(p, 'Remove', main.locator('section').filter({ has: p.locator('#cte-period-0') }));
	await p.locator('input[name=ct-audited]').first().check({ force: true });
	await settle(p);
	if (await p.locator('#ct-opinion').count()) (await p.locator('#ct-opinion').selectOption({ index: 1 }), await fill(p, { '#ct-auditor': 'KP Auditors' }));
	await press(p, 'Save changes', 'main');
	const f = await co('GET', `filings/ct/${ct}`);
	assert.equal(f.ct.inputs.audited, true);
	await check('ct', ct);
	await press(p, /^Approve$/, 'main');
	await confirm(p);
	for (const x of ['Export JSON', 'Export CSV']) await download(p, () => press(p, x, 'main'));
	for (const x of await main.locator('button').filter({ hasText: /^(XLSX|PDF)$/ }).all()) await download(p, () => x.click());
	await press(p, 'Mark as filed', 'main');
	await fill(p, { '#filed-ref': 'CT-1', '#filed-at': day() });
	await submit(p);
	assert.equal((await co('GET', `filings/ct/${ct}`)).status, 'filed');
	await go(p, co.at(`/tax/disclosures/new?kind=ct&start=${ct}`));
	await fill(p, { '#vd-amount-0': '100000', '#vd-reason': 'Costs booked twice', '#vd-aware': day() });
	await press(p, 'Save draft', 'main');
	await p.waitForURL(/disclosures\/[0-9a-f-]{36}/);
	await press(p, 'Delete draft', 'main');
	await agree(p);
});

test('related parties are named and their dealings priced', async () => {
	await go(p, co.at('/tax?tab=related'));
	await press(p, 'Add a counterparty', 'main');
	await submit(p);
	await fill(p, { '#rp-name': 'Al Noor Holding', '#rp-trn': '100999888700003', '#rp-country': 'AE' });
	await p.locator('dialog[open] label').filter({ hasText: 'Connected Person (Art. 36)' }).click();
	await settle(p, 60);
	const boxes = p.locator('dialog[open] input[type=checkbox]');
	if (!(await boxes.first().isChecked())) await boxes.first().click();
	await p.locator('#rp-basis').selectOption({ index: 2 });
	await submit(p);
	await closed(p);
	await sees(p, 'Al Noor Holding', 'main');
	await p.locator('#tp-period').selectOption({ index: 0 });
	await settle(p);
	if (await p.locator('#tpm-party').count()) {
		await p.locator('#tpm-party').selectOption({ index: 1 });
		await p.locator('#tpm-type').selectOption({ index: 1 });
		await fill(p, { '#tpm-dir': 'expenditure', '#tpm-amount': '600000', '#tpm-desc': 'Management fee' });
		await press(p, 'Add a transaction', 'main');
		await sees(p, '600,000.00', 'main');
		await main.locator('button').filter({ hasText: 'Market value' }).first().click();
		await settle(p);
		const inputs = p.locator('dialog[open] input[inputmode=decimal]');
		for (let i = 0; i < (await inputs.count()); i++) await inputs.nth(i).fill('500000');
		for (const s of await p.locator('dialog[open] select').all()) await s.selectOption({ index: 1 });
		for (const s of await p.locator('dialog[open] textarea').all()) await s.fill('Benchmark of three offers');
		await submit(p);
		await dismiss(p);
	}
	for (const f of await main.locator('button').filter({ hasText: /(CSV|XLSX|PDF)$/ }).all()) await download(p, () => f.click());
	person = true;
	await main.locator('button[aria-label=Edit]').first().click();
	await fill(p, { '#rp-name': 'Al Noor Holding LLC' });
	await submit(p);
	// A customer who is a related party: its invoices are listed by themselves and can be typed by hand.
	await press(p, 'Add a counterparty', 'main');
	await fill(p, { '#rp-customer': who.oasis.id });
	assert.equal(await p.locator('#rp-name').inputValue(), 'Oasis Retail LLC');
	await p.locator('#rp-basis').selectOption({ index: 1 });
	await submit(p);
	await sees(p, 'Oasis Retail LLC', 'main');
	await main.locator('button[aria-label=Delete]').first().click();
	await agree(p);
});

test('an excise registrant records its goods, stamps and return', async () => {
	await go(p, co.at('/tax?tab=excise'));
	const excise = await card(p, 'excise');
	await excise.locator('input[type=checkbox]').first().check();
	await fill(p, { '#ex-trn': '100123456700011', '#ex-from': `${year(-1)}-01-01` });
	await submit(p, excise);
	for (const l of await excise.locator('label').all()) await l.click();
	await submit(p, excise);
	await excise.locator('input[type=checkbox]').first().check();
	await submit(p, excise);
	await submit(p, excise);
	assert.equal((await co('GET', 'excise/settings')).registered, true);
	// The item says what the tax of its kind is worked out from.
	await go(p, co.at('/items'));
	await press(p, 'New item', 'main');
	await fill(p, { '#it-name': 'Rose lemonade', '#it-type': 'G', '#it-hs': '220210', '#it-price': '9' });
	await unfold(p);
	await dialog.locator('label').filter({ hasText: 'These are excise goods' }).locator('input').check();
	for (const kind of ['Cigarettes', 'Other tobacco', 'Liquids for electronic', 'Energy drinks', 'Sweetened drinks']) (await pick(p, '#it-ex-cat', kind), await settle(p, 40));
	await fill(p, { '#it-ex-drp': '9', '#it-ex-vol': '0.33', '#it-ex-sugar': '30' });
	await submit(p);
	const sweet = (await co('GET', 'items')).find((i) => i.name === 'Rose lemonade');
	assert.deepEqual([sweet.excise.category, Number(sweet.excise.sugar_g)], ['sweetened', 30]);
	const drink = await co('POST', 'items', { name: 'Volt Energy', sku: 'VOLT', item_type: 'G', unit_code: 'H87', tax_category: 'S', currency: 'AED', hs_code: '220210', price: '12', cost: '4', track_stock: true,
		excise: { category: 'energy', retail_price: '10', stamps: true } });
	await go(p, co.at('/tax?tab=excise'));
	if (drink) {
		// Not in last year, whose books an earlier test has closed.
		await co('POST', `items/${drink.id}/movements`, { kind: 'opening', date: [day(-60), `${year()}-01-01`].sort()[1], quantity: '100', unit_cost: '4' });
		const start = main.locator('button').filter({ hasText: 'Record stamps' });
		if (await start.count()) {
			await go(p, co.at('/tax?tab=excise'));
			await press(p, 'Record stamps', 'main');
			await pick(p, '#st-item', 'Volt Energy');
			await fill(p, { '#st-first': 'AE0001', '#st-last': 'AE0100', '#st-order': 'ORD-1', '#st-date': day(-5), '#st-cost': '20' });
			await submit(p, main.locator('form').filter({ has: p.locator('#st-item') }));
			await fill(p, { 'main input[type=search]': 'AE0001' });
			await main.locator('button').filter({ hasText: /^Search$/ }).first().click();
			await settle(p);
		}
	}
	const start = month(-1);
	await go(p, co.at(`/tax/excise/${start}`));
	await sees(p, 'TRN 100123456700011', 'main');
	for (const t of await main.locator('[role=tab]').all()) (await t.click(), await settle(p, 40));
	await main.locator('input[aria-label="Tax 7"]').fill('10');
	await press(p, 'Add a product', 'main');
	if (await p.locator('#stock-date-0').count()) {
		await fill(p, { '#stock-date-0': start, '#stock-old-0': '1', '#stock-excluded-0': '0', '#stock-note-0': 'Counted by hand' });
		await main.locator('button').filter({ hasText: /^Delete$/ }).last().click();
		assert.equal(await p.locator('#stock-date-0').count(), 0);
	}
	await press(p, 'Save changes', 'main');
	await check('excise', start);
	await press(p, /^Approve$/, 'main');
	await agree(p);
	await download(p, () => press(p, /^PDF$/, 'main'));
});

test('a free zone company answers for its 0% income', async () => {
	const zone = await company(p, { legal_name: 'Falcon Free Zone FZE', legal_form: 'free_zone_establishment', legal_id: '99887', trn: '100777666500003' });
	const w = await contacts(zone);
	for (const n of [40000, 90000]) await invoice(zone, w.bavaria, [line('Commodity trade', String(n), '1', { tax_category: 'Z' })], { issue_date: `${year(-1)}-06-10`, due_date: `${year(-1)}-07-10`, transaction_flags: '00000001' });
	await invoice(zone, w.oasis, [line('Advice', '20000')], { issue_date: `${year(-1)}-07-10`, due_date: `${year(-1)}-08-10` });
	await go(p, zone.at('/settings?tab=tax'));
	await p.locator('main label').filter({ hasText: /^Qualifying Free Zone Person/ }).click();
	await settle(p);
	await p.locator('main form').filter({ has: p.locator('#ctp-entity') }).locator('input[type=checkbox]').nth(7).check();
	for (const l of (await p.locator('main label').filter({ hasText: /trading of qualifying|holding of shares|treasury|manufactur/i }).all()).slice(0, 2)) await l.click();
	await submit(p, p.locator('main form').filter({ has: p.locator('#ctp-entity') }));
	const saved = await zone('GET', 'ct-profile');
	assert.equal(saved.qualifying_free_zone, true);
	await go(p, zone.at(`/tax/ct/${ct}`));
	for (const r of await main.locator('input[type=radio][name^=qz-]').all()) (await r.check({ force: true }), await settle(p));
	// One answer after another, faster than they are saved: all are kept.
	const met = await main.locator('.cond label:first-child input[type=radio]').all();
	for (const r of met) await r.check({ force: true });
	await settle(p, 500);
	assert.equal(await p.locator('.toast.err').count(), 0);
	await go(p, zone.at(`/tax/ct/${ct}`));
	assert.equal(await main.locator('.cond label:first-child input[type=radio]:checked').count(), met.length);
	const add = main.locator('button').filter({ hasText: /Qualifying IP|Add an? (IP|asset)|intellectual/i });
	if (await add.count()) {
		await add.first().click();
		await fill(p, { '#ip-n-0': 'Patent', '#ip-i-0': '10000', '#ip-q-0': '5000', '#ip-o-0': '8000' });
	}
	for (const s of (await main.locator('select:visible').all()).slice(0, 12)) {
		const options = await s.evaluate((e) => [...e.options].map((o) => o.value));
		await s.selectOption(options[1] ?? options[0]);
		await settle(p, 60);
	}
	// Standing rules classify the documents to come; a rule goes as it came.
	for (const by of ['item_type', 'account', 'customer']) {
		await fill(p, { '#qz-by': by });
		await settle(p, 60);
		await p.locator('#qz-key').selectOption({ index: 1 });
		await fill(p, { '#qz-class': 'non_qualifying' });
		await press(p, 'Add a rule', 'main');
	}
	assert.equal((await zone('GET', 'ct-profile')).qfzp_rules.length, 3);
	await main.locator('li.rule button[aria-label=Delete]').first().click();
	await settle(p);
	assert.equal((await zone('GET', 'ct-profile')).qfzp_rules.length, 2);
	if (await p.locator('#qz-opex').count()) await fill(p, { '#qz-opex': '50000', '#qz-capex': '10000' });
	await press(p, 'Save changes', 'main');
	for (const b of (await main.locator('button').filter({ hasText: /^Evidence/ }).all())) await download(p, () => b.click());
	await fits(p);
	await everyControl(p, zone.at(`/tax/ct/${ct}`), { inline: true });
});

test('companies form a group: consolidation, a VAT group, a tax group and its filed return', async () => {
	const east = await company(p, { legal_name: 'Falcon East LLC', legal_id: '55001', trn: '100555444300003' });
	const west = await company(p, { legal_name: 'Falcon West LLC', legal_id: '55002', trn: '100555444400003' });
	const buyer = await east('POST', 'customers', { kind: 'business', name: 'Falcon West LLC', legal_name: 'Falcon West LLC', trn: '100555444400003', address: DUBAI });
	await invoice(east, buyer, [line('Management', '100000')], { issue_date: `${year(-1)}-05-10`, due_date: `${year(-1)}-06-10` });
	const out = await east('POST', 'customers', { kind: 'business', name: 'Oasis', legal_name: 'Oasis LLC', trn: '100765432100003', address: DUBAI });
	await invoice(east, out, [line('Consultancy', '900000')], { issue_date: `${year(-1)}-05-11`, due_date: `${year(-1)}-06-10` });
	await bill(west, 'Consultant', 200000, { date: `${year(-1)}-05-20` });
	await go(p, east.at('/tax/group'));
	await sees(p, 'Create a group of your companies first', 'main');
	await go(p, east.at('/group'));
	await press(p, 'New group', 'main');
	await submit(p);
	await fill(p, { '#grp-name': 'Falcon Group' });
	for (const l of await p.locator('dialog[open] label').filter({ has: p.locator('input[type=checkbox]') }).all()) await l.locator('input').setChecked(/Falcon (East|West) LLC/.test(await l.innerText()));
	await submit(p);
	await fill(p, { '#grp-from': ct, '#grp-to': `${year(-1)}-12-31` });
	await settle(p);
	await sees(p, '900,000.00', 'main');
	for (const t of await main.locator('[role=tab]').all()) (await t.click(), await settle(p));
	await fill(p, { '#grp-basis': 'cash' });
	await settle(p);
	await download(p, () => press(p, /^CSV$/, 'main'));
	await press(p, 'Edit group', 'main');
	await fill(p, { '#grp-name': 'Falcon Family' });
	await submit(p);
	const vat = p.locator('section[aria-labelledby$="-title"]').filter({ has: p.locator('button[aria-expanded]') }).first();
	await vat.locator('button[aria-expanded]').click();
	await settle(p, 250);
	if (await p.locator('#vg-rep').count()) {
		await fill(p, { '#vg-trn': '100444444400003' });
		await vat.locator('button').filter({ hasText: /^Next$/ }).first().click();
		await fill(p, { '#vg-join-0': `${year()}-01-01`, '#vg-join-1': `${year()}-01-01` });
		await main.locator('button').filter({ hasText: /^Save$/ }).first().click();
		await settle(p);
		await agree(p);
	}
	await go(p, west.at('/settings?tab=tax'));
	const lent = main.locator('section').filter({ has: p.getByRole('heading', { name: 'VAT group return' }) }).locator('input[type=checkbox]');
	await lent.check();
	await sees(p, 'The representative can now prepare the group return.');
	await lent.uncheck();
	await sees(p, 'Access for the group return ended.');
	await go(p, east.at('/group'));
	await main.locator('#intercompany summary').click();
	await settle(p);
	await main.locator('button').filter({ hasText: 'Create purchase draft' }).first().click();
	await settle(p);
	// Losses move between the two while there is no Tax Group.
	await go(p, east.at('/tax/group'));
	await fill(p, { '#lt-start': ct });
	await settle(p);
	await fill(p, { '#lt-from': west.id, '#lt-to': east.id, '#lt-amount': '50000' });
	await press(p, /^Transfer$/, 'main');
	assert.ok(await main.locator('[id^=lt-][aria-invalid=true]').count(), 'what the law asks for is asked');
	await fill(p, { '#lt-from': west.id, '#lt-to': east.id, '#lt-amount': '50000', '#lt-owner': 'Yousef Al Falcon', '#lt-since': `${year(-3)}-01-01`, '#lt-own': '100' });
	await main.locator('form label').last().click();
	await press(p, /^Transfer$/, 'main');
	await sees(p, '50,000.00', 'main');
	await press(p, 'Take back', 'main');
	await agree(p);
	// Half owned is no Tax Group; the losses of before could not be read, so saving asks; and what was set up is taken away again.
	const losses = /\/pre-grouping\?/;
	const down = (r) => r.abort();
	await p.route(losses, down);
	await press(p, 'Set up the Tax Group', 'main');
	await fill(p, { '#tg-parent': east.id });
	await press(p, /^Next$/, 'main');
	await fill(p, { [`[id="tg-own-${west.id}"]`]: '50' });
	await press(p, /^Next$/, 'main');
	await fill(p, { '#tg-from': ct });
	await press(p, 'Save the Tax Group', 'main');
	await agree(p);
	assert.equal(await p.locator(`[id="tg-own-${west.id}"]`).getAttribute('aria-invalid'), 'true');
	await p.unroute(losses, down);
	await fill(p, { [`[id="tg-own-${west.id}"]`]: '100' });
	await press(p, /^Next$/, 'main');
	await press(p, 'Save the Tax Group', 'main');
	await agree(p);
	await settle(p, 400);
	const unplug = (r) => r.abort();
	await p.route(/\/tax-group$/, unplug);
	await press(p, 'Remove the Tax Group', 'main');
	await agree(p);
	await sees(p, LOST);
	await p.unroute(/\/tax-group$/, unplug);
	await press(p, 'Remove the Tax Group', 'main');
	await agree(p);
	await sees(p, 'This group is not a Tax Group yet', 'main');
	await press(p, 'Set up the Tax Group', 'main');
	await fill(p, { '#tg-parent': east.id });
	await press(p, /^Next$/, 'main');
	// Both companies of the group are in; a third is taken in and out again.
	const third = main.locator('label').filter({ hasText: 'Falcon Free Zone FZE' }).locator('input');
	await third.check();
	await third.uncheck();
	await fill(p, { [`[id="tg-own-${west.id}"]`]: '100', [`[id="tg-pre-${west.id}"]`]: '1000' });
	await press(p, /^Next$/, 'main');
	await fill(p, { '#tg-from': ct });
	if (await p.locator('#tg-election').count()) {
		await p.locator('#tg-election').selectOption({ index: 1 });
		await p.locator('#tg-election').selectOption({ index: 0 });
	}
	await press(p, 'Save the Tax Group', 'main');
	await settle(p, 400);
	if (await p.locator('#tg-period').count()) await p.locator('#tg-period').selectOption(ct);
	await settle(p);
	await sees(p, 'Falcon West LLC', 'main');
	for (const f of ['CSV', 'XLSX', 'PDF']) await download(p, () => press(p, new RegExp(`^${f}$`), 'main'));
	// Someone moves the group's books meanwhile: what this page shows is not marked filed.
	await bill(west, 'Late consultant', 1000, { date: `${year(-1)}-06-20` });
	await press(p, 'Mark as filed', 'main');
	await fill(p, { '#tg-filed-on': day(), '#tg-filed-ref': 'CT-STALE' });
	await submit(p);
	await dismiss(p);
	await go(p, east.at('/tax/group'));
	if (await p.locator('#tg-period').count()) await p.locator('#tg-period').selectOption(ct);
	await settle(p);
	await press(p, 'Mark as filed', 'main');
	await fill(p, { '#tg-filed-on': day(), '#tg-filed-ref': 'CT-WRONG' });
	await submit(p);
	await press(p, /^Take back$/, 'main');
	await agree(p);
	await press(p, 'Mark as filed', 'main');
	await fill(p, { '#tg-filed-on': day(), '#tg-filed-ref': 'CT-GRP' });
	await submit(p);
	await press(p, 'Prepare a voluntary disclosure', 'main');
	await fill(p, { '#tgvd-amount-0': '400000', '#tgvd-note-0': 'Sale left out', '#tgvd-reason': 'Booked to the wrong member', '#tgvd-aware': day() });
	await submit(p);
	if (await p.locator('#tgvd-ref').count()) {
		await fill(p, { '#tgvd-ref': 'VD-GRP', '#tgvd-on': day() });
		await submit(p);
		if (await p.locator('dialog[open]').count()) await submit(p);
	}
	await dismiss(p);
	await go(p, east.at('/tax/group'));
	await everyShapeOnce([east.at('/group'), east.at('/tax/group')]);
});

async function everyShapeOnce(paths) {
	await p.setViewportSize({ width: 390, height: 844 });
	for (const x of paths) (await go(p, x), await fits(p, x));
	await p.setViewportSize({ width: 1440, height: 1000 });
}

const older = month(-((Number(day().slice(5, 7)) - 1) % 3) - 6);
everyPress(p, ['/tax', '/tax?tab=account', '/tax?tab=disclosures', '/tax?tab=archive', '/tax?tab=related', '/tax?tab=excise', `/tax/vat/${older}`, `/tax/ct/${year()}-01-01`]);
everyPress(p, ['/settings?tab=tax'], { inline: true });

everyShape(p, 'Tax', () => ['', '?tab=account', '?tab=disclosures', '?tab=archive', '?tab=related', '?tab=excise', `/vat/${quarter}`, `/ct/${ct}`, `/disclosures/new?kind=vat&start=${quarter}`, '/group'].map((x) => co.at(`/tax${x}`)));
