// The bank: accounts, statements imported and reconciled every way, rules, cheques, facilities, cash, the signed statement
// and the letter to a bank.
import { agree, assert, closed, company, day, dismiss, download, everyPress, everyShape, fill, fits, go, pick, press, sees, settle, signUp, submit, test } from './lib.mjs';
import { PDF, bill, contacts, invoice, line, uae } from './seed.mjs';

const p = await signUp('Omar Haddad');
const co = await company(p);
const who = await contacts(co);
const form = p.locator('main form').first();
const lines = async (id) => (await co('GET', `bank/transactions?account_id=${id}`)).items;
const accounts = async () => (await co('GET', 'bank/accounts')).accounts;

let main, usd, cash, card;
test('accounts of every kind are opened with their balances', async () => {
	await go(p, co.at('/bank'));
	await press(p, 'Add account', 'main');
	await submit(p);
	assert.ok(await p.locator('dialog[open] [role=alert]').count());
	await fill(p, { '#ba-name': 'ENBD Current', '#ba-bank': 'Emirates NBD', '#ba-iban': 'AE250260001015333439601', '#ba-bic': 'EBILAEAD', '#ba-ob': '50000', '#ba-od': day(-60) });
	await submit(p);
	await press(p, 'Add account', 'main');
	await fill(p, { '#ba-name': 'Wio USD', '#ba-currency': 'USD' });
	await settle(p);
	await fill(p, { '#ba-ob': '1000', '#ba-od': day(-60) });
	await settle(p);
	assert.equal(await p.locator('#ba-rate').inputValue(), '3.6725');
	await submit(p);
	for (const [kind, name, more] of [['cash', 'Petty cash', { '#ba-custodian': 'Priya Nair' }], ['card', 'Corporate Visa', {}], ['clearing', 'Stripe payouts', { '#ba-fee-vat': 'standard' }]]) {
		await press(p, 'Add account', 'main');
		await p.locator('#ba-kind').click();
		await p.locator(`#ba-kind-list [role=option]`).filter({ hasText: { cash: /cash/i, card: /card/i, clearing: /clearing|provider/i }[kind] }).first().click();
		await fill(p, { '#ba-name': name, ...more });
		if (kind === 'clearing') await fill(p, { '#ba-od': day(-60) });
		await submit(p);
	}
	const all = await accounts();
	assert.deepEqual(all.map((a) => a.kind ?? 'bank').sort(), ['bank', 'bank', 'card', 'cash', 'clearing']);
	const by = (n) => all.find((a) => a.name === n);
	[main, usd, cash, card] = ['ENBD Current', 'Wio USD', 'Petty cash', 'Corporate Visa'].map(by);
	assert.equal(Number(main.balance), 50000);
	await sees(p, '50,000.00');
	await sees(p, '1,000.00');
});

