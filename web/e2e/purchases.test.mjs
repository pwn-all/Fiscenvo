// Buying: a supplier with its checks and portal, orders received and billed, bills paid, claims, approvals, the inbox of
// e-invoices and payment batches.
import { agree, assert, closed, company, contents, day, dismiss, download, drop, everyPress, everyShape, fill, fits, go, join, LOST, loseAnswer, mail, open, pick, press, sees, settle, signUp, submit, test, unfold } from './lib.mjs';
import { DUBAI, IBAN, bill, catalogue, PDF, contacts, invoice, line, picture } from './seed.mjs';

const p = await signUp('Fatima Al Hashemi');
const co = await company(p);
const who = await contacts(co);
const items = await catalogue(co);
const bank = await co('POST', 'bank/accounts', { name: 'ENBD Current', bank: 'Emirates NBD', iban: 'AE250260001015333439601', opening_balance: '100000' });
const form = p.locator('main form').first();
const expenses = async () => (await co('GET', 'expenses')).items ?? (await co('GET', 'expenses'));
const idIn = (kind) => new RegExp(`/${kind}/([0-9a-f-]{36})`).exec(p.url())?.[1];

let supplier;
test('a supplier is entered with its address, offices, licence and representative, and checked step by step', async () => {
	await go(p, co.at('/suppliers'));
	await press(p, 'New supplier', 'main');
	await submit(p);
	assert.ok(await p.locator('dialog[open] [role=alert]').count(), 'a name is asked for');
	await fill(p, { '#supn-name': 'Falcon Steel' });
	await submit(p);
	await p.waitForURL(/\/suppliers\/[0-9a-f-]{36}$/);
	supplier = idIn('suppliers');
	await fill(p, { '#sup-name': 'Falcon Steel LLC', '#sup-trn': '100999888700003', '#sup-email': 'sales@falcon.example.com', '#sup-iban': IBAN, '#sup-bic': 'EBILAEAD', '#sup-einv': day(-30), '#sup-lic': 'CN-5', '#sup-lic-auth': 'DET', '#sup-lic-exp': day(200), '#sup-lic-act': 'Trading in steel', '#sup-rep': 'Omar Saleh', '#sup-rep-type': 'emirates_id', '#sup-rep-id': '784-1985-1234567-1', '#sup-rep-exp': day(400), '#sup-expected': '500000' });
	if (await p.locator('main button').filter({ hasText: 'Add the address' }).count()) await press(p, 'Add the address', 'main');
	await fill(p, { '#sup-addr-street': 'Al Quoz 3', '#sup-addr-city': 'Dubai', '#sup-addr-emirate': 'DXB' });
	await press(p, 'Add an office', 'main');
	await fill(p, { '#sup-office-0': 'Sharjah yard', '#sup-office-0-street': 'Industrial 6', '#sup-office-0-city': 'Sharjah', '#sup-office-0-emirate': 'SHJ' });
	await p.locator('main label').filter({ hasText: 'core income-generating' }).click();
	await fill(p, { '#sup-out-trn': '100999888700003', '#sup-out-fte': '3' });
	await p.locator('main label').filter({ hasText: 'core income-generating' }).click();
	await submit(p, form);
	const saved = (await co('GET', `suppliers/${supplier}`)).supplier;
	assert.equal(saved.name, 'Falcon Steel LLC');
	assert.equal(saved.offices.length, 1);
	await press(p, 'Record a check', 'main');
	await fill(p, { '#vf-on': day() });
	for (const label of ['I checked incorporation against official records', 'I hold a valid Emirates ID or passport of the director']) await p.locator('dialog[open] label').filter({ hasText: label }).click();
	await submit(p);
	await pick(p, '#vf-premises', /./);
	await p.locator('dialog[open] label').filter({ hasText: 'fits the supplier' }).click();
	await submit(p);
	await p.locator('dialog[open] label').filter({ hasText: 'unusually large' }).click();
	await fill(p, { '#vf-risk-why': 'One large project' });
	await submit(p);
	await p.locator('dialog[open] label').filter({ hasText: 'written confirmation' }).click();
	await fill(p, { '#vf-notes': 'Visited the yard' });
	await submit(p);
	if (await p.locator('dialog[open]').count()) await submit(p);
	await sees(p, /valid until/i);
	await go(p, co.at('/suppliers'));
	const register = await download(p, () => press(p, 'CSV', 'main'));
	assert.match(register.suggestedFilename(), /csv$/);
	await fill(p, { 'main input[type=search]': 'Falcon' });
	await sees(p, 'Falcon Steel LLC', 'main');
});

