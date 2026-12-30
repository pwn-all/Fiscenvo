// A company from nothing: the wizard, the team, and every way in and out of an account.
import { agree, assert, books, company, confirm, contents, day, dismiss, everyShape, fill, go, loseSession, mail, open, PASSWORD, pick, press, securityKey, sees, settle, signIn, signInOver, signUp, submit, test, unfold } from './lib.mjs';

let owner, co, recoveryKey, clerk;
const KEY = /[A-Z0-9]{4,}(-[A-Z0-9]{4,})+/i;

test('sign-up refuses a weak password and two different ones', async () => {
	const p = await open();
	await go(p, '/register');
	// The design's typeface is there: CSS drops an @import below another rule without a word (src/app.css).
	assert.ok(await p.evaluate(() => document.fonts.ready.then((all) => [...all].some((f) => f.family.includes('Google Sans Flex') && f.status === 'loaded'))));
	await fill(p, { '#name': 'Mariam', '#email': 'not-an-address', '#password': 'short', '#repeat': 'other' });
	await p.locator('form button[type=submit]').click();
	assert.ok((await p.locator('.err').count()) >= 3);
	assert.match(p.url(), /register$/);
});

test('the wizard makes a company, keeps the draft over a reload and hands out the recovery key', async () => {
	owner = await signUp('Mariam Al Kaabi');
	await go(owner, '/onboarding');
	const next = () => submit(owner, owner.locator('form.card'));
	await next();
	assert.ok(await owner.locator('form.card .err').count());
	await fill(owner, { '#co-legal_name': 'Al Noor Trading LLC', '#co-legal_name_ar': 'النور للتجارة ذ.م.م', '#co-trade_name': 'Al Noor', '#co-legal_id_type': 'PAS' });
	await owner.locator('#co-passport_country').waitFor();
	await fill(owner, { '#co-legal_form': 'llc', '#co-legal_id_type': 'TL', '#co-legal_id': '7654321', '#co-legal_id_authority': 'Dubai DET', '#co-licence_expiry': day(200) });
	await next();
	// Not registered yet, it asks when the threshold was expected; registered after all, that answer no longer counts.
	const vat = owner.locator('form.card input[type=checkbox]').first();
	await vat.uncheck();
	await fill(owner, { '#co-vat_expected_on': day(30) });
	await vat.check();
	await owner.route('**/api/lei/**', (r) => r.fulfill({ json: { lei: '5493001KJTIIGC8Y1R12', legal_name: 'Al Noor Trading L.L.C', status: 'ISSUED', jurisdiction: 'AE' } }));
	await fill(owner, { '#co-trn': '100123456700003', '#co-lei': '5493001KJTIIGC8Y1R12' });
	await press(owner, 'Verify with GLEIF');
	await unfold(owner, owner.locator('form.card'));
	await fill(owner, { '#co-tax_agency_name': 'Tax House', '#co-tan': '12345678', '#co-tax_agent_name': 'Sara Haddad', '#co-taan': '87654321' });
	await next();
	await owner.locator('#co-street').waitFor();
	await owner.reload();
	await settle(owner);
	await fill(owner, { '#co-street': 'Sheikh Zayed Road', '#co-city': 'Dubai', '#co-emirate': 'DXB', '#co-phone': '+971 4 123 4567', '#co-email': 'accounts@alnoor.example.com', '#co-website': 'https://alnoor.example.com' });
	await next();
	await fill(owner, { '#co-invoice_prefix': 'NOOR-', '#co-iban': 'AE07 0331 2345 6789 0123 456', '#co-bank_name': 'Emirates NBD', '#co-payment_terms_days': '14', 'input[type=file]': 'static/icon-192.png' });
	await next();
	for (const text of ['Al Noor Trading LLC', '100123456700003', 'Sheikh Zayed Road', 'NOOR-']) await sees(owner, text, 'main');
	await owner.locator('main button').filter({ hasText: /^Edit$/ }).first().click();
	for (let i = 0; i < 4; i++) await next();
	await press(owner, /^Back$/, 'main');
	await next();
	await next();
	await sees(owner, 'recovery key');
	const [file] = await Promise.all([owner.waitForEvent('download'), press(owner, 'Download')]);
	recoveryKey = KEY.exec((await contents(file)).toString())?.[0];
	assert.ok(recoveryKey, 'the file holds the key');
	await press(owner, 'Copy');
	await owner.locator('input[type=checkbox]').last().check();
	await press(owner, /Continue/);
	await owner.waitForURL(/onboarding\?company=/);
	co = books(owner, new URL(owner.url()).searchParams.get('company'));
	const profile = (await co('GET', '')).profile;
	assert.equal(profile.invoice_prefix, 'NOOR-');
	assert.equal(profile.payment_terms_days, 14);
});