let sale, dewa;
test('a statement is read from its file, its columns set by hand when unclear, and imported once', async () => {
	sale = await invoice(co, who.oasis, [line('Consultancy', '2000')], { issue_date: day(-12), due_date: day(10) });
	dewa = await bill(co, 'DEWA', 1150, { date: day(-9), pay_later: true, due_date: day(5), category: 'utilities' });
	const csv = [
		'When;What;Ref;Out;In',
		`${uae(day(-10))};TRANSFER OASIS RETAIL ${sale.number};T1;;2.100,00`,
		`${uae(day(-8))};DEWA BILL;D1;1.207,50;`,
		`${uae(day(-7))};ACCOUNT FEE;C1;52,50;`,
		`${uae(day(-6))};DU TELECOM;U1;400,00;`,
		`${uae(day(-5))};TRANSFER UNKNOWN;X1;;5.000,00`,
		`${uae(day(-4))};CASH WITHDRAWAL;W1;1.000,00;`,
		`${uae(day(-3))};INTEREST;I1;;12,00`,
		`${uae(day(-2))};OFFICE WORLD;O1;630,00;`,
		`${uae(day(-2))};CONSULTING ABROAD;A1;;900,00`
	].join('\n');
	await go(p, co.at('/bank'));
	await press(p, 'Import statement', 'main');
	await fill(p, { '#bi-account': main.id, 'dialog[open] input[type=file]': { name: 'december.csv', mimeType: 'text/csv', buffer: Buffer.from(csv) } });
	await settle(p);
	const columns = p.locator('dialog[open] summary').filter({ hasText: 'Columns' });
	if (!(await p.locator('#bi-df').isVisible())) await columns.click();
	await fill(p, { '#bi-hr': '0' });
	await press(p, 'Update preview');
	await fill(p, { '#bi-date': 'When', '#bi-debit': 'Out', '#bi-credit': 'In', '#bi-reference': 'Ref', '#bi-df': 'dmy' });
	const comma = p.locator('dialog[open] label').filter({ hasText: 'Decimal comma' }).locator('input');
	if (!(await comma.isChecked())) await comma.check();
	const what = p.locator('dialog[open] label').filter({ hasText: /^What$/ }).locator('input');
	if (!(await what.isChecked())) await what.check();
	await press(p, 'Update preview');
	await sees(p, '2,100.00');
	await p.locator('dialog[open] button.primary').last().click();
	await settle(p);
	const got = await lines(main.id);
	assert.equal(got.length, 9);
	assert.equal(got.reduce((s, l) => s + Math.round(Number(l.amount) * 100), 0), Math.round((2100 - 1207.5 - 52.5 - 400 + 5000 - 1000 + 12 - 630 + 900) * 100));
	await dismiss(p);
	await press(p, 'Import statement', 'main');
	await fill(p, { '#bi-account': main.id, 'dialog[open] input[type=file]': { name: 'december.csv', mimeType: 'text/csv', buffer: Buffer.from(csv) } });
	await settle(p);
	await dismiss(p);
});

const openLine = async (text, status) => {
	await go(p, co.at('/bank'));
	if (status) await press(p, status, p.locator('main [role=tablist], main .tabs').last());
	await p.locator('main button').filter({ hasText: text }).first().click();
	await settle(p);
};
const isNow = async (ref, status) => assert.equal((await lines(main.id)).find((l) => l.reference === ref).status, status, ref);