test('an order is written, emailed, received in two parts and billed, and the difference in price is shown', async () => {
	await go(p, co.at('/purchase-orders/new'));
	await submit(p, form);
	assert.ok(await p.locator('main [role=alert]').count());
	await fill(p, { '#po-sup-name': 'Falcon Steel LLC', '#po-sup-email': 'sales@falcon.example.com', '#po-date': day(-9), '#po-expected': day(3), '#po-item-0': items.lamp.id });
	await settle(p);
	await fill(p, { '#po-qty-0': '20', '#po-price-0': '80' });
	await press(p, 'Add line', 'main');
	await fill(p, { '#po-desc-1': 'Freight', '#po-qty-1': '1', '#po-price-1': '200', '#po-notes': 'Call before delivery' });
	await submit(p, form);
	await p.waitForURL(/\/purchase-orders\/[0-9a-f-]{36}$/);
	const id = idIn('purchase-orders');
	await sees(p, '1,890.00');
	await press(p, 'Email to supplier', 'main');
	await fill(p, { '#po-mail-to': 'sales@falcon.example.com', '#po-mail-msg': 'Order attached' });
	await submit(p);
	await mail('sales@falcon.example.com', /Order attached/);
	assert.equal((await co('GET', `purchase-orders/${id}`)).status, 'sent');
	await download(p, () => press(p, 'Download PDF', 'main'));
	await press(p, 'Receive goods', 'main');
	await fill(p, { '#po-rcv-date': day(-5) });
	const qty = p.locator('dialog[open] input[aria-label^="Received"]');
	await qty.first().fill('12');
	await submit(p);
	assert.equal((await co('GET', `purchase-orders/${id}`)).status, 'partially_received');
	// They went to another customer: taken back, then the right delivery.
	await press(p, /^Take back$/, 'main');
	await fill(p, { '#po-back-reason': 'Not our delivery' });
	await submit(p);
	assert.equal((await co('GET', `purchase-orders/${id}`)).status, 'sent');
	await sees(p, 'Not our delivery', 'main');
	await press(p, 'Receive goods', 'main');
	await fill(p, { '#po-rcv-date': day(-5) });
	await qty.first().fill('12');
	await submit(p);
	await press(p, 'Receive goods', 'main');
	await submit(p);
	await press(p, 'Create purchase', 'main');
	await fill(p, { '#po-bill-date': day(-3), '#po-bill-number': 'FS-101' });
	await p.locator('dialog[open] input:not([type=date])').last().scrollIntoViewIfNeeded();
	await submit(p);
	await agree(p);
	await go(p, co.at(`/purchase-orders/${id}`));
	assert.equal((await co('GET', `purchase-orders/${id}`)).status, 'billed');
	await sees(p, 'FS-101');
	const stock = await co('GET', `items/${items.lamp.id}`);
	assert.equal(Number(stock.stock.on_hand), 80);
	const spare = await co('POST', 'purchase-orders', { supplier: { name: 'Falcon Steel LLC' }, issue_date: day(), currency: 'AED', lines: [{ description: 'Bolts', quantity: '10', unit_code: 'C62', unit_price: '5', tax_category: 'S' }] });
	await go(p, co.at(`/purchase-orders/${spare.id}`));
	await press(p, 'Mark as sent', 'main');
	await press(p, 'Cancel order', 'main');
	await agree(p);
	await p.locator('main button[aria-label=Delete]').click();
	await agree(p);
	await p.waitForURL(/\/purchase-orders(\?|$)/);
});

test('an expense is entered, split into lines and read back', async () => {
	await go(p, co.at('/expenses?new=1'));
	await submit(p);
	assert.ok(await p.locator('dialog[open] [role=alert]').count());
	await fill(p, { '#ex-date': day(-2), '#ex-supplier': 'Office World', '#ex-doc': 'OW-1', '#ex-trn': '100555666700003', '#ex-desc': 'Paper and pens', '#ex-category': 'office', '#ex-net': '1000' });
	assert.equal(await p.locator('#ex-vat').inputValue(), '50.00');
	await sees(p, 'Recoverable VAT: 50.00'.slice(0, 15));
	await fill(p, { '#ex-method': 'cash' });
	await submit(p);
	await sees(p, 'Office World', 'main');
	await press(p, 'New expense', 'main');
	await fill(p, { '#ex-date': day(-2), '#ex-supplier': 'Staff Dinner Co', '#ex-doc': 'SD-1', '#ex-desc': 'Team dinner', '#ex-category': 'entertainment', '#ex-net': '400' });
	assert.equal(await p.locator('#ex-rec').inputValue(), '0');
	await press(p, 'Split into lines');
	await fill(p, { '#ex-l0-net': '300', '#ex-l1-desc': 'Taxi', '#ex-l1-cat': 'travel', '#ex-l1-treat': 'zero', '#ex-l1-net': '100' });
	await press(p, 'Add a line');
	await p.locator('dialog[open] button[aria-label="Remove line 3"]').click();
	await press(p, 'Back to one line');
	assert.equal(Number(await p.locator('#ex-net').inputValue()), 400);
	await press(p, 'Split into lines');
	await fill(p, { '#ex-l0-net': '300', '#ex-l1-desc': 'Taxi', '#ex-l1-cat': 'travel', '#ex-l1-treat': 'zero', '#ex-l1-net': '100' });
	await p.locator('dialog[open] summary').filter({ hasText: 'Corporate Tax' }).click();
	await submit(p);
	await agree(p);
	const both = await expenses();
	const dinner = both.find((x) => x.supplier_name === 'Staff Dinner Co');
	assert.equal(Number(dinner.totals.net_aed), 400);
	assert.equal(Number(dinner.totals.recoverable_vat_aed), 0);
	await p.locator('main button').filter({ hasText: 'Staff Dinner Co' }).first().click();
	await settle(p);
	await fill(p, { '#ex-notes': 'With the client' });
	await submit(p);
	await agree(p);
});

/** How many purchases have this number. */
const booked = async (number) => (await expenses()).filter((x) => x.document_number === number).length;
const typed = (number, more = {}) => fill(p, { '#ex-date': day(-2), '#ex-supplier': 'Office World', '#ex-doc': number, '#ex-desc': 'Paper', '#ex-category': 'office', '#ex-net': '100', ...more });

/** From another page of the app, so that the browser's Back stays in it. */
const toExpenses = async () => {
	await go(p, co.at('/suppliers'));
	await p.locator(`a[href="${co.at('/expenses')}"]`).first().evaluate((a) => a.click());
	await p.waitForURL(/\/expenses$/);
	await settle(p);
};

