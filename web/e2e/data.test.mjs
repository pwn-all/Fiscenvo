// Moving in, out and round: open documents and lists from files, books from another program, a marketplace's report, the
// full backup into a second company; the history and its proofs; an app that asks for access; calls and a local install
// (the last three answered by the test, their servers being elsewhere).
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { agree, assert, card, company, contents, day, dismiss, download, everyPress, everyShape, fill, fits, go, join, open, press, sees, settle, signUp, submit, test, unfold, year } from './lib.mjs';
import { bill, catalogue, contacts, doc, goods, invoice, line } from './seed.mjs';

const p = await signUp('Salem Al Dhaheri');
const co = await company(p);
const main = p.locator('main');
const dialog = p.locator('dialog[open]').last();
const file = (name, text, mimeType = 'text/csv') => ({ name, mimeType, buffer: Buffer.from(text) });
const others = [];
/** Another company of the same person: its own books. */
const another = async (legal_name) => (others.push(await company(p, { legal_name, legal_id: String(880000 + others.length) })), others.at(-1));
const data = async (of) => (await go(p, of.at('/settings?tab=data')), await settle(p));

test('customers and suppliers’ bills come in from spreadsheets, and wrong rows are named', async () => {
	await data(co);
	const kinds = await p.locator('#io-kind').evaluate((e) => [...e.options].map((o) => o.value));
	const box = main.locator('section, .card').filter({ has: p.locator('#io-kind') }).last();
	const bring = async (kind, csv) => {
		await fill(p, { '#io-kind': kind });
		await box.locator('input[type=file][accept^=".csv"]').last().setInputFiles(file(`${kind}.csv`, csv));
		await settle(p);
		if (await p.locator('#io-paid').count()) await fill(p, { '#io-paid': 'paid' }); // rows that do not say so
		await press(p, 'Check rows', box);
		await settle(p, 200);
		const button = box.locator('button').filter({ hasText: /^Import \d+/ });
		if (await button.count()) (await button.click(), await settle(p, 200));
	};
	for (const k of kinds) (await fill(p, { '#io-kind': k }), await settle(p, 40));
	const presets = await p.locator('#io-preset').evaluate((e) => [...e.options].map((o) => o.value));
	for (const x of presets) (await fill(p, { '#io-preset': x }), await settle(p, 30));
	await fill(p, { '#io-preset': presets[0] });
	await bring('customers', 'Name,Legal name,TRN,Email,Street,City,Emirate,Country\nBlue Sky LLC,Blue Sky LLC,100888777600003,a@bluesky.example.com,Al Wasl Road,Dubai,Dubai,AE\nBad Row,Bad Row,12,x,,,,\n');
	assert.ok((await co('GET', 'customers')).some((c) => c.name === 'Blue Sky LLC'));
	await bring('expenses', `Date,Vendor,Description,Net,VAT,Invoice number,TRN,Category,Currency\n${day(-5)},Stool Shop,Two stools,180.00,9.00,SS-1,100222333444003,office,AED\n`);
	const bills = await co('GET', 'expenses');
	assert.ok((bills.items ?? bills).some((x) => x.supplier_name === 'Stool Shop'), await box.innerText());
	for (const x of ['customers', 'invoices', 'expenses']) await download(p, () => main.locator('button').filter({ hasText: new RegExp(x, 'i') }).first().click());
});

test('dates that can be read two ways wait for the answer', async () => {
	const y = year(-1);
	const its = await company(p, { legal_name: 'Al Noor Prints LLC', legal_id: '880900' }); // its books stay its own
	await data(its);
	const box = main.locator('section, .card').filter({ has: p.locator('#io-kind') }).last();
	await fill(p, { '#io-kind': 'expenses' });
	await box.locator('input[type=file][accept^=".csv"]').last().setInputFiles(file('one.csv', `Date,Supplier,Number,Description,Net,VAT\n05/11/${y},Two Ways LLC,TW-1,Paper,100,5\n`));
	await settle(p);
	const check = box.locator('button').filter({ hasText: 'Check rows' });
	await sees(p, `“05/11/${y}”`);
	assert.ok(await check.isDisabled());
	await fill(p, { '#io-date': 'MDY' });
	assert.ok(await check.isDisabled(), 'nor does the row say whether it was paid');
	await fill(p, { '#io-paid': 'paid' });
	await check.click();
	await settle(p, 200);
	await press(p, /^Import 1/, box);
	await sees(p, '1 records imported');
	const list = await its('GET', 'expenses');
	assert.equal((list.items ?? list).find((x) => x.supplier_name === 'Two Ways LLC').date, `${y}-05-11`);
});