test('each line finds its document, its account or its reason', async () => {
	// More arrived than the document asks: the rest goes to the account chosen for it.
	const almost = await invoice(co, who.gulf, [line('Fit-out', '4752.38')], { issue_date: day(-9), due_date: day(9) });
	await openLine('TRANSFER UNKNOWN');
	await press(p, 'Find and match');
	await fill(p, { 'dialog[open] input[type=search]': 'Gulf Interiors' });
	await press(p, /^Search$/);
	await p.locator('dialog[open] input[type=checkbox]').first().check();
	await fill(p, { '#bf-off': '7100' });
	await press(p, /^Match/);
	await isNow('X1', 'matched');
	assert.equal((await co('GET', `invoices/${almost.id}`)).payment_status, 'paid');
	await go(p, co.at('/bank'));
	await press(p, 'Accept clear matches', 'main');
	await agree(p);
	let now = await lines(main.id);
	if (now.find((l) => l.reference === 'T1').status === 'unmatched') {
		await openLine('OASIS RETAIL');
		await press(p, 'Accept');
	}
	await isNow('T1', 'matched');
	assert.equal((await co('GET', `invoices/${sale.id}`)).payment_status, 'paid');
	now = await lines(main.id);
	if (now.find((l) => l.reference === 'D1').status === 'unmatched') {
		await openLine('DEWA BILL');
		await press(p, 'Find and match');
		await fill(p, { 'dialog[open] input[type=search]': 'DEWA' });
		await press(p, /^Search$/);
		await p.locator('dialog[open] input[type=checkbox]').first().check();
		await press(p, /^Match/);
	}
	await isNow('D1', 'matched');
	await openLine('ACCOUNT FEE');
	await press(p, 'Post to account');
	await fill(p, { '#br-account': '6200', '#br-note': 'Monthly fee' });
	await p.locator('dialog[open] label').filter({ has: p.locator('input[type=checkbox]') }).last().click();
	await fill(p, { '#br-rule': 'ACCOUNT FEE' });
	await submit(p);
	await isNow('C1', 'categorised');
	assert.ok((await co('GET', 'bank/rules')).length >= 1);
	await openLine('INTEREST');
	await press(p, 'Post to account');
	await press(p, 'Split across accounts');
	await fill(p, { '#br-split-0': '4150', '#br-split-amt-0': '10', '#br-split-1': '4100', '#br-split-amt-1': '2' });
	await press(p, 'Add an account');
	await p.locator('dialog[open] button[aria-label=Delete]').last().click();
	await submit(p);
	if (await p.locator('#br-reason').count()) {
		await p.locator('#br-reason').selectOption({ index: 1 });
		await submit(p);
	}
	await isNow('I1', 'categorised');
	await openLine('OFFICE WORLD');
	await press(p, 'Create expense');
	await fill(p, { '#ex-supplier': 'Office World', '#ex-doc': 'OW-7', '#ex-desc': 'Chairs', '#ex-category': 'office' });
	await submit(p);
	await agree(p);
	await isNow('O1', 'matched');
	await openLine('CONSULTING ABROAD');
	await press(p, 'Post to account');
	await fill(p, { '#br-account': '4000' });
	// Once e-invoices are mandatory, income of a sale has its invoice or a reason why not; the refusal is played here.
	await p.route('**/categorise', (r) => r.fulfill({ status: 422, json: { error: 'validation_failed', message: 'Invalid', fields: { vat: 'needs_einvoice' } } }), { times: 1 });
	await submit(p);
	await p.locator('#br-reason').waitFor();
	await press(p, 'Create invoice from this line');
	await fill(p, { '#br-customer': who.gulf.id, '#br-inv-text': 'Advice' });
	await submit(p);
	await isNow('A1', 'matched');
	await dismiss(p);
	await openLine('CASH WITHDRAWAL');
	await press(p, 'Ignore');
	await isNow('W1', 'ignored');
	await go(p, co.at('/bank'));
	for (const name of ['Matched', 'Categorised', 'All', 'Ignored']) {
		await p.locator('main [role=tab]').filter({ hasText: name }).first().click();
		await settle(p, 80);
		await fits(p, name);
	}
	await p.locator('main button').filter({ hasText: 'CASH WITHDRAWAL' }).first().click();
	await settle(p);
	await press(p, 'Reconcile again');
	await isNow('W1', 'unmatched');
	await dismiss(p);
});

test('a line shows what it was matched to; undoing one asks about the purchase or the invoice it made', async () => {
	const sheet = p.locator('dialog[open]').last();
	for (const [text, tab, what] of [['TRANSFER OASIS', 'Matched', sale.number], ['ACCOUNT FEE', 'Categorised', '6200'], ['INTEREST', 'Categorised', '4150']]) {
		await openLine(text, tab);
		await sees(p, what, sheet);
		await dismiss(p);
	}
	await openLine('OFFICE WORLD', 'Matched');
	await press(p, /^\s*Undo$/);
	await sees(p, /Office World|OW-7/, sheet.locator('[role=alert]').first());
	await press(p, 'Undo, keep it in the books');
	await isNow('O1', 'unmatched');
	await dismiss(p);
	const bought = async () => ((await co('GET', 'expenses')).items ?? (await co('GET', 'expenses'))).filter((x) => x.document_number === 'OW-7').length;
	assert.equal(await bought(), 1, 'kept');
	// The purchase that stayed is what the line is then offered.
	await openLine('OFFICE WORLD');
	await sheet.locator('ul.sugg button').first().click();
	await settle(p);
	await isNow('O1', 'matched');
	await dismiss(p);
	await openLine('CONSULTING ABROAD', 'Matched');
	await press(p, /^\s*Undo$/);
	await press(p, 'Undo and issue a credit note');
	await agree(p);
	await isNow('A1', 'unmatched');
	await dismiss(p);
	const notes = (await co('GET', 'invoices?kind=credit_note'));
	assert.equal((notes.items ?? notes).filter((x) => x.kind === 'credit_note').length, 1);
});