test('a double click opens one form and saves one purchase; leaving a form with text in it asks', async () => {
	await toExpenses();
	const dialogs = p.locator('dialog[open]');
	await p.locator('main button').filter({ hasText: 'New expense' }).first().dblclick();
	await settle(p);
	assert.equal(await dialogs.count(), 1);
	await typed('OW-20');
	// Esc asks, Esc again takes the question back.
	await p.keyboard.press('Escape');
	await sees(p, 'Discard unsaved changes?');
	await p.keyboard.press('Escape');
	await p.waitForFunction(() => document.querySelectorAll('dialog[open]').length === 1);
	// Back asks too, and so does the browser on F5.
	await p.goBack({ timeout: 1500 }).catch(() => {});
	await sees(p, 'Discard unsaved changes?');
	await dialogs.last().locator('button').filter({ hasText: 'Cancel' }).click();
	const asked = p.waitForEvent('dialog');
	void p.evaluate(() => location.reload()).catch(() => {});
	const question = await asked;
	assert.equal(question.type(), 'beforeunload');
	await question.dismiss();
	assert.equal(await p.locator('#ex-doc').inputValue(), 'OW-20');
	await dialogs.last().locator('button[type=submit]').last().dblclick();
	await settle(p);
	await closed(p);
	assert.equal(await booked('OW-20'), 1);
});

test('a date far away is asked about once; a question over another one is answered first', async () => {
	const sent = [];
	const watch = (r) => r.method() === 'POST' && /\/expenses$/.test(r.url()) && sent.push(1);
	p.on('request', watch);
	const box = p.locator('dialog[open]').last();
	const [far, farther] = [`${Number(day().slice(0, 4)) - 3}-03-04`, `${Number(day().slice(0, 4)) - 4}-03-05`];
	await toExpenses();
	await press(p, 'New expense', 'main');
	await typed('OW-21', { '#ex-date': far });
	if (!(await p.locator('#ex-supply-date').isVisible().catch(() => false))) await unfold(p);
	await fill(p, { '#ex-supply-date': farther });
	await submit(p);
	await sees(p, /Is .*4 Mar.* right\?|Is .*Mar.* 4.* right\?/);
	// Back while it waits: the later question is on top, and no leaves the form as it was.
	await p.goBack({ timeout: 1500 }).catch(() => {});
	await sees(p, 'Discard unsaved changes?', box);
	await p.keyboard.press('Escape');
	await p.waitForFunction(() => document.querySelectorAll('dialog[open]').length === 1);
	await submit(p);
	await press(p, 'The date is right');
	// The second question of the same save, turned down.
	await sees(p, /right\?/, box);
	await p.keyboard.press('Escape');
	await p.waitForFunction(() => document.querySelectorAll('dialog[open]').length === 1);
	assert.equal(sent.length, 0);
	await submit(p);
	await press(p, 'The date is right');
	await settle(p);
	await closed(p);
	p.off('request', watch);
	assert.deepEqual([sent.length, await booked('OW-21')], [1, 1]);
});

test('a bill whose answer is lost is saved once', async () => {
	await go(p, co.at('/expenses'));
	await press(p, 'New expense', 'main');
	await typed('OW-22', { '#ex-method': 'bank_transfer' });
	await loseAnswer(p, /\/expenses$/);
	await submit(p);
	await sees(p, LOST);
	await submit(p);
	await closed(p);
	assert.equal(await booked('OW-22'), 1);
});

test('a receipt is read on this device into a purchase for a project, paid from the petty cash', async () => {
	const project = await co('POST', 'projects', { name: 'Shop refit', billing: 'non_billable' });
	const float = await co('POST', 'bank/accounts', { name: 'Site petty cash', kind: 'cash', custodian: 'Priya Nair' });
	await go(p, co.at('/expenses?new=1'));
	await p.locator('dialog[open] input[type=file][accept*=image]').first().setInputFiles({ name: 'taxi.png', mimeType: 'image/png', buffer: await picture(p) });
	await p.waitForFunction(() => document.querySelector('#ex-trn')?.value, null, { timeout: 90000 });
	assert.equal(await p.locator('#ex-trn').inputValue(), '100222333444003');
	await fill(p, { '#ex-supplier': 'Careem Rides', '#ex-desc': 'Taxi to the site', '#ex-category': 'travel', '#ex-date': day(-1), '#ex-net': '100', '#ex-vat': '5', '#ex-project': project.id, '#ex-method': 'cash' });
	await settle(p, 60);
	await fill(p, { '#ex-float': float.ledger_code });
	await submit(p);
	await agree(p);
	const taxi = (await expenses()).find((x) => x.supplier_name === 'Careem Rides');
	assert.deepEqual([taxi.project_id, taxi.paid_account, taxi.has_attachment], [project.id, float.ledger_code, true]);
});