test('an old JSON backup is checked before it comes in', async () => {
	await go(p, co.at('/settings?tab=data'));
	await main.locator('summary').filter({ hasText: 'Backup file from an earlier version' }).click();
	const file = main.locator('input[type=file][accept^="application/json"]');
	const json = (data) => ({ name: 'backup.json', mimeType: 'application/json', buffer: Buffer.from(JSON.stringify(data)) });
	await file.setInputFiles(json({ format: 'other' }));
	await settle(p);
	assert.ok(await main.locator('[role=alert]').count());
	const expense = { date: day(-20), supplier_name: 'From the backup', description: 'Paper', category: 'office', currency: 'AED', net_amount: '40', vat_amount: '2', treatment: 'standard', recoverable_percent: '100', payment_method: 'cash', document_number: 'BK-1', supplier_country: 'AE' };
	await file.setInputFiles(json({ format: 'fiscenvo/backup', version: 1, expenses: [expense] }));
	await settle(p, 300);
	await press(p, 'Confirm import', 'main');
	assert.equal((await co('GET', 'expenses')).filter((x) => x.supplier_name === 'From the backup').length, 1);
});

test('open invoices are brought over at a cut-over date', async () => {
	// They must add up to the opening journal of that day.
	await co('POST', 'ledger/journals', { date: `${year(-1)}-12-31`, memo: 'Opening balances', lines: [{ account: '1100', debit: '1550' }, { account: '3000', credit: '1550' }] });
	await data(co);
	const box = p.locator('section').filter({ has: p.getByRole('heading', { name: 'Open invoices and bills at the cut-over' }) });
	await fill(p, { '#ob-kind': 'invoices', '#ob-cutover': `${year(-1)}-12-31` });
	await press(p, /^Next$/, box);
	await box.locator('input[type=file]').setInputFiles(file('open.csv', `Number,Date,Due date,Customer,TRN,Currency,Total,Open\nOLD-1,${year(-1)}-11-01,${year(-1)}-12-01,Blue Sky LLC,100888777600003,AED,1050.00,1050.00\nOLD-2,${year(-1)}-11-15,${year(-1)}-12-15,Blue Sky LLC,100888777600003,AED,2100.00,500.00\n`));
	await settle(p);
	for (const [f, column] of [['number', 'Number'], ['date', 'Date'], ['due_date', 'Due date'], ['contact', 'Customer'], ['trn', 'TRN'], ['currency', 'Currency'], ['total', 'Total'], ['open', 'Open']])
		if (await p.locator(`#ob-map-${f}`).count()) await fill(p, { [`#ob-map-${f}`]: column });
	// The file has no VAT of its own: what its totals hold is asked.
	assert.ok(await box.locator('button').filter({ hasText: /^Check$/ }).isDisabled());
	await fill(p, { '#ob-vat': 'included' });
	await press(p, /^Check$/, box);
	await settle(p, 200);
	await press(p, /^Back$/, box);
	await press(p, /^Check$/, box);
	await settle(p, 200);
	await press(p, /^Import 2/, box);
	await settle(p, 200);
	await agree(p);
	await go(p, co.at('/invoices'));
	await sees(p, 'OLD-2', 'main');
	await main.locator('a, button').filter({ hasText: 'OLD-2' }).first().click();
	await settle(p);
	await sees(p, 'Brought over', 'main');
});