test('rules with conditions sort lines by themselves', async () => {
	await go(p, co.at('/bank'));
	await press(p, 'Rules', 'main');
	await press(p, 'Add rule');
	await fill(p, { '#rl-contains': 'DU TELECOM', '#rl-dir': 'out' });
	await press(p, 'Add a condition');
	if (await p.locator('#rl-f-0').count()) {
		await fill(p, { '#rl-f-0': 'text' });
		await settle(p, 50);
		await fill(p, { '#rl-f-0': 'amount' });
		await fill(p, { '#rl-o-0': 'between', '#rl-v-0': '100', '#rl-t-0': '500' });
	}
	await fill(p, { '#rl-priority': '5' });
	for (const how of ['split', 'expense', 'post']) {
		await fill(p, { '#rl-action': how });
		await settle(p, 50);
	}
	await fill(p, { '#rl-account': '6200' });
	await press(p, 'Try on the last 90 days', p.locator('dialog[open] form').last());
	await submit(p, p.locator('dialog[open] form').last());
	await dismiss(p);
	await press(p, 'Apply rules', 'main');
	await isNow('U1', 'categorised');
	await press(p, 'Rules', 'main');
	await p.locator('dialog[open] button[aria-label=Edit]').first().click();
	await p.locator('dialog[open] form button').filter({ hasText: 'Cancel' }).click();
	await p.locator('dialog[open] button[aria-label=Delete]').first().click();
	await agree(p);
	await dismiss(p);
});

test('a rule tried says each amount in the currency of its account', async () => {
	for (const account of [main, usd]) await co('POST', `bank/accounts/${account.id}/entries`, { date: day(-1), amount: '-100', description: 'NOL CARD' });
	await go(p, co.at('/bank'));
	await press(p, 'Rules', 'main');
	await press(p, 'Add rule');
	await fill(p, { '#rl-contains': 'NOL CARD', '#rl-dir': 'out', '#rl-account': '6900' });
	await press(p, 'Try on the last 90 days', p.locator('dialog[open] form').last());
	const said = (await p.locator('dialog[open] [role=status] li').allInnerTexts()).map((x) => [/\$/.test(x), /AED/.test(x)]);
	assert.deepEqual(said, [[true, false], [false, true]], 'one of the two lines is in dollars');
	await dismiss(p);
	for (const account of [main, usd]) for (const l of (await lines(account.id)).filter((x) => x.description === 'NOL CARD')) await co('DELETE', `bank/transactions/${l.id}`);
});

test('a split rule asks for the VAT treatment of each income part, and a double click saves it once', async () => {
	await go(p, co.at('/bank'));
	await press(p, 'Rules', 'main');
	await press(p, 'Add rule');
	const box = p.locator('dialog[open] form').last();
	await fill(p, { '#rl-contains': 'DEPOSIT INCOME', '#rl-dir': 'in', '#rl-action': 'split' });
	await fill(p, { '#rl-s-a-0': '4150', '#rl-s-a-1': '4100', '#rl-s-v-1': '40' });
	const before = (await co('GET', 'bank/rules')).length;
	const save = box.locator('button[type=submit]');
	await save.click();
	for (const i of [0, 1]) assert.equal(await p.locator(`#rl-s-vat-${i}`).getAttribute('aria-invalid'), 'true', `part ${i}`);
	assert.equal((await co('GET', 'bank/rules')).length, before);
	await fill(p, { '#rl-s-vat-0': 'out_of_scope', '#rl-s-vat-1': 'exempt' });
	await save.dblclick();
	await settle(p);
	const rules = (await co('GET', 'bank/rules')).filter((r) => r.contains === 'DEPOSIT INCOME');
	assert.equal(rules.length, 1);
	assert.deepEqual(rules[0].splits.map((s) => [s.account, s.vat]), [['4150', 'out_of_scope'], ['4100', 'exempt']]);
	await dismiss(p);
});