test('imports, benefits, foreign money, assets and periods ask for what they need', async () => {
	await go(p, co.at('/expenses?new=1'));
	await fill(p, { '#ex-supplier': 'Bavaria Technik', '#ex-country': 'DE' });
	for (const x of ['reverse_charge', 'import_goods', 'exempt', 'zero', 'out_of_scope', 'standard']) {
		await fill(p, { '#ex-treatment': x });
		await settle(p, 60);
		await fits(p);
	}
	await fill(p, { '#ex-treatment': 'import_goods' });
	await fill(p, { '#ex-permit': '101-55', '#ex-import-value': '4000', '#ex-currency': 'EUR' });
	await settle(p);
	await fill(p, { '#ex-fx': '4', '#ex-doc': 'BT-5', '#ex-desc': 'Machine', '#ex-net': '1000', '#ex-date': day(-4), '#ex-category': 'other' });
	await submit(p);
	await agree(p);
	assert.ok((await expenses()).some((x) => x.supplier_name === 'Bavaria Technik'), await p.locator('body').innerText().then((s) => s.slice(-1500)));
	await go(p, co.at('/expenses?new=1'));
	await fill(p, { '#ex-supplier': 'Daman', '#ex-doc': 'DM-1', '#ex-desc': 'Health cover', '#ex-category': 'employee_benefits', '#ex-net': '12000', '#ex-date': day(-20) });
	await pick(p, '#ex-benefit-exception', /insurance/i);
	await fill(p, { '#ex-benefit-spouses': '1', '#ex-benefit-children': '2' });
	await pick(p, '#ex-benefit-exception', /contract|policy/i);
	await fill(p, { '#ex-benefit-file': 'HR-7' });
	await p.locator('dialog[open] label').filter({ hasText: 'Covers a period' }).click();
	await fill(p, { '#ex-svc-start': day(-20), '#ex-svc-end': day(340) });
	await submit(p);
	await agree(p);
	await go(p, co.at('/expenses?new=1'));
	await fill(p, { '#ex-supplier': 'Falcon Motors', '#ex-doc': 'FM-1', '#ex-desc': 'Delivery van', '#ex-net': '90000', '#ex-date': day(-20), '#ex-trn': '100555666700003' });
	await p.locator('dialog[open] label').filter({ hasText: 'Capital purchase' }).click();
	await fill(p, { '#ex-life': '60' });
	await submit(p);
	await agree(p);
	await go(p, co.at('/accounting?tab=assets'));
	await sees(p, /van|Falcon Motors/i);
});

test('a bill is paid in parts, holds a retention, takes a credit and the supplier’s bad-debt notice', async () => {
	const b = await bill(co, 'Falcon Steel LLC', 10000, { pay_later: true, due_date: day(10), supplier_trn: '100999888700003', supplier_id: supplier });
	await co('POST', 'expenses', { date: day(-3), supplier_name: 'Falcon Steel LLC', supplier_trn: '100999888700003', supplier_country: 'AE', document_number: 'CN-1', description: 'Returned bars', category: 'other', currency: 'AED', net_amount: '1000', vat_amount: '50', treatment: 'standard', recoverable_percent: '100', credit_note: true, original_document: b.document_number, pay_later: true });
	await go(p, co.at(`/expenses?open=${b.id}`));
	await fill(p, { '#bret-percent': '10' });
	await press(p, 'Hold back');
	await sees(p, '1,000.00');
	await fill(p, { '#pay-date': day(), '#pay-amount': '4000', '#pay-method': 'bank_transfer', '#pay-ref': 'TT-1' });
	await press(p, 'Record a payment');
	let now = (await expenses()).find((x) => x.id === b.id);
	// 10,500 less the 1,000 held back and the 4,000 paid.
	assert.equal(Number(now.open_balance), 5500);
	await download(p, () => p.locator('dialog[open] button[aria-label="Payment voucher"]').first().click());
	await settle(p, 400);
	await p.locator('#pay-credit').selectOption({ index: 1 });
	await press(p, /^Apply$/);
	now = (await expenses()).find((x) => x.id === b.id);
	assert.equal(Number(now.open_balance), 4450);
	await press(p, 'Release');
	await p.locator('dialog[open] summary').filter({ hasText: 'bad-debt notice' }).click();
	await fill(p, { '#notice-date': day(), '#notice-amount': '100' });
	await press(p, 'Record the notice');
	await p.locator('dialog[open] button[aria-label="Remove payment"]').first().click();
	await agree(p);
	await dismiss(p);
	// The check of the supply itself (FTA Decision 13/2026).
	await go(p, co.at(`/expenses?open=${b.id}`));
	await p.locator('dialog[open] details summary').first().click();
	if (await p.locator('#sc-reason').isVisible().catch(() => false)) {
		await fill(p, { '#sc-reason': 'Only yard with this gauge' });
		for (const l of ['A third party pays', 'Paid in cash', 'acts as an intermediary', 'in line with the market', 'licensed act']) await p.locator('dialog[open] label').filter({ hasText: l }).last().click();
		await fill(p, { '#sc-pay': 'Group treasury', '#sc-cash': 'Site purchase', '#sc-mid': 'Agent of the mill' });
		await press(p, 'Save the checks');
	}
});

test('the present version of a supplier brings its payment terms too', async () => {
	const made = await co('POST', 'suppliers', { name: 'Two Editors LLC', payment_terms: { days: 30, end_of_month: false } });
	const path = `suppliers/${made.id}`;
	await go(p, co.at(`/${path}`));
	await fill(p, { '#sup-email': 'pay@editors.example.com' });
	await co('PUT', path, { ...(await co('GET', path)).supplier, payment_terms: { days: 60, end_of_month: false } }); // the other one was first
	await submit(p, form);
	await press(p, 'Load the present version');
	assert.equal(await p.locator('#sup-terms-days').inputValue(), '60');
	await p.locator('main label').filter({ hasText: /end of (the )?month/i }).first().click();
	await submit(p, form);
	const { days, end_of_month } = (await co('GET', path)).supplier.payment_terms;
	assert.deepEqual([Number(days), end_of_month], [60, true]);
});