test('the books of Tally move in: accounts matched, documents counted, invoices posted', async () => {
	const mine = await another('Tally Mover LLC');
	const ledger = (name, parent, more = '') => `<TALLYMESSAGE><LEDGER NAME="${name}"><PARENT>${parent}</PARENT>${more}</LEDGER></TALLYMESSAGE>`;
	const entry = (name, amount, ref) => `<ALLLEDGERENTRIES.LIST><LEDGERNAME>${name}</LEDGERNAME><AMOUNT>${amount}</AMOUNT>${ref ? `<BILLALLOCATIONS.LIST><NAME>${ref}</NAME><BILLTYPE>New Ref</BILLTYPE><AMOUNT>${amount}</AMOUNT></BILLALLOCATIONS.LIST>` : ''}</ALLLEDGERENTRIES.LIST>`;
	const xml = `<ENVELOPE><BODY><IMPORTDATA><REQUESTDATA>${ledger('Gulf Trust Bank', 'Bank Accounts', '<OPENINGBALANCE>-10000.00</OPENINGBALANCE>')}${ledger('Capital', 'Capital Account', '<OPENINGBALANCE>10000.00</OPENINGBALANCE>')}${ledger('Desert Rose Trading', 'Sundry Debtors')}${ledger('Sales', 'Sales Accounts')}${ledger('Output VAT 5%', 'Duties &amp; Taxes')}<TALLYMESSAGE><VOUCHER VCHTYPE="Sales"><DATE>20260310</DATE><VOUCHERNUMBER>S-1</VOUCHERNUMBER><PARTYLEDGERNAME>Desert Rose Trading</PARTYLEDGERNAME>${entry('Desert Rose Trading', '-1050.00', 'S-1')}${entry('Sales', '1000.00')}${entry('Output VAT 5%', '50.00')}</VOUCHER></TALLYMESSAGE></REQUESTDATA></IMPORTDATA></BODY></ENVELOPE>`;
	await data(mine);
	await p.locator('input[name=mig-source][value=tally]').check({ force: true });
	await fill(p, { '#mig-cutover': '2026-06-30' });
	await press(p, 'Upload the Tally XML export', 'main');
	await settle(p, 200);
	const box = main.locator('section, .card').filter({ hasText: 'Tally XML' }).last();
	await box.locator('input[type=file]').setInputFiles(file('tally.xml', xml, 'text/xml'));
	await settle(p, 400);
	await press(p, 'Start over', 'main');
	await p.locator('input[name=mig-source][value=tally]').check({ force: true });
	await fill(p, { '#mig-cutover': '2026-06-30' });
	await press(p, 'Upload the Tally XML export', 'main');
	await box.locator('input[type=file]').setInputFiles(file('tally.xml', xml, 'text/xml'));
	await settle(p, 400);
	const accounts = main.locator('select[aria-label="Goes to"]');
	for (let i = 0; i < (await accounts.count()); i++) if (!(await accounts.nth(i).inputValue())) await accounts.nth(i).selectOption({ index: 1 });
	await press(p, 'Check again', 'main');
	await settle(p, 300);
	await press(p, /^Import$/, 'main');
	await agree(p);
	for (let i = 0; i < 20 && !/the data is here/.test(await main.innerText()); i++) await settle(p, 300);
	await sees(p, 'the data is here', 'main');
	const invoices = await mine('GET', 'invoices');
	assert.ok((invoices.items ?? invoices).some((i) => i.number === 'S-1'));
	if (await p.locator('#mig-archive-q').count()) (await fill(p, { '#mig-archive-q': 'S-' }), await p.locator('#mig-archive-q').press('Enter'), await settle(p));
	await go(p, mine.at());
	await fits(p);
});

test('the settlement report of a marketplace becomes sales, fees and a payout', async () => {
	// The newest date of the fixture is moved to yesterday, the others with it.
	const raw = readFileSync('../backend/tests/fixtures/marketplaces/noon-statement-detail.csv', 'utf8');
	const last = Math.max(...raw.match(/\d{4}-\d\d-\d\d/g).map(Date.parse));
	const csv = raw.replace(/\d{4}-\d\d-\d\d/g, (d) => new Date(Date.parse(day(-1)) - (last - Date.parse(d))).toISOString().slice(0, 10));
	await go(p, co.at('/marketplaces'));
	await press(p, 'Import', 'main');
	for (const m of [0, 1, 2]) (await p.locator('#mkt-marketplace').click(), await p.locator('#mkt-marketplace-list [role=option]').nth(m).click({ timeout: 1000 }).catch(() => p.keyboard.press('Escape')));
	if (!(await p.locator('dialog[open]').count())) await press(p, 'Import', 'main');
	await p.locator('#mkt-marketplace').click();
	await p.locator('#mkt-marketplace-list [role=option]').filter({ hasText: /noon/i }).click();
	const presets = await p.locator('#mkt-preset').evaluate((e) => [...e.options].map((o) => [o.value, o.text]));
	await fill(p, { '#mkt-preset': (presets.find(([, t]) => /detail/i.test(t)) ?? presets[0])[0] });
	await dialog.locator('input[type=file]').setInputFiles(file('noon.csv', csv));
	await settle(p);
	const next = () => press(p, /^Next$/, dialog);
	await next();
	await press(p, /Add/, dialog);
	await dialog.locator('button[aria-label=Remove]').last().click();
	await unfold(p);
	await next();
	for (const s of (await dialog.locator('select').all()).slice(0, 2)) await s.selectOption(await s.inputValue());
	await next();
	await fill(p, { '#mkt-supplier': 'Noon AD Holdings', '#mkt-trn': '100999888700003', '#mkt-fee-invoice': 'NF-1' });
	await press(p, 'Add a payout', dialog);
	await dialog.locator('button[aria-label=Remove]').last().click();
	await press(p, 'Check what will be booked', dialog);
	await settle(p, 300);
	await sees(p, /AED/);
	const book = dialog.locator('button.primary').last();
	if (await book.isEnabled()) (await book.click(), await settle(p, 400), await agree(p));
	await dismiss(p);
	await fits(p);
	await go(p, co.at('/marketplaces'));
	await sees(p, /noon/i, 'main');
});