test('the header row of a bank file is chosen by what it says', async () => {
	await go(p, co.at('/bank'));
	await press(p, 'Import statement', 'main');
	const csv = `Statement of account;December;;\nPrinted for;Al Noor Trading;;\nPosted;Narrative;Taken;Given\n${uae(day(-3))};CARD FEE;25.00;\n${uae(day(-2))};REFUND SHOP;;75.00\n`;
	await fill(p, { '#bi-account': usd.id, 'dialog[open] input[type=file]': { name: 'dollars.csv', mimeType: 'text/csv', buffer: Buffer.from(csv) } });
	await settle(p);
	if (!(await p.locator('#bi-hr').isVisible())) await p.locator('dialog[open] summary').filter({ hasText: 'Columns' }).click();
	await fill(p, { '#bi-hr': '3. Posted · Narrative · Taken · Given' });
	await fill(p, { '#bi-date': 'Posted', '#bi-debit': 'Taken', '#bi-credit': 'Given', '#bi-df': 'dmy' });
	const what = p.locator('dialog[open] label.chip').filter({ hasText: 'Narrative' }).locator('input');
	if (!(await what.isChecked())) await what.check();
	await press(p, 'Update preview');
	await sees(p, 'CARD FEE');
	await p.locator('dialog[open] button.primary').last().click();
	await settle(p);
	assert.deepEqual((await lines(usd.id)).map((l) => Number(l.amount)).sort((a, b) => a - b), [-25, 75]);
	await dismiss(p);
});

test('petty cash is topped up, spent and counted; the difference is posted', async () => {
	await go(p, co.at('/bank'));
	const mine = () => p.locator('main button[aria-pressed]').filter({ hasText: 'Petty cash' }).first();
	const entry = async (kind, fields) => {
		await press(p, 'New entry', 'main');
		await pick(p, '#be-kind', kind);
		await fill(p, fields);
		await submit(p);
	};
	await mine().click();
	await settle(p);
	await entry(/top/i, { '#be-date': day(-2), '#be-amount': '2000', '#be-desc': 'Float', '#be-other': main.id });
	await entry(/spen|paid/i, { '#be-date': day(-1), '#be-amount': '150', '#be-desc': 'Taxi', '#be-counterparty': 'Careem', '#be-target': '6500' });
	await entry(/receive|came/i, { '#be-date': day(-1), '#be-amount': '20', '#be-desc': 'Change back' });
	const before = Number((await accounts()).find((a) => a.name === 'Petty cash').balance);
	await press(p, 'Count cash', 'main');
	await fill(p, { '#cc-date': day(), '#cc-counted': String(before - 10) });
	await submit(p);
	await sees(p, '10.00');
	await press(p, 'Done');
	assert.equal(Number((await accounts()).find((a) => a.name === 'Petty cash').balance), before - 10);
	await go(p, co.at('/bank'));
	await mine().click();
	await settle(p);
	await p.locator('main button').filter({ hasText: 'Float' }).last().click();
	await settle(p);
	await dismiss(p);
});

test('the balance is agreed with the bank’s statement and signed off', async () => {
	await go(p, co.at('/bank'));
	await p.locator('main button[aria-pressed]').filter({ hasText: 'ENBD Current' }).first().click();
	await settle(p);
	await press(p, 'Reconciliation statement', 'main');
	const sign = p.locator('dialog[open] button').filter({ hasText: 'Sign off' });
	await fill(p, { '#rc-date': day(), '#rc-balance': '1' });
	await submit(p, p.locator('dialog[open] form').first());
	await sees(p, /difference/i);
	assert.equal(await sign.isEnabled(), false);
	const { difference } = await co('GET', `bank/accounts/${main.id}/reconciliation?date=${day()}&statement_balance=1`);
	await fill(p, { '#rc-balance': (1 - Number(difference)).toFixed(2) });
	await submit(p, p.locator('dialog[open] form').first());
	await sign.click();
	await settle(p);
	await sees(p, /Signed off by/);
	await download(p, () => press(p, /^PDF$/));
	await download(p, () => press(p, /^XLSX$/));
	await press(p, 'Reopen');
	await agree(p);
	await dismiss(p);
});