test('due bills go to the bank in one file, and the remittance to the supplier', async () => {
	await bill(co, 'Print House LLC', 5200, { supplier_id: who.print.id, supplier_trn: '100222333555003', pay_later: true, due_date: day(2) });
	await go(p, co.at('/supplier-payments'));
	await press(p, 'Payment rules', 'main');
	await fill(p, { '#pr-threshold': '50000', '#pr-purpose': 'GDS' });
	await pick(p, '#pr-delim', /;|semicolon/i);
	await press(p, 'Add column');
	await submit(p);
	await dismiss(p);
	await press(p, 'New payment batch', 'main');
	await pick(p, '#pb-account', 'ENBD Current');
	await fill(p, { '#pb-date': day(1), '#pb-due': day(30) });
	await press(p, 'Next');
	await sees(p, 'Print House LLC');
	await p.locator('dialog[open] input[type=checkbox]').first().click();
	await p.locator('dialog[open] input[type=checkbox]').first().click();
	await press(p, 'Select all ready');
	await press(p, 'Next');
	await fill(p, { '#pb-note': 'December run' });
	await press(p, 'Create batch');
	await p.waitForURL(/\/supplier-payments\/[0-9a-f-]{36}$/);
	const id = idIn('supplier-payments');
	assert.match((await download(p, () => press(p, 'pain.001', 'main'))).suggestedFilename(), /xml$/);
	assert.match((await download(p, () => press(p, /^CSV$/, 'main'))).suggestedFilename(), /csv$/);
	await press(p, 'Mark sent', 'main');
	await agree(p);
	await press(p, 'Email remittance advice', 'main');
	await agree(p);
	await mail('pay@print.example.com', /5,460\.00/);
	const batch = await co('GET', `payment-batches/${id}`);
	assert.equal(batch.status, 'sent');
	const late = await bill(co, 'Print House LLC', 700, { supplier_id: who.print.id, supplier_trn: '100222333555003', pay_later: true, due_date: day(2) });
	const second = await co('POST', 'payment-batches', { account_id: bank.id, expense_ids: [late.id], method: 'cheque' });
	await go(p, co.at(`/supplier-payments/${second.id}`));
	await press(p, 'Cancel batch', 'main');
	await agree(p, 'Wrong date');
	await go(p, co.at('/supplier-payments'));
	await sees(p, 'PAY-00001', 'main');
});