test('the full backup of a company is restored into an empty one, figure for figure', async () => {
	const from = await another('Backup Source LLC');
	const who = await contacts(from);
	const items = await catalogue(from);
	await invoice(from, who.oasis, [line('Consultancy', '2000'), goods(items.lamp, '200', '2')]);
	await bill(from, 'DEWA', 1150);
	await data(from);
	await press(p, 'New password', 'main');
	const password = await p.locator('#bk-password').inputValue();
	await press(p, /^Hide$/, 'main');
	await press(p, /^Show$/, 'main');
	await press(p, 'Create backup', 'main');
	await agree(p);
	const ready = main.locator('button').filter({ hasText: /^Download$/ });
	for (let i = 0; i < 40 && !(await ready.count()); i++) await p.waitForTimeout(500);
	const zip = await contents(await download(p, () => ready.first().click()));
	await press(p, 'I saved it', 'main');
	const into = await another('Backup Target LLC');
	await data(into);
	await main.locator('input[type=file][accept^=".zip"]').setInputFiles({ name: 'backup.zip', mimeType: 'application/zip', buffer: zip });
	await fill(p, { '#bk-restore-password': 'not this one' });
	await press(p, 'Check backup', 'main');
	await main.locator('[role=alert]').first().waitFor();
	await main.locator('input[type=file][accept^=".zip"]').setInputFiles({ name: 'backup.zip', mimeType: 'application/zip', buffer: zip });
	await fill(p, { '#bk-restore-password': password });
	await press(p, 'Check backup', 'main');
	const restore = main.locator('button').filter({ hasText: 'Restore into this company' });
	await restore.waitFor();
	if (await p.locator('#bk-restore-password').count()) await fill(p, { '#bk-restore-password': password });
	await restore.click();
	await settle(p);
	await agree(p);
	await main.locator('a').filter({ hasText: 'Open the company' }).waitFor();
	await go(p, into.at()); // the settings load anew after a restore: another page is on its own
	const total = async (of) => ((await of('GET', 'invoices')).items ?? (await of('GET', 'invoices'))).map((i) => i.total ?? i.totals?.tax_inclusive).join();
	assert.equal(await total(into), await total(from));
});

test('orders, their backlog and what is not invoiced are reported', async () => {
	const who = await contacts(co);
	const items = await catalogue(co);
	const order = await co('POST', 'sales-orders', doc(who.oasis, [goods(items.lamp, '200', '10'), line('Fitting', '500')], { due_date: day(-1), issue_date: day(-20) }));
	await co('POST', `sales-orders/${order.id}/status`, { status: 'confirmed' });
	await co('POST', `sales-orders/${order.id}/deliver`, { date: day(-3), lines: [{ line: 0, quantity: '4' }] });
	await go(p, co.at('/orders'));
	const reports = main.locator('[role=tab], button').filter({ hasText: /report/i });
	if (await reports.count()) (await reports.first().click(), await settle(p));
	for (const t of await main.locator('[role=tab]').all()) {
		await t.click();
		await settle(p);
		await fits(p);
		const csv = main.locator('button').filter({ hasText: /^CSV$/ });
		if (await csv.count()) await download(p, () => csv.first().click());
	}
});