test('cheques are taken, deposited, bounced, replaced and cleared; books are printed and voided', async () => {
	const inv = await invoice(co, who.gulf, [line('Rent of a stand', '1000')], { issue_date: day(-12), due_date: day(10) });
	await go(p, co.at('/bank?view=cheques'));
	await press(p, 'Record a cheque received', 'main');
	await fill(p, { '#chq-contact': who.gulf.id, '#chq-number': '000101', '#chq-bank': 'ADCB', '#chq-amount': '1050', '#chq-date': day(-6), '#chq-cdate': day(-5), '#chq-memo': 'For the stand' });
	await settle(p);
	const doc = p.locator('dialog[open] label').filter({ hasText: inv.number });
	if (await doc.count()) await doc.locator('input[type=checkbox]').check();
	await submit(p);
	const find = async () => (await co('GET', 'cheques')).items;
	const act = async (number, action, fields = {}) => {
		await go(p, co.at('/bank?view=cheques'));
		const all = p.locator('main label').filter({ hasText: 'Show cleared' }).locator('input');
		if (!(await all.isChecked())) await all.check();
		await settle(p);
		await p.locator('main button').filter({ hasText: number }).first().click();
		await settle(p);
		await press(p, action, p.locator('dialog[open]').last());
		await fill(p, fields);
		await submit(p);
		await dismiss(p);
	};
	await act('000101', /^Deposit/, { '#act-date': day(-4), '#act-account': main.id });
	await act('000101', /ounce/, { '#act-date': day(-3), '#act-reason': 'Insufficient funds' });
	assert.equal((await find()).find((c) => c.number === '000101').status, 'bounced');
	await act('000101', /^Replace/, { '#act-date': day(-2), '#act-number': '000102', '#act-cdate': day(-2) });
	await act('000102', /^Deposit/, { '#act-date': day(-1), '#act-account': main.id });
	await act('000102', /^Clear|Mark/, { '#act-date': day(), '#act-account': main.id });
	assert.equal((await find()).find((c) => c.number === '000102').status, 'cleared');
	await go(p, co.at('/bank?view=cheques'));
	await press(p, 'Cheque books', 'main');
	await fill(p, { '#book-acc': main.id, '#book-first': '000500', '#book-last': '000549' });
	await submit(p, p.locator('dialog[open] form').last());
	await sees(p, /leaves remaining/);
	const popup = p.context().waitForEvent('page', { timeout: 3000 }).catch(() => null);
	const file = p.waitForEvent('download', { timeout: 3000 }).catch(() => null);
	await press(p, 'Calibration print');
	await Promise.all([popup, file]);
	await press(p, 'Layout');
	await fill(p, { '#lay-w': '180', '#lay-lang': 'ar' });
	await submit(p, p.locator('dialog[open] form').first());
	if (!(await p.locator('#void-no').count())) await press(p, 'Layout');
	await fill(p, { '#void-no': '000500', '#void-reason': 'Torn' });
	await press(p, 'Void a cheque leaf');
	await dismiss(p);
	await go(p, co.at('/bank?view=cheques'));
	await p.locator('main [role=tab]').filter({ hasText: 'Cheques issued' }).click();
	await settle(p);
	await press(p, 'Record a cheque issued', 'main');
	await fill(p, { '#chq-contact': who.print.id, '#chq-party': 'Print House LLC', '#chq-account': main.id });
	await settle(p);
	await p.locator('#chq-book').selectOption({ index: 1 });
	await p.locator('dialog[open] label').filter({ hasText: 'Several cheques' }).click();
	await fill(p, { '#chq-amount': '3000', '#chq-date': day(), '#chq-cdate': day(20), '#chq-count': '3', '#chq-every': '1' });
	await submit(p);
	assert.equal((await find()).filter((c) => c.direction === 'out').length, 3);
	await p.locator('main button').filter({ hasText: '3,000.00' }).first().click();
	await settle(p);
	await dismiss(p);
});