test('the supplier answers its order and sends the invoice through the portal', async () => {
	const po = await co('POST', 'purchase-orders', { supplier: { name: 'Print House LLC', trn: '100222333555003', email: 'pay@print.example.com' }, supplier_id: who.print.id, issue_date: day(-2), currency: 'AED', lines: [{ description: 'Brochures', quantity: '500', unit_code: 'C62', unit_price: '4', tax_category: 'S' }] });
	const po2 = await co('POST', 'purchase-orders', { supplier: { name: 'Print House LLC', trn: '100222333555003' }, supplier_id: who.print.id, issue_date: day(-2), currency: 'AED', lines: [{ description: 'Posters', quantity: '50', unit_code: 'C62', unit_price: '4', tax_category: 'S' }] });
	for (const x of [po, po2]) await co('POST', `purchase-orders/${x.id}/mark-sent`, {});
	await go(p, co.at(`/suppliers/${who.print.id}`));
	await pick(p, '#portal-expiry', /./);
	await press(p, 'Create portal link', 'main');
	const link = await p.locator('main input[readonly][value*="/sp/"], main input[readonly]').first().inputValue();
	await press(p, 'Email link', 'main');
	await fill(p, { '#portal-to': 'pay@print.example.com' });
	await submit(p);
	const guest = await open();
	await go(guest, link);
	await sees(guest, 'Brochures');
	await press(guest, 'Acknowledge');
	await fill(guest, { 'dialog[open] textarea': 'On its way' });
	await submit(guest);
	await press(guest, 'Reject');
	await fill(guest, { 'dialog[open] textarea': 'Out of paper' });
	await submit(guest);
	const answers = await Promise.all([po, po2].map(async (x) => (await co('GET', `purchase-orders/${x.id}`)).supplier_ack));
	assert.deepEqual(answers.map((a) => a.decision ?? a.status).sort(), ['accepted', 'rejected']);
	await press(guest, 'Send invoice');
	await fill(guest, { 'dialog[open] input[type=file]': { name: 'invoice.pdf', mimeType: 'application/pdf', buffer: PDF } });
	await submit(guest);
	for (const tab of ['Invoices', 'Payments', 'Orders']) {
		await guest.locator('[role=tab]').filter({ hasText: tab }).click();
		await settle(guest);
		await fits(guest, tab);
	}
	const taken = (answers[0].decision ?? answers[0].status) === 'accepted' ? po : po2;
	await go(p, co.at(`/purchase-orders/${taken.id}`));
	await sees(p, 'On its way');
	await go(p, co.at('/documents'));
	await sees(p, 'invoice.pdf');
	await go(guest, link.replace(/#.*/, '#wrong'));
});

test('photos and files wait in the inbox until they become a purchase', async () => {
	await go(p, co.at('/documents'));
	await p.locator('main input[type=file][multiple]').first().setInputFiles([{ name: 'receipt.png', mimeType: 'image/png', buffer: await picture(p) }, { name: 'bill.pdf', mimeType: 'application/pdf', buffer: PDF }]);
	await sees(p, 'bill.pdf');
	await drop(p, p.locator('main .drop'), { name: 'dropped.pdf', mimeType: 'application/pdf', buffer: PDF });
	await sees(p, 'dropped.pdf');
	await press(p, 'Photograph pages', 'main');
	const pages = p.locator('dialog[open] input[type=file]');
	await pages.setInputFiles([{ name: 'one.png', mimeType: 'image/png', buffer: await picture(p) }, { name: 'two.png', mimeType: 'image/png', buffer: await picture(p) }]);
	await settle(p);
	await p.locator('dialog[open] button[aria-label="Move down"]').first().click();
	await p.locator('dialog[open] button[aria-label="Move up"]').last().click();
	await p.locator('dialog[open] button[aria-label="Remove page"]').last().click();
	await p.locator('dialog[open] button.primary').last().click();
	await settle(p, 500);
	await dismiss(p);
	await p.locator('main button').filter({ hasText: 'bill.pdf' }).last().click();
	await settle(p);
	await fill(p, { '#ex-date': day(-1), '#ex-supplier': 'DEWA', '#ex-doc': 'D-9', '#ex-desc': 'Electricity', '#ex-category': 'utilities', '#ex-net': '800' });
	await submit(p);
	await agree(p);
	assert.ok((await expenses()).some((x) => x.document_number === 'D-9' && x.has_attachment));
	// The browser reads a photo itself; what is of no use goes to the trash.
	await p.locator('main button').filter({ hasText: 'receipt.jpg' }).last().click();
	await settle(p);
	await press(p, /^Move to trash$/);
	await agree(p);
	assert.equal((await co('GET', 'documents')).some((d) => d.filename === 'receipt.jpg'), false);
	for (const tab of await p.locator('main [role=tab]').all()) {
		await tab.click();
		await settle(p, 60);
	}
});

test('a supplier’s e-invoice is uploaded, read and recorded once', async () => {
	// The other side's own invoice in PINT AE, addressed to this company.
	const seller = await company(p, { legal_name: 'Falcon Steel LLC', trn: '100999888700003', legal_id: '7654322' });
	const buyer = await seller('POST', 'customers', { kind: 'business', name: 'Al Noor Trading LLC', legal_name: 'Al Noor Trading LLC', trn: '100123456700003', address: DUBAI });
	const sale = await invoice(seller, buyer, [line('Steel bars', '3000')]);
	await go(p, seller.at(`/invoices/${sale.id}`));
	const xml = await download(p, () => press(p, 'Download XML', 'main'));
	await go(p, co.at('/purchases'));
	await p.locator('main input[type=file]').setInputFiles({ name: 'falcon.xml', mimeType: 'application/xml', buffer: await contents(xml) });
	await settle(p, 400);
	if (!(await p.locator('dialog[open]').count())) await p.locator('main button').filter({ hasText: 'Falcon Steel' }).first().click();
	await settle(p);
	await sees(p, '3,150.00');
	await fill(p, { '#inb-cat': 'other' });
	await settle(p);
	if (await p.locator('#inb-confirm').count()) await fill(p, { '#inb-confirm': 'Checked by phone' });
	await download(p, () => press(p, 'Download XML'));
	await press(p, 'Create expense');
	await agree(p);
	assert.ok((await expenses()).some((x) => x.document_number === sale.number));
	const stranger = await seller('POST', 'customers', { kind: 'business', name: 'Somebody Else LLC', legal_name: 'Somebody Else LLC', trn: '100765432100003', address: DUBAI });
	const wrong = await invoice(seller, stranger, [line('Not ordered', '90')]);
	await go(p, seller.at(`/invoices/${wrong.id}`));
	const other = await download(p, () => press(p, 'Download XML', 'main'));
	await go(p, co.at('/purchases'));
	await p.locator('main input[type=file]').setInputFiles({ name: 'other.xml', mimeType: 'application/xml', buffer: await contents(other) });
	await settle(p, 400);
	if (!(await p.locator('dialog[open]').count())) await p.locator('main button').filter({ hasText: 'Falcon Steel' }).first().click();
	await settle(p);
	await sees(p, 'Needs review', p.locator('dialog[open]').last()); // it is for somebody else
	await press(p, 'Dismiss');
	await agree(p);
	assert.equal((await expenses()).some((x) => x.document_number === wrong.number), false);
	await go(p, co.at('/purchases'));
	await press(p, 'Create inbox address', 'main');
	await agree(p);
	await press(p, /^Copy$/, 'main');
	await press(p, 'Turn off', 'main');
	await agree(p);
	await p.locator('main input[type=file]').setInputFiles({ name: 'broken.xml', mimeType: 'application/xml', buffer: Buffer.from('<Invoice/>') });
	await settle(p, 300);
});

test('an order says which of two suppliers of one name it is for', async () => {
	const twin = (trn) => co('POST', 'suppliers', { name: 'Al Futtaim Supplies', trn, address: DUBAI, allow_duplicate: true });
	const [first, second] = [await twin('100444555600003'), await twin('100444555700003')];
	await go(p, co.at('/purchase-orders/new'));
	await fill(p, { '#po-sup-name': 'Al Futtaim Supplies' });
	await p.locator('#po-sup-name').press('Tab');
	await sees(p, 'Which supplier is it for?');
	await fill(p, { '#po-sup-profile': second.id });
	assert.equal(await p.locator('#po-sup-trn').inputValue(), '100444555700003');
	await fill(p, { '#po-date': day(), '#po-desc-0': 'Shelves', '#po-qty-0': '2', '#po-price-0': '150' });
	await submit(p, form);
	await p.waitForURL(/\/purchase-orders\/[0-9a-f-]{36}$/);
	assert.equal((await co('GET', `purchase-orders/${idIn('purchase-orders')}`)).supplier_id, second.id);
	// One sent without saying so is asked about on its own page.
	const vague = await co('POST', 'purchase-orders', { supplier: { name: 'Al Futtaim Supplies' }, issue_date: day(), currency: 'AED', lines: [{ description: 'Hooks', quantity: '10', unit_code: 'C62', unit_price: '3', tax_category: 'S' }] });
	await co('POST', `purchase-orders/${vague.id}/mark-sent`, {});
	await go(p, co.at(`/purchase-orders/${vague.id}`));
	const which = p.locator('main .which');
	await which.locator('select').selectOption(first.id);
	await press(p, /^Save$/, which);
	assert.equal((await co('GET', `purchase-orders/${vague.id}`)).supplier_id, first.id);
	assert.equal(await which.count(), 0);
});

test('goods from abroad are received by batch and serial number and billed with their customs value', async () => {
	const goods = (name, tracking) => co('POST', 'items', { name, item_type: 'G', unit_code: 'H87', tax_category: 'S', currency: 'AED', hs_code: '340111', price: '20', cost: '10', track_stock: true, tracking });
	const [cream, scale] = [await goods('Hand cream', 'batch'), await goods('Kitchen scale', 'serial')];
	const row = (item, quantity) => ({ item_id: item.id, description: item.name, quantity, unit_code: 'H87', unit_price: '10', tax_category: 'S' });
	const po = await co('POST', 'purchase-orders', { supplier: { name: 'Lotus Cosmetics Sarl', country: 'FR' }, issue_date: day(-5), currency: 'AED', lines: [row(cream, '30'), row(scale, '2')] });
	await co('POST', `purchase-orders/${po.id}/mark-sent`, {});
	await go(p, co.at(`/purchase-orders/${po.id}`));
	await press(p, 'Receive goods', 'main');
	const box = p.locator('dialog[open]').last();
	await submit(p);
	await sees(p, 'Some fields need attention', box);
	assert.doesNotMatch(await box.locator('.summary').innerText(), /›/, 'by the names on the screen');
	const [batch, serials] = await box.locator('.lots-row').all();
	if (!(await batch.locator('input[type=date]').count())) await press(p, /batch/i, batch);
	await batch.locator('label.l input').fill('HC-7');
	await batch.locator('input[type=date]').fill(day(400));
	await batch.locator('label.q input').fill('30');
	const code = serials.locator('input').last();
	for (const s of ['KS-1', 'KS-2']) (await code.fill(s), await code.press('Enter')); // as fast as a scanner
	await serials.locator('.chips li').nth(1).waitFor();
	await submit(p);
	assert.equal((await co('GET', `purchase-orders/${po.id}`)).status, 'received');
	await press(p, 'Create purchase', 'main');
	await fill(p, { '#po-bill-date': day(-1), '#po-bill-number': 'LC-55' });
	for (const how of ['not_declared', 'paid_at_customs', 'reverse_charge']) await fill(p, { '#po-customs-0': how, '#po-customs-1': how });
	await fill(p, { '#po-import-0': '350', '#po-bill-permit': '101-77' });
	await submit(p);
	await agree(p);
	assert.equal(await booked('LC-55'), 1);
});

test('a received e-invoice takes over what was entered for the expected bill, and lets it be changed', async () => {
	const seller = await company(p, { legal_name: 'Harbour Towers LLC', trn: '100888999100003', legal_id: '7654377' });
	const buyer = await seller('POST', 'customers', { kind: 'business', name: 'Al Noor Trading LLC', legal_name: 'Al Noor Trading LLC', trn: '100123456700003', address: DUBAI });
	const project = await co('POST', 'projects', { name: 'Harbour office', billing: 'non_billable' });
	await co('POST', 'recurring-bills', { name: 'Rent', frequency: 'monthly', interval: 1, start_date: day(), book: false, bill: {
		supplier_name: 'Harbour Towers LLC', supplier_trn: '100888999100003', description: 'Office rent', category: 'rent', currency: 'AED', net_amount: '3000', vat_amount: '150', treatment: 'standard', project_id: project.id, private_percent: '10'
	} });
	await co('POST', 'automation/run', {});
	assert.equal((await expenses()).find((x) => x.supplier_name === 'Harbour Towers LLC')?.approval, 'expected');
	const rent = await invoice(seller, buyer, [line('Office rent', '3020')]);
	await go(p, seller.at(`/invoices/${rent.id}`));
	const xml = await download(p, () => press(p, 'Download XML', 'main'));
	await go(p, co.at('/purchases'));
	await p.locator('main input[type=file]').setInputFiles({ name: 'rent.xml', mimeType: 'application/xml', buffer: await contents(xml) });
	await settle(p, 400);
	if (!(await p.locator('dialog[open]').count())) await p.locator('main button').filter({ hasText: 'Harbour Towers' }).first().click();
	await sees(p, 'Taken over from the expected bill');
	assert.deepEqual([await p.locator('#kept-l0-cat').inputValue(), await p.locator('#kept-project').inputValue(), Number(await p.locator('#kept-private').inputValue())], ['rent', project.id, 10]);
	await fill(p, { '#kept-start': day(), '#kept-end': day(30), '#kept-private': '20' });
	if (await p.locator('#inb-confirm').count()) await fill(p, { '#inb-confirm': 'Checked by phone' });
	await press(p, 'Create expense');
	await agree(p);
	const [one, ...more] = (await expenses()).filter((x) => x.supplier_name === 'Harbour Towers LLC');
	assert.equal(more.length, 0, 'the expected bill is gone');
	const got = await co('GET', `expenses/${one.id}`);
	assert.deepEqual([got.document_number, got.category, got.project_id, Number(got.private_percent), got.service_end, Number(got.net_amount)], [rent.number, 'rent', project.id, 20, day(30), 3020]);
});

test('bills and journals that repeat are scheduled', async () => {
	await go(p, co.at('/recurring?kind=bill'));
	await press(p, 'New recurring bill', 'main');
	await fill(p, { '#rs-supplier': 'du Telecom', '#rs-trn': '100111222333003', '#rs-desc': 'Office internet', '#rs-cat': 'utilities', '#rs-net': '799', '#rs-vat': '39.95', '#rs-freq': 'monthly', '#rs-name': 'Internet', '#rs-start': day(-70) });
	// Bills of past dates are asked about, by name; Esc goes back to the button that asked.
	await submit(p);
	const asked = await p.locator('dialog[open] h2').last().innerText();
	assert.equal(await p.getByRole('dialog', { name: asked, exact: true }).count(), 1, asked);
	await p.keyboard.press('Escape');
	await settle(p);
	assert.equal(await p.evaluate(() => document.activeElement?.getAttribute('type')), 'submit');
	await fill(p, { '#rs-start': day() });
	await submit(p);
	await co('POST', 'automation/run', {});
	await go(p, co.at('/recurring?kind=bill'));
	await sees(p, 'Internet');
	await p.locator('main button').filter({ hasText: 'Internet' }).last().click();
	await settle(p);
	await press(p, /^Pause$/);
	await go(p, co.at('/recurring?kind=bill'));
	await p.locator('main button').filter({ hasText: 'Internet' }).last().click();
	await settle(p);
	await press(p, 'Resume');
	await dismiss(p);
	// The expected bill becomes a booked one with the supplier's number.
	const expected = (await expenses()).find((x) => x.supplier_name === 'du Telecom');
	assert.equal(expected?.approval, 'expected');
	await go(p, co.at(`/expenses?open=${expected.id}`));
	await fill(p, { '#xp-number': 'DU-88', '#xp-date': day() });
	await press(p, 'Record the supplier');
	await agree(p);
	assert.ok((await expenses()).some((x) => x.document_number === 'DU-88' && !x.approval));
});

test('an employee claims a receipt; it is rejected once, corrected and approved', async () => {
	const q = await join(p, co, 'Anil Menon', 'employee');
	await q.waitForURL(new RegExp(`${co.id}/claims`));
	await press(q, 'New claim', 'main');
	await fill(q, { '#ecl-title': 'Site visit' });
	await press(q, 'Add receipt');
	await fill(q, { '#rc-merchant': 'Careem', '#rc-date': day(-1), '#rc-amount': '105', '#rc-vat': '5', '#rc-category': 'travel', '#rc-notes': 'To the client' });
	await q.locator('dialog[open] summary').first().click();
	await fill(q, { '#rc-trn': '100222333444003', '#rc-number': 'C-1' });
	await q.locator('dialog[open] input[type=file]').last().setInputFiles({ name: 'taxi.png', mimeType: 'image/png', buffer: await picture(q) });
	await settle(q);
	await submit(q);
	await settle(q);
	await sees(q, '105.00');
	await press(q, 'Submit for approval');
	await agree(q);
	for (const [word, reason] of [['Reject', 'The receipt is unreadable'], ['Approve']]) {
		await go(p, co.at('/claims'));
		await sees(p, 'Site visit');
		await p.locator('main button').filter({ hasText: 'Site visit' }).first().click();
		await settle(p);
		await press(p, new RegExp(`^${word}$`));
		if (reason) {
			await fill(p, { '#ecl-reason': reason });
			await submit(p);
			await go(q, co.at('/claims'));
			await q.locator('main button').filter({ hasText: 'Site visit' }).first().click();
			await settle(q);
			await sees(q, reason);
			await press(q, 'Submit for approval');
			await agree(q);
		} else await agree(p);
	}
	const list = await co('GET', 'claims');
	const claim = (list.items ?? list.claims ?? list.others ?? list).find?.((c) => c.title === 'Site visit');
	assert.equal(claim?.status, 'approved');
});

test('what needs a second person waits for one', async () => {
	await go(p, co.at('/approvals'));
	await p.locator('main form label').first().click();
	await fill(p, { '#apr-threshold': '1000' });
	await submit(p, form);
	await p.locator('main [role=tab]').nth(1).click();
	await settle(p);
	for (const l of await p.locator('main form label').filter({ has: p.locator('input[type=checkbox]') }).all()) await l.click();
	await fill(p, { '#wf-bill-on': 'received', '#wf-qty': '0', '#wf-price': '2' });
	await submit(p, form);
	const { settings: rules } = await co('GET', 'approvals');
	assert.equal(rules.invoices.enabled, true);
	assert.equal(rules.matching.bill_on, 'received');
});

everyPress(p, ['/suppliers', () => `/suppliers/${supplier}`, '/purchase-orders', '/purchases', '/documents', '/claims', '/expenses', '/supplier-payments', '/approvals', '/recurring?kind=bill']);

everyShape(p, 'Purchases', () => ['/suppliers', `/suppliers/${supplier}`, '/purchase-orders', '/purchase-orders/new', '/purchases', '/documents', '/claims', '/expenses', '/supplier-payments', '/approvals'].map((x) => co.at(x)));