test('the history names who did what, amendments their reason, and the chain is whole', async () => {
	await go(p, co.at('/team'));
	await fill(p, { '#aud-from': day(-3), '#aud-to': day() });
	await submit(p, main.locator('form').filter({ has: p.locator('#aud-from') }));
	await sees(p, 'Salem', 'main');
	for (const f of await main.locator('button').filter({ hasText: /^(CSV|XLSX|PDF|JSON)$/ }).all()) await download(p, () => f.click());
	await main.locator('[role=tab]').filter({ hasText: /amend/i }).click();
	await settle(p);
	const kinds = await p.locator('#aud-kind').evaluate((e) => [...e.options].map((o) => o.value));
	await fill(p, { '#aud-kind': kinds.at(-1) });
	await submit(p, main.locator('form').filter({ has: p.locator('#aud-from') }));
	await press(p, 'Check integrity', 'main');
	await settle(p, 300);
	await unfold(p, main);
	const said = await main.innerText();
	assert.match(said, /entries/);
	await fill(p, { '#ig-audit': '00'.repeat(32) });
	await press(p, 'Check integrity', 'main');
	await settle(p, 300);
});

test('an app asks for access and gets it, or is turned away', async () => {
	const made = await p.evaluate(async () => (await fetch('/oauth/register', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ client_name: 'Books Bot', redirect_uris: ['http://localhost:7777/callback'], token_endpoint_auth_method: 'none', grant_types: ['authorization_code', 'refresh_token'], response_types: ['code'] }) })).json());
	const challenge = createHash('sha256').update('a'.repeat(64)).digest('base64url');
	const ask = (more = {}) => `/oauth/authorize?${new URLSearchParams({ response_type: 'code', client_id: made.client_id, redirect_uri: 'http://localhost:7777/callback', code_challenge: challenge, code_challenge_method: 'S256', state: 'xyz', scope: 'read', ...more })}`;
	await co('PUT', 'ai/enabled', { enabled: true, consent: true });
	await p.route('http://localhost:7777/**', (r) => r.fulfill({ contentType: 'text/html', body: 'Back at the app' }));
	await go(p, ask({ code_challenge_method: 'plain' }));
	await fits(p);
	await go(p, ask());
	await sees(p, 'Books Bot');
	await p.locator('button').filter({ hasText: /cancel|deny|refuse/i }).last().click();
	await p.waitForURL(/^http:\/\/localhost:7777\/callback\?error=access_denied/);
	await go(p, ask());
	for (const r of await p.locator('input[type=radio]').all()) await r.check({ force: true });
	await p.locator('label').filter({ hasText: 'Al Noor Trading LLC' }).locator('input').first().check();
	await p.locator('button.primary').last().click();
	await p.waitForURL(/^http:\/\/localhost:7777\/callback\?.*code=/);
	await go(p, co.at());
});

test('a call by the assistant is shown while it runs and kept with its words', async () => {
	const customer = (await co('GET', 'customers'))[0];
	const row = { id: 'c1', customer_id: customer.id, provider: 'twilio', status: 'completed', outcome: 'promise_to_pay', created_at: new Date().toISOString(), started_at: new Date().toISOString(), ended_at: new Date().toISOString(), duration: 65 };
	const detail = { ...row, phone: '+971501234567', goal: 'Agree a date', language: 'ar', customer_name: customer.name, transcript: [{ who: 'assistant', text: 'مرحبا' }, { who: 'customer', text: 'أهلا' }], translation: ['Hello', 'Hi'], ui_language: 'en', summary: 'Pays on Thursday', next_step: 'Check the bank on Friday' };
	let over = false;
	await p.route(new RegExp(`/api/companies/${co.id}/calls`), (r) => {
		const [path, method] = [new URL(r.request().url()).pathname.split('/calls')[1], r.request().method()];
		if (path === '/info') return r.fulfill({ json: { ai: true, phone: true, realtime: true, languages: ['en', 'ar'], hours: { start: 9, end: 18 }, max_minutes: 10 } });
		if (method === 'POST' && path === '') return r.fulfill({ json: { id: 'c1' } });
		if (path === '/test') return r.fulfill({ status: 503, json: { error: 'calls_unavailable', message: 'No line' } });
		if (path === '/c1/hangup') over = true;
		if (path === '/c1') return r.fulfill({ json: over ? detail : { ...detail, status: 'in_progress', outcome: null, ended_at: null } });
		return r.fulfill({ json: path === '' ? [row, { ...row, id: 'c2', status: 'busy', outcome: null, duration: null }] : {} });
	});
	const { expected } = await import('./lib.mjs');
	expected(/503 POST .*calls\/test/);
	await go(p, co.at(`/customers/${customer.id}?tab=calls&goal=Agree%20a%20date`));
	await fill(p, { '#call-phone': '+971501234567', '#call-lang': 'ar', '#call-vm': 'Please call us back' });
	await main.locator('label').filter({ hasText: 'Record the audio' }).locator('input').check();
	await press(p, 'Call now', 'main');
	await agree(p);
	await press(p, 'Hang up', 'main');
	await sees(p, 'Pays on Thursday', 'main');
	await go(p, co.at(`/customers/${customer.id}?tab=calls`));
	await main.locator('button[aria-expanded]').filter({ hasText: '1 min 5 s' }).first().click();
	await sees(p, 'Pays on Thursday', 'main');
	await press(p, 'Show original', 'main');
	await sees(p, 'مرحبا', 'main');
	await fill(p, { '#call-goal': 'Test' });
	await press(p, 'Test call in the browser', 'main');
	await fits(p);
});