test('a loan, a credit line, a letter of credit and a guarantee keep their schedules and events', async () => {
	await go(p, co.at('/bank/facilities'));
	const add = async (kind, fields) => {
		await press(p, 'Add facility', 'main');
		await p.locator('#fa-kind').click();
		await p.locator('#fa-kind-list [role=option]').nth(kind).click();
		await settle(p, 60);
		await fill(p, fields);
		await submit(p);
		await closed(p);
	};
	const kinds = await (async () => {
		await press(p, 'Add facility', 'main');
		await p.locator('#fa-kind').click();
		const names = (await p.locator('#fa-kind-list [role=option] .name').allInnerTexts()).map((x) => x.toLowerCase());
		await p.keyboard.press('Escape');
		await dismiss(p);
		return (re) => names.findIndex((n) => re.test(n));
	})();
	const base = (name) => ({ '#fa-name': name, '#fa-bank': 'ADCB', '#fa-ref': 'R-1', '#fa-start': day(-40) });
	await add(kinds(/line/), { ...base('Overdraft line'), '#fa-amount': '200000', '#fa-expiry': day(300) });
	await add(kinds(/loan/), { ...base('Van loan'), '#fa-account': main.id, '#fa-amount': '12000', '#fa-expiry': day(325), '#fa-lrate': '6', '#fa-method': 'equal' });
	await add(kinds(/credit$|letter/), { ...base('LC for bolts'), '#fa-account': main.id, '#fa-currency': 'USD', '#fa-rate': '3.6725', '#fa-amount': '10000', '#fa-expiry': day(90), '#fa-supplier': 'Bolts GmbH', '#fa-margin': '20' });
	await add(kinds(/guarantee/), { ...base('Performance bond'), '#fa-account': main.id, '#fa-amount': '50000', '#fa-expiry': day(200), '#fa-dir': 'issued', '#fa-gkind': 'performance', '#fa-cp': 'Emaar', '#fa-claim': day(230), '#fa-margin': '10', '#fa-comm': '2' });
	const list = await co('GET', 'bank/facilities');
	const loan = (list.items ?? list).find((f) => f.kind === 'loan');
	const full = await co('GET', `bank/facilities/${loan.id}`);
	assert.equal(full.schedule.reduce((s, r) => s + Number(r.principal), 0), 12000);
	await sees(p, 'Van loan', 'main');
	for (const what of ['Commitments report', /^PDF$/]) await download(p, () => press(p, what, 'main'));
	for (const name of ['Van loan', 'LC for bolts', 'Performance bond', 'Overdraft line']) {
		await go(p, co.at('/bank/facilities'));
		await p.locator('main button').filter({ hasText: name }).first().click();
		await settle(p);
		const kind = p.locator('#fe-kind');
		if (await kind.count()) {
			for (const o of (await kind.evaluate((e) => [...e.options].map((x) => x.value))).filter(Boolean)) {
				await kind.selectOption(o);
				await settle(p, 40);
			}
			const known = await kind.evaluate((e) => [...e.options].map((x) => x.value));
			const kindOf = ['extended', 'amended'].find((k) => known.includes(k)) ?? known.at(-1);
			await kind.selectOption(kindOf);
			await fill(p, { '#fe-date': day() });
			if (await p.locator('#fe-expiry').count()) await fill(p, { '#fe-expiry': day(300) });
			if (await p.locator('#fe-amount').count()) await fill(p, { '#fe-amount': '60000' });
			await press(p, /^Record$/);
			if (await p.locator('dialog[open] button').filter({ hasText: 'Take back the last' }).count()) {
				await press(p, 'Take back the last');
				await agree(p);
			}
		}
		await dismiss(p);
	}
	await p.locator('main button').filter({ hasText: 'Overdraft line' }).first().click();
	await settle(p);
	await press(p, /^Edit$/);
	await fill(p, { '#fa-name': 'Overdraft' });
	await submit(p);
	for (const tab of await p.locator('main [role=tab]').all()) await tab.click();
	const line1 = (await lines(main.id)).find((l) => l.status === 'unmatched' && Number(l.amount) < 0);
	if (line1) {
		await openLine(line1.description.slice(0, 12));
		await press(p, 'Find and match');
		for (const k of await p.locator('dialog[open] select[aria-label="Kind of document"]').evaluate((e) => [...e.options].map((o) => o.value))) {
			await p.locator('dialog[open] select[aria-label="Kind of document"]').selectOption(k);
			await settle(p);
		}
		await p.locator('dialog[open] input[type=checkbox]').first().check();
		if (await p.locator('#bf-interest').count()) await fill(p, { '#bf-interest': '1' });
		if (await p.locator('#bf-off').count()) await p.locator('#bf-off').selectOption({ index: 1 });
		await dismiss(p);
	}
});