test('the services of the first setup open one by one; one is done, one skipped, the rest stay', async () => {
	const done = (id) => owner.locator(`#onb-${id}`).getByRole('button', { name: 'Done', exact: true });
	for (const id of ['email', 'einvoicing', 'corrections', 'ai', 'payments', 'phone', 'messengers', 'bank', 'fx', 'migrate', 'crm', 'uaepass', 'team']) {
		await go(owner, `/onboarding?company=${co.id}&step=${id}`);
		await done(id).waitFor();
	}
	await done('team').click();
	await settle(owner);
	await go(owner, `/onboarding?company=${co.id}`);
	const [, before] = /(\d+) of 13 set up/.exec(await owner.locator('main').innerText());
	assert.ok(Number(before) >= 1);
	await owner.locator('main').getByRole('button', { name: 'Skip' }).first().click();
	await settle(owner);
	await sees(owner, /1 skipped/);
	await press(owner, 'Finish later');
	await owner.waitForURL((u) => u.pathname === co.at());
});

test('an invited accountant joins with an account of their own', async () => {
	await go(owner, co.at('/team'));
	const p = await open();
	const email = `clerk.${process.pid}.${Date.now()}@example.com`;
	await fill(owner, { '#inv-email': email, '#inv-role': 'accountant', '#inv-until': day(90) });
	await press(owner, 'Create invitation');
	const link = await owner.locator('dialog[open] input[readonly]').inputValue();
	await press(owner, 'Copy');
	await dismiss(owner);
	assert.equal(await mail(email, /https?:\/\/\S+\/invite#\S+/), link);
	await go(p, link);
	await sees(p, 'Al Noor');
	await signUp('Priya Nair', p, email);
	await go(p, link);
	await press(p, 'Accept invitation');
	await p.waitForURL(new RegExp(co.id));
	clerk = p;
	await go(owner, co.at('/team'));
	await sees(owner, 'Priya Nair');
	await go(p, '/invite');
	await sees(p, /invitation/i);
	await go(p, '/invite#nothing-like-this');
	await sees(p, /invitation/i);
});

test('the owner narrows a member’s access, changes the role and asks for a new password', async () => {
	await go(owner, co.at('/team'));
	const row = owner.locator('main li, main tr, main .list-item').filter({ hasText: 'Priya Nair' }).first();
	await press(owner, 'Access', row);
	await owner.locator('input[name=acc-bank][value=none]').check({ force: true });
	await press(owner, 'Save');
	await sees(owner, 'Custom access');
	await go(clerk, co.at('/bank'));
	await sees(clerk, /access/i, 'main');
	await press(owner, 'Access', row);
	await press(owner, 'Back to the role');
	await press(owner, 'Save');
	await press(owner, /^Role$/, row);
	const id = (await owner.locator('select[id^=role-]').getAttribute('id')).slice(5);
	await fill(owner, { [`[id="role-${id}"]`]: 'admin', [`[id="role-pw-${id}"]`]: PASSWORD });
	await press(owner, 'Change role');
	assert.equal((await co('GET', 'members')).members.find((m) => m.name === 'Priya Nair').role, 'admin');
	await press(owner, 'Require password change', row);
	await confirm(owner);
	await sees(owner, 'Password change pending');
	// Signed out everywhere, the old password only opens the page that changes it.
	await go(clerk, co.at('/invoices'));
	await clerk.waitForURL(/\/(login|password)/);
	if (/login/.test(clerk.url())) await signIn(clerk);
	await clerk.waitForURL(/\/password/);
	await fill(clerk, { '#pwc-current': PASSWORD, '#pwc-new': `${PASSWORD} two`, '#pwc-repeat': `${PASSWORD} two` });
	await press(clerk, 'Change password');
	await clerk.waitForURL((u) => !/password/.test(u.pathname));
});

test('an auditor’s invitation needs an end, and is withdrawn', async () => {
	await go(owner, co.at('/team'));
	await owner.locator('main form input[type=checkbox]').check();
	await fill(owner, { '#inv-email': 'auditor@example.com' });
	await press(owner, 'Create invitation');
	assert.ok(await owner.locator('main .err').count());
	await fill(owner, { '#inv-until': day(30) });
	await press(owner, 'Create invitation');
	await dismiss(owner);
	await sees(owner, 'auditor@example.com');
	await press(owner, 'Cancel invitation');
	assert.equal((await co('GET', 'members')).invitations.filter((i) => i.email === 'auditor@example.com').length, 0);
});

test('the keys are rotated, a new recovery key is given and the history checks out', async () => {
	await go(owner, co.at('/team'));
	await press(owner, 'Rotate key now');
	await confirm(owner);
	await press(owner, 'New recovery key');
	await confirm(owner);
	const kit = owner.locator('dialog[open]');
	await kit.locator('input[type=checkbox]').waitFor();
	recoveryKey = KEY.exec(await kit.innerText())[0];
	await kit.locator('input[type=checkbox]').check();
	await kit.locator('button.primary').last().click();
	await settle(owner);
	assert.equal(await owner.locator('dialog[open]').count(), 0);
	await owner.locator('main button').filter({ hasText: /check|verify/i }).last().click();
	await settle(owner);
	await unfold(owner, owner.locator('main'));
});

const signOut = async (p) => {
	await p.locator('button.avatar').first().click();
	await p.locator('#account-menu button').filter({ hasText: 'Sign out' }).click();
	await p.waitForURL(/login/);
};

test('signing out and in again asks for the code, wrong ones are refused', async () => {
	await go(owner, co.at());
	await signOut(owner);
	await fill(owner, { '#email': owner.person.email, '#password': 'wrong password entirely' });
	await owner.locator('form button[type=submit]').click();
	await owner.locator('[role=alert]').first().waitFor();
	await signIn(owner);
	await owner.waitForURL(new RegExp(`/c/${co.id}`));
});

test('a session that ends under an open form is signed in again over it; what was typed is saved', async () => {
	await go(owner, co.at('/expenses?new=1'));
	await fill(owner, { '#ex-date': day(-1), '#ex-supplier': 'Night Print', '#ex-doc': 'NP-1', '#ex-desc': 'Banners', '#ex-net': '200' });
	await loseSession(owner);
	await submit(owner);
	await owner.locator('#again-password').waitFor();
	// Leaving asks about the form under it; no is no.
	await owner.locator('dialog[aria-labelledby=again-title] button').last().click();
	await sees(owner, 'Discard unsaved changes?');
	await owner.keyboard.press('Escape');
	await signInOver(owner);
	const form = owner.locator('dialog[open]').last();
	assert.equal(await owner.locator('dialog[open]').count(), 1);
	assert.equal(await form.locator('[role=alert]:visible, .err:visible, .alert.danger:visible').count(), 0, 'no red text is left');
	assert.equal(await owner.locator('#ex-supplier').inputValue(), 'Night Print');
	await submit(owner);
	await agree(owner);
	const list = await co('GET', 'expenses');
	assert.equal((list.items ?? list).filter((x) => x.document_number === 'NP-1').length, 1);
});

test('a passkey is added, renamed and used to sign in', async () => {
	const p = await signUp('Khalid Mansoori');
	await securityKey(p);
	const his = await company(p, { legal_name: 'Khalid Consulting FZE' });
	await go(p, his.at('/settings?tab=security'));
	await press(p, 'Add a passkey');
	await agree(p);
	await sees(p, /Added/);
	await press(p, 'Rename');
	await fill(p, { 'main input[aria-label=Name]': 'Office laptop' });
	await p.keyboard.press('Enter');
	await sees(p, 'Office laptop');
	await signOut(p);
	await press(p, 'Sign in with a passkey');
	await p.waitForURL(new RegExp(`/c/${his.id}`));
});

test('a passkey is the second factor from the start', async () => {
	const p = await open();
	await securityKey(p);
	await go(p, '/register');
	await fill(p, { '#name': 'Sara Haddad', '#email': `sara.${process.pid}.${Date.now()}@example.com`, '#password': PASSWORD, '#repeat': PASSWORD });
	await p.locator('form button[type=submit]').click();
	await p.waitForURL(/mfa/);
	await fill(p, { '#mfa-password': PASSWORD });
	await press(p, /passkey/i, 'section[aria-labelledby=mfa-passkey]');
	await p.waitForURL(/onboarding/);
});

test('a forgotten password is reset from the letter, and the recovery key opens the company again', async () => {
	const p = await open();
	await go(p, '/forgot');
	await fill(p, { '#email': owner.person.email });
	await press(p, 'Send reset link');
	await go(p, await mail(owner.person.email, /https?:\/\/\S+\/reset#\S+/));
	await fill(p, { '#new_password': `${PASSWORD} new`, '#repeat': `${PASSWORD} new` });
	await press(p, 'Reset password');
	await sees(p, 'Password changed');
	// A reset cannot open what the old password sealed: the recovery key does.
	const q = await open();
	await go(q, '/recover');
	await fill(q, { '#email': owner.person.email, '#recovery_key': recoveryKey, '#new_password': `${PASSWORD} three`, '#repeat': `${PASSWORD} three` });
	await press(q, 'Recover and sign in');
	if (await q.locator('#email_code').count()) await q.fill('#email_code', await mail(owner.person.email, /\b\d{6}\b/)); // the last digit sends it
	// The second step starts anew.
	await q.waitForURL((u) => !/recover/.test(u.pathname));
	owner = Object.assign(q, { person: owner.person });
	for (const x of ['/reset#nothing', '/reset', '/verify-email#nothing']) await go(p, x);
	await sees(p, 'Sign in');
	await go(p, '/welcome');
	if (await p.locator('#welcome-access').count()) await pick(p, '#welcome-access', /./); // a local install only
	await go(p, '/');
});

everyShape(() => clerk, 'Account', () => ['/login', '/forgot', '/reset', '/recover', '/welcome', '/invite', co.at('/team')]);