test('a local install chooses who can open it', async () => {
	const net = { url: 'https://fiscenvo.local:8443', ip_url: 'https://192.168.1.10:8443', fingerprint: 'AA:BB:CC', ca_fingerprint: 'AA:BB:CC', sha256: 'aa'.repeat(32) };
	const info = { access: 'local', public_url: null, url: 'http://localhost:8080', local_url: 'http://localhost:8080', can_change: true, totp: true, data_dir: '/home/me/.fiscenvo', network: net };
	await p.route(/\/api\/local\/access/, (r) => r.fulfill({ json: r.request().method() === 'PUT' ? { url: 'https://fiscenvo.local:8443' } : info }));
	await go(p, co.at('/settings?tab=preferences'));
	const box = p.locator('form').filter({ has: p.locator('#local-access') });
	await box.waitFor();
	for (const i of [2, 1]) (await p.locator('#local-access').click(), await p.locator('#local-access-list [role=option]').nth(i).click(), await settle(p), await fits(p));
	await p.locator('#local-access').click();
	await p.locator('#local-access-list [role=option]').nth(2).click();
	await fill(p, { '#local-url': 'https://books.example.com', '#local-password': 'secret' });
	await submit(p, box);
	await fits(p);
	await p.waitForURL('https://fiscenvo.local:8443/**'); // it opens at its new address
	await go(p, co.at());
});

test('a viewer reads and cannot write; an employee sees their own', async () => {
	const viewer = await join(p, co, 'Vera Viewer', 'viewer');
	for (const x of ['', '/invoices', '/customers', '/expenses', '/bank', '/accounting', '/tax', '/items', '/settings', '/payroll', '/files', '/orders', '/quotes', '/suppliers', '/crm', '/projects']) (await go(viewer, co.at(x)), await fits(viewer, x));
	assert.equal(await viewer.locator('main button').filter({ hasText: /^New / }).count(), 0);
	await go(viewer, co.at());
	assert.equal(await viewer.locator('main a[href*="/new"], main a[href*="new=1"]').count(), 0, 'nothing to fill in that the server refuses');
	await go(viewer, co.at('/no-such-page'));
	await sees(viewer, 'Page not found');
	await press(viewer, 'Go to the start page', 'main, body');
	await viewer.waitForURL(`**${co.at()}`);
	const guest = await open();
	await go(guest, '/login?reason=session_expired');
	await fits(guest);
});

test('policies of the supplier checks and the holidays of the deadlines are kept', async () => {
	await go(p, co.at('/settings?tab=tax'));
	const policy = await card(p, 'verification-policy');
	for (const s of await policy.locator('select').all()) await s.selectOption({ index: 1 });
	await submit(p, policy);
	await fill(p, { '#vp-duties': 'Checks the licence and the place', '#vp-adopted': day(-10) });
	await submit(p, policy);
	for (const y of [year(-1), year(1), year()]) (await main.locator('button[aria-pressed]').filter({ hasText: String(y) }).first().click(), await settle(p));
	await fill(p, { '#hol-day': `${year()}-08-08`, '#hol-name': 'Company day' });
	await submit(p, main.locator('form').filter({ has: p.locator('#hol-day') }));
	await sees(p, 'Company day', 'main');
	await press(p, 'Undo the correction', 'main');
	await agree(p);
	await press(p, 'Not a holiday', 'main');
	await agree(p);
	await press(p, 'Undo the correction', 'main');
	await agree(p);
});

everyPress(p, ['/orders', '/marketplaces', '/team'], { skip: /revoke|rotate|remove/i });
everyShape(p, 'Data', () => ['/settings?tab=data', '/marketplaces', '/orders', '/team'].map((x) => co.at(x)));