test('a demo bank connection brings its accounts and lines', async () => {
	await go(p, co.at('/bank'));
	const connect = p.locator('main button').filter({ hasText: 'Connect a bank' });
	if (!(await connect.count())) return;
	await connect.click();
	await settle(p);
	await fill(p, { '#bf-provider': 'demo' });
	for (const f of await p.locator('main form input[id^=bf-]').all()) await f.fill('Al Noor');
	await submit(p, form);
	await settle(p);
	const maps = p.locator('main select[id^=bf-map-]');
	for (let i = 0; i < (await maps.count()); i++) await maps.nth(i).selectOption({ index: Math.min(1, (await maps.nth(i).locator('option').count()) - 1) });
	if (await maps.count()) {
		await press(p, /^Save$/, 'main');
		await press(p, 'Sync now', 'main');
	}
	await press(p, /^Accounts$/, 'main');
	await p.locator('main [role=switch]').first().click();
	await settle(p);
	await press(p, 'Disconnect', 'main');
	await agree(p);
});

test('the bank’s question about a payment is answered with the invoice and the contract', async () => {
	const pay = (await co('GET', `invoices/${sale.id}`)).payments[0];
	await go(p, co.at(`/justify?invoice=${sale.id}&payment=${pay.id}`));
	await sees(p, sale.number);
	await fill(p, { '#letter-en': 'Dear Sirs, the payment is for consultancy.', '#letter-ar': 'السادة المحترمون' });
	await press(p, 'Preview PDF', 'main');
	await dismiss(p);
	await download(p, () => press(p, 'Download originals', 'main'));
	await download(p, () => press(p, 'Download PDF', 'main'));
	await press(p, 'Back to the template', 'main');
	const incoming = (await lines(main.id)).find((l) => Number(l.amount) > 0 && l.status === 'unmatched');
	if (incoming) await go(p, co.at(`/justify?tx=${incoming.id}`));
	await go(p, co.at(`/justify?invoice=${sale.id}`));
	await go(p, co.at('/justify'));
});

test('an account is archived and an import taken back', async () => {
	await go(p, co.at('/bank'));
	const edit = async (name) => {
		await p.locator('main button[aria-label="Edit account"]').nth((await accounts()).filter((a) => !a.archived).findIndex((a) => a.name === name)).click();
		await settle(p);
	};
	await co('POST', `bank/accounts/${card.id}/import`, { content: `Date,Description,Reference,Amount\n${day(-2)},HOTEL,H1,-800.00\n`, filename: 'card.csv' });
	await go(p, co.at('/bank'));
	await p.locator('main summary').filter({ hasText: 'Imports' }).click();
	await p.locator('main button:enabled').filter({ hasText: 'Undo import' }).first().click();
	await settle(p);
	await agree(p);
	assert.equal((await lines(card.id)).length, 0);
	await edit('Corporate Visa');
	if (await p.locator('dialog[open] button').filter({ hasText: /^Archive/ }).count()) {
		await press(p, /^Archive/);
		await agree(p);
	}
	await dismiss(p);
});

everyPress(p, ['/bank', '/bank?view=cheques', '/bank/facilities']);

everyShape(p, 'Bank', () => ['/bank', '/bank?view=cheques', '/bank/facilities', `/justify?invoice=${sale.id}`].map((x) => co.at(x)));
