// The staff: records, pay runs and settlements, loans, the register import, attendance, their own page, and hiring.
import { agree, assert, card, closed, company, confirm, day, dismiss, download, everyControl, everyPress, everyShape, fill, fits, go, join, mail, month, open, pick, press, sees, settle, signUp, submit, test, year } from './lib.mjs';
import { IBAN, PDF, employee, iban } from './seed.mjs';

const p = await signUp('Layla Al Marri');
const co = await company(p);
const main = p.locator('main');
const form = p.locator('main form').first();
const last = month(-1).slice(0, 7);
const dialog = p.locator('dialog[open]').last();
const tab = async (name, scope = main) => (await scope.locator('[role=tab]').filter({ hasText: name }).first().click(), await settle(p));

let priya, omar;
test('an employee is entered with pay, scheme and ticket, and what is missing is named', async () => {
	await go(p, co.at('/payroll?tab=settings'));
	await tab('Settings');
	await fill(p, { '#prl-employer': '1000000234567', '#prl-eroute': '302620122', '#prl-fulltime': '48' });
	await submit(p, form);
	await tab('Employees');
	await press(p, 'New employee', 'main');
	await submit(p);
	assert.ok(await dialog.locator('[role=alert]').count());
	await fill(p, { '#emp-name': 'Priya Nair', '#emp-nat': 'IN', '#emp-pid': '10000011', '#emp-title': 'Technician', '#emp-dept': 'Operations', '#emp-join': `${year(-3)}-03-01`, '#emp-basic': '6000', '#emp-housing': '2500', '#emp-transport': '500', '#emp-other': '0', '#emp-route': '302620101', '#emp-iban': IBAN, '#emp-ticket': '1500', '#emp-ticket-every': '12' });
	await pick(p, '#emp-scheme', /savings/i);
	await fill(p, { '#emp-scheme-from': month(-3), '#emp-scheme-basic': '6000' });
	await pick(p, '#emp-scheme', /Labour/i);
	await submit(p);
	await closed(p);
	priya = (await co('GET', 'employees')).find((e) => e.name === 'Priya Nair');
	omar = await co('POST', 'employees', employee('Omar Al Falasi', '12345678', 9000, { nationality: 'AE', joining_date: `${year(-1)}-06-01` }));
	await co('POST', 'employees', employee('Rajesh Kumar', '10000022', 5000));
	await go(p, co.at('/payroll'));
	await tab('Employees');
	await main.locator('button').filter({ hasText: 'Omar Al Falasi' }).click();
	await settle(p);
	// A national's pension: the scheme of the Emirates, or that of another Gulf state with its own rates and pay elements.
	await pick(p, '#emp-pen', 'home GCC country');
	await pick(p, '#emp-pen-country', 'Oman');
	await fill(p, { '#emp-pen-since': `${year(-1)}-06-01`, '#emp-pen-no': 'P-9', '#emp-pen-ee': '7.5', '#emp-pen-er': '12.5', '#emp-pen-gov': '5.5' });
	const transport = dialog.locator('.components label').nth(2).locator('input');
	await transport.uncheck();
	await transport.check();
	await transport.uncheck();
	await pick(p, '#emp-pen', 'General Pension');
	await fill(p, { '#emp-notes': 'National' });
	await submit(p);
	assert.equal((await co('GET', 'employees')).find((e) => e.id === omar.id).pension.scheme, 'gpssa');
});

test('a loan is given with its consent and taken from the month’s pay', async () => {
	await go(p, co.at('/payroll'));
	await tab('Loans');
	await press(p, 'New loan or advance', 'main');
	await pick(p, '#loan-emp', 'Priya Nair');
	await fill(p, { '#loan-date': day(-50), '#loan-amount': '3000', '#loan-inst': '500', '#loan-start': last, '#loan-note': 'School fees', '#loan-consent': { name: 'consent.pdf', mimeType: 'application/pdf', buffer: PDF } });
	await submit(p);
	await closed(p);
	await sees(p, '3,000.00', 'main');
});

test('a pay run is made, corrected, approved, paid and sent to the staff', async () => {
	await go(p, co.at('/payroll'));
	await fill(p, { '#prl-month': last });
	await press(p, 'New pay run', 'main');
	await settle(p);
	if (!(await p.locator('dialog[open]').count())) await main.locator('ul button, .list button').first().click();
	await settle(p);
	await dialog.locator('input[aria-label="Variable pay · Rajesh Kumar"]').fill('900');
	await dialog.locator('input[aria-label="Unpaid leave days · Rajesh Kumar"]').fill('2');
	await dialog.locator('button[aria-label="Deductions · Rajesh Kumar"]').click();
	await settle(p);
	await press(p, 'Add deduction', dialog);
	await dialog.locator('input[aria-label="Amount 1"]').fill('150');
	await fill(p, { '[id^=enc-]': '1', '[id^=tkt-]': '100' });
	await press(p, 'Save changes');
	const run = (await co('GET', 'payroll/runs')).find((r) => r.month === last);
	let full = await co('GET', `payroll/runs/${run.id}`);
	const line = (n) => full.lines.find((l) => l.name === n);
	assert.equal(Number(line('Rajesh Kumar').variable), 900);
	// 6,000 + 2,500 + 500 less the instalment of 500.
	assert.equal(Number(line('Priya Nair').net), 8500);
	await press(p, /^Approve$/);
	await agree(p);
	await settle(p);
	if (await p.locator('#prl-override').count()) {
		await fill(p, { '#prl-override': 'Agreed with the ministry' });
		await press(p, 'Approve anyway');
		await agree(p);
	}
	full = await co('GET', `payroll/runs/${run.id}`);
	assert.equal(full.status, 'approved');
	assert.match((await download(p, () => press(p, 'Download WPS file'))).suggestedFilename(), /sif$/i);
	for (const b of await dialog.locator('button').filter({ hasText: /pension/i }).all()) await download(p, () => b.click());
	await press(p, 'Email the salary slips');
	await agree(p);
	await dialog.locator('ul button, li button').first().click();
	await fill(p, { '#prl-paid': day() });
	await press(p, 'Mark as paid');
	await agree(p);
	assert.equal((await co('GET', `payroll/runs/${run.id}`)).status, 'paid');
	await go(p, co.at('/payroll'));
	await tab('WPS');
	await fill(p, { '#wps-year': last.slice(0, 4) });
	await submit(p, form);
	await tab(/gratuity/i);
	await fill(p, { '#prl-asof': day() });
	await submit(p, form);
	await sees(p, 'Rajesh Kumar', 'main');
});

test('right after the WPS file is downloaded the approval is taken back; the next raise starts after the month approved', async () => {
	await go(p, co.at('/payroll'));
	await tab('Employees'); // the staff as they were before the approval
	await tab('Pay runs');
	await fill(p, { '#prl-month': month().slice(0, 7) });
	await press(p, 'New pay run', 'main');
	await press(p, /^Approve$/);
	await agree(p);
	await dismiss(p);
	await tab('Employees');
	await main.locator('button').filter({ hasText: 'Rajesh Kumar' }).click();
	await settle(p);
	await fill(p, { '#emp-basic': '5500' });
	assert.equal(await p.locator('#emp-payfrom').inputValue(), month(1));
	// Someone else sets the last working day meanwhile: this form does not undo it.
	const rajesh = (await co('GET', 'employees')).find((e) => e.name === 'Rajesh Kumar');
	const theirs = await co('PUT', `employees/${rajesh.id}`, { ...rajesh, end_date: month(3) });
	await submit(p);
	await sees(p, 'Someone else changed this employee');
	assert.deepEqual((await co('GET', `employees/${rajesh.id}`)).end_date, month(3));
	await co('PUT', `employees/${rajesh.id}`, { ...theirs, end_date: null });
	await dismiss(p);
	const { id } = (await co('GET', 'payroll/runs')).find((r) => r.month === month().slice(0, 7) && r.kind === 'regular');
	await tab('Pay runs');
	await main.locator('ul.list button').first().click();
	await settle(p);
	await download(p, () => press(p, 'Download WPS file'));
	await settle(p);
	await press(p, 'Take back the approval');
	await confirm(p, 'Basic pay typed wrong');
	await agree(p); // the file was downloaded: not given to the bank
	const run = await co('GET', `payroll/runs/${id}`);
	assert.equal(run.status, 'draft');
	await dismiss(p);
	await co('DELETE', `payroll/runs/${id}?updated_at=${encodeURIComponent(run.updated_at)}`);
});

test('a payment and an approval given too early are taken back, and the run is a draft again', async () => {
	await go(p, co.at('/payroll'));
	await main.locator('ul button, .list button').first().click();
	await settle(p);
	await press(p, 'Take back the payment');
	await agree(p);
	await press(p, 'Take back the approval');
	await confirm(p, 'A shift was left out');
	await press(p, 'The bank did not get it'); // its file was downloaded
	await sees(p, 'Approvals taken back');
	const id = (await co('GET', 'payroll/runs')).find((r) => r.month === last).id;
	const run = await co('GET', `payroll/runs/${id}`);
	assert.deepEqual([run.status, run.taken_back.map((x) => x.reason)], ['draft', ['A shift was left out']]);
	// A raise since the draft was made is offered to it, and new bank details to the approved run.
	const rajesh = async (more) => {
		const { id: who } = (await co('GET', 'employees')).find((e) => e.name === 'Rajesh Kumar');
		await co('PUT', `employees/${who}`, { ...(await co('GET', 'employees')).find((e) => e.id === who), ...more });
		await go(p, co.at('/payroll'));
		await main.locator('ul button, .list button').first().click();
		await settle(p);
	};
	await rajesh({ basic: '5200', pay_from: `${last}-01` });
	await press(p, 'Make the draft again');
	assert.equal(Number((await co('GET', `payroll/runs/${id}`)).lines.find((l) => l.name === 'Rajesh Kumar').basic), 5200);
	await press(p, /^Approve$/);
	await agree(p);
	if (await p.locator('#prl-override').count()) {
		await fill(p, { '#prl-override': 'Agreed with the ministry' });
		await press(p, 'Approve anyway');
		await agree(p);
	}
	await rajesh({ iban: iban(77) });
	await press(p, 'Use the new details');
	await agree(p);
	assert.equal((await co('GET', `payroll/runs/${id}`)).lines.find((l) => l.name === 'Rajesh Kumar').iban, iban(77));
	await fill(p, { '#prl-paid': day() });
	await press(p, 'Mark as paid');
	await agree(p);
	assert.equal((await co('GET', `payroll/runs/${id}`)).status, 'paid');
	await dismiss(p);
});

test('a register of another payroll system is imported', async () => {
	await go(p, co.at('/payroll'));
	await press(p, 'Import from your payroll system', 'main');
	await fill(p, { '#pim-month': month(-2).slice(0, 7) });
	const csv = `Employee,Labour card,Basic,Housing,Transport,Other,Variable,Deductions,Net,IBAN,Routing,Joining date,Nationality\nPriya Nair,10000011,6000,2500,500,0,0,0,9000,${iban(11)},302620101,01/03/${year(-3)},IN\nNew Person,10000099,4000,1000,300,0,0,0,5300,${iban(12)},302620101,01/02/${year(-1)},IN\n`;
	await dialog.locator('input[type=file]').setInputFiles({ name: 'register.csv', mimeType: 'text/csv', buffer: Buffer.from(csv) });
	await settle(p);
	const fields = await dialog.locator('select[id^=pim-map-]').evaluateAll((els) => els.map((e) => [e.id, [...e.options].map((o) => [o.value, o.text]), e.value]));
	const want = { name: 'Employee', person_id: 'Labour card', basic: 'Basic', housing: 'Housing', transport: 'Transport', other_allowances: 'Other', variable: 'Variable', deductions: 'Deductions', net: 'Net', iban: 'IBAN', routing_code: 'Routing', joining_date: 'Joining date', nationality: 'Nationality' };
	for (const [id, options, value] of fields) {
		const col = options.find(([, text]) => text === want[id.slice(8)]);
		if (col && !value) await p.locator(`[id="${id}"]`).selectOption(col[0]);
	}
	await sees(p, 'Nothing in the file shows whether its dates start with the day or the month');
	await fill(p, { '#pim-date': 'DMY' });
	await fill(p, { '#pim-preset-name': 'Our HR system' });
	await press(p, 'Save preset');
	await press(p, 'Check rows');
	// The row of the new person says what is still missing; filled in, both rows can come in.
	for (const i of await dialog.locator('input[id^=pim-fix-]').all()) if (!(await i.inputValue())) await i.fill((await i.getAttribute('type')) === 'date' ? `${year(-1)}-02-01` : 'IN');
	await press(p, 'Check rows');
	assert.deepEqual(await dialog.locator('td.issues').allInnerTexts().then((all) => all.filter((x) => x.trim())), []);
	await dialog.locator('label').filter({ hasText: 'Add the' }).locator('input').check();
	const go1 = dialog.locator('button').filter({ hasText: /^Import \d/ });
	await go1.click();
	await settle(p);
	await agree(p);
	await dismiss(p);
	assert.ok((await co('GET', 'payroll/runs')).length >= 1);
});

test('a leaver gets the final settlement of the Labour Law', async () => {
	await co('POST', 'employees', employee('Maya Joseph', '10000033', 6000, { joining_date: `${year(-4)}-01-01` }));
	await go(p, co.at('/payroll'));
	await press(p, 'Final settlement', 'main');
	await pick(p, '#stl-emp', 'Maya Joseph');
	await p.locator('#stl-reason').click();
	await p.locator('#stl-reason-list [role=option]').nth(1).click();
	await fill(p, { '#stl-last': day(-1), '#stl-leave': '10', '#stl-ticket': '900', '#stl-days': '5' });
	await submit(p);
	await settle(p);
	const run = (await co('GET', 'payroll/runs')).find((r) => r.kind === 'settlement');
	assert.ok(run, await p.locator('body').innerText().then((s) => s.slice(-800)));
	if (!(await p.locator('dialog[open]').count())) (await main.locator('button').filter({ hasText: 'Maya Joseph' }).first().click(), await settle(p));
	await sees(p, '900.00');
	await press(p, 'Final settlement statement', dialog);
	await press(p, /^Approve$/);
	await agree(p);
	await download(p, () => press(p, 'Experience certificate'));
});

let staff;
test('HR keeps the record: documents, steps, assets, certificates; the person sees their own', async () => {
	staff = await join(p, co, 'Priya Nair', 'employee');
	await go(p, co.at('/people'));
	await main.locator('button').filter({ hasText: 'Priya Nair' }).first().click();
	await settle(p);
	await fill(p, { '#hr-title': 'Senior technician', '#hr-prob': `${year(-3)}-08-15`, '#hr-notice': '30', '#hr-wemail': staff.person.email, '#hr-pphone': '+971501112233', '#hr-addr': 'Deira', '#hr-ename': 'Ravi', '#hr-erel': 'Brother', '#hr-ephone': '+971501112244' });
	const logins = await p.locator('#hr-login').evaluate((e) => [...e.options].map((o) => [o.value, o.text]));
	await fill(p, { '#hr-login': logins.find(([, t]) => /Priya/.test(t))[0] });
	await dialog.locator('form button[type=button]').filter({ hasText: /add/i }).first().click();
	await settle(p);
	await fill(p, { '#hr-wl-em-0': 'DXB' });
	await submit(p);
	assert.equal((await co('GET', `people/${priya.id}`)).designation, 'Senior technician');
	await tab('Documents', dialog);
	for (const [i, expires] of [[1, day(20)], [2, day(500)]]) {
		await p.locator('#doc-kind').selectOption({ index: i });
		await fill(p, { '#doc-number': `N-${i}`, '#doc-issued': day(-300), '#doc-expires': expires, '#doc-file': { name: 'visa.pdf', mimeType: 'application/pdf', buffer: PDF } });
		await submit(p, dialog);
	}
	await dialog.locator('button[aria-label="View the file"]').first().click();
	await settle(p);
	await dialog.locator('button[aria-label=Delete]').last().click();
	await agree(p);
	await tab('Onboarding', dialog);
	await press(p, 'Add the usual UAE steps', dialog);
	await dialog.locator('input[aria-label="New step"]').first().fill('Welcome lunch');
	await dialog.locator('input[aria-label="New step"]').first().press('Enter');
	await dialog.locator('label').filter({ hasText: 'Welcome lunch' }).locator('input').check();
	await dialog.getByRole('button', { name: /asset/i }).last().click();
	await fill(p, { '#as-desc-0': 'ThinkPad', '#as-serial-0': 'PF-1', '#as-given-0': day(-20) });
	await press(p, /^Save$/, dialog);
	await dismiss(p);
	await main.locator('button').filter({ hasText: 'Priya Nair' }).first().click();
	await settle(p);
	await tab('Certificates', dialog);
	await fill(p, { '#cert-to': 'Emirates NBD' });
	await download(p, () => submit(p, dialog));
	await sees(p, 'Emirates NBD');
	await dismiss(p);
	await tab('Org chart');
	await tab('Documents');
	await sees(p, /expires/, 'main');
	for (const n of ['30', '60', '90']) await fill(p, { '#hr-within': n });
	await tab('Reminders');
	await fill(p, { '#hr-days': '60, 30, 7' });
	await submit(p, form);
	// The employee's own page: a document, a certificate and the address.
	const q = staff;
	await go(q, co.at('/profile'));
	await sees(q, 'Priya Nair');
	await everyControl(q, co.at('/profile'), { inline: true });
	await fits(q);
	await go(p, co.at('/people'));
	await tab('Documents');
	for (const what of [/^Accept$/, /^Refuse$/]) {
		const b = main.locator('button').filter({ hasText: what });
		if (await b.count()) {
			await b.first().click();
			await settle(p);
			if (await p.locator('#hr-reject-note').count()) (await fill(p, { '#hr-reject-note': 'Unreadable' }), await submit(p));
		}
	}
});

test('a salary slip opens from the letter, without signing in', async () => {
	const { id } = (await co('GET', 'payroll/runs')).find((r) => r.month === last);
	await co('POST', `payroll/runs/${id}/payslips/send`, {});
	const guest = await open();
	await go(guest, await mail(staff.person.email, /https?:\/\/\S+\/s\/\S+/));
	await sees(guest, 'Priya Nair');
	await sees(guest, /8,500\.00/);
	await fits(guest);
});

test('a new employee is added from HR in two steps', async () => {
	await go(p, co.at('/people'));
	await press(p, 'New employee', 'main');
	await fill(p, { '#hr-name': 'Sara Dela Cruz', '#hr-nat': 'PH', '#hr-title': 'Sales', '#hr-join': day(-3), '#hr-ctype': 'part_time' });
	await submit(p);
	await fill(p, { '#hr-pay-basic': '4000', '#hr-pay-housing': '1000', '#hr-pay-transport': '300', '#hr-pay-route': '302620101', '#hr-pay-iban': IBAN, '#hr-pay-hours': '24' });
	for (const m of await p.locator('input[name=hr-pay-mode]').all()) (await m.check({ force: true }), await settle(p, 40));
	await submit(p);
	await agree(p);
	await dismiss(p);
	assert.ok((await co('GET', 'people')).people?.some((x) => x.name === 'Sara Dela Cruz') ?? (await co('GET', 'people')).some((x) => x.name === 'Sara Dela Cruz'));
});

test('the time clock: schedules, holidays, punches, a correction, leave and the approved month', async () => {
	await go(p, co.at('/time'));
	await tab('Setup');
	const rules = await card(p, 'att-rules');
	await pick(p, '#att-counting', /./);
	await fill(p, { '#att-grace': '10' });
	await submit(p, rules);
	const schedules = await card(p, 'att-schedules');
	await press(p, 'Add a schedule', schedules);
	await fill(p, { '[id="sch-0-name"]': 'Office' });
	await press(p, /^Save$/, schedules);
	const calendar = await card(p, 'att-calendar');
	const holidays = calendar.locator('button').filter({ hasText: /holiday/i });
	if (await holidays.count()) {
		await holidays.first().click();
		await settle(p);
		await press(p, 'Add to the calendar', dialog);
	}
	await press(p, 'Add to the calendar', calendar);
	const kinds = await (async () => (await p.locator('#exc-kind').click(), await p.locator('#exc-kind-list [role=option]').count()))();
	await p.keyboard.press('Escape');
	if (!(await p.locator('#exc-name').count())) await press(p, 'Add to the calendar', calendar);
	for (let i = 0; i < kinds; i++) (await p.locator('#exc-kind').click(), await p.locator('#exc-kind-list [role=option]').nth(i).click(), await settle(p, 40));
	await fill(p, { '#exc-name': 'Town hall', '#exc-from': day(5) });
	for (const [id, v] of [['#exc-start', '10:00'], ['#exc-end', '11:00'], ['#exc-hours', '2']]) if (await p.locator(id).count()) await fill(p, { [id]: v });
	await submit(p);
	await dismiss(p);
	const people = await card(p, 'att-people');
	const link = p.locator(`[id="pp-${priya.id}-sched"]`);
	if (await link.count()) {
		await pick(p, link, /Office|./);
		await pick(p, p.locator(`[id="pp-${priya.id}-user"]`), /Priya/);
		await press(p, /^Save$/, p.locator('fieldset').filter({ has: link }));
		await settle(p);
	}
	const q = staff;
	await go(q, co.at('/time'));
	await sees(q, /Clock in|clock/i, 'main');
	await press(q, 'Add a note to this punch', 'main');
	await fill(q, { '#att-note': 'At the client' });
	await press(q, /^Clock in$/, 'main');
	await press(q, /break/i, 'main');
	await press(q, /break|resume/i, 'main');
	await press(q, /^Clock out$/, 'main');
	await q.locator('main button[aria-label="Previous month"]').click();
	await settle(q);
	const ask = q.locator('main button[aria-label^="Ask for a correction"]');
	if (await ask.count()) {
		await ask.first().click();
		await fill(q, { '#fix-in': '09:00', '#fix-out': '18:00', '#fix-reason': 'Forgot to punch' });
		await press(q, 'Add break');
		await fill(q, { '#fix-bs-0': '13:00', '#fix-be-0': '14:00' });
		await submit(q);
	}
	await go(q, co.at('/time'));
	for (const [kind, from] of [[/annual/i, day(20)], [/sick/i, day(-6)]]) {
		await press(q, 'Request leave', 'main');
		await pick(q, '#leave-kind', kind);
		await fill(q, { '#leave-from': from, '#leave-to': from, '#leave-note': 'Family' });
		await submit(q);
		await dismiss(q);
	}
	await go(p, co.at('/time'));
	await tab('Today');
	await sees(p, 'Family', 'main');
	await main.locator('button').filter({ hasText: /^Approve$/ }).first().click();
	await settle(p);
	await main.locator('button').filter({ hasText: /^Reject$/ }).first().click();
	await settle(p);
	await fill(p, { '#att-reject': 'We are short of hands' });
	await submit(p);
	await main.locator('button[aria-label=Refresh]').click();
	await tab('Leave');
	await press(p, 'Record leave', 'main');
	await fill(p, { '#rl-from': day(-15), '#rl-to': day(-14), '#rl-note': 'By phone' });
	await submit(p);
	await main.locator('button').filter({ hasText: /^Cancel$/ }).first().click();
	await settle(p);
	await agree(p);
	await tab(/sheets/i);
	for (const f of ['CSV', 'Excel']) await download(p, () => press(p, new RegExp(`^${f}$`), 'main'));
	await main.locator('button[aria-label="Previous month"]').click();
	await settle(p);
	await main.locator('td button').filter({ hasText: 'Priya Nair' }).click();
	await settle(p);
	await dialog.locator('button[aria-label^="Add a shift"]').first().click();
	await settle(p);
	await fill(p, { '#cor-in': '08:00', '#cor-out': '20:00', '#cor-reason': 'Paper sheet' });
	await submit(p);
	await press(p, 'Approve the month', dialog);
	await agree(p);
	await press(p, 'Reopen', dialog);
	await agree(p, 'One day more');
	await dismiss(p);
});

test('a position is published, an applicant applies from outside, is met and hired', async () => {
	await go(p, co.at('/recruitment'));
	await tab(/position|jobs/i);
	await press(p, 'New position', 'main');
	await fill(p, { '#job-title': 'Barista', '#job-status': 'open', '#job-dept': 'Shop', '#job-loc': 'Dubai Mall', '#job-desc': 'Coffee and smiles' });
	await submit(p);
	await tab(/careers|settings/i);
	await press(p, /ublish|online/, 'main');
	const url = await main.locator('input[aria-label="Careers page link"]').inputValue();
	await press(p, /^Copy$/, 'main');
	await main.locator('input[aria-label="New stage"]').fill('Trial day');
	await press(p, /^Add$/, 'main');
	await main.locator('button[aria-label="Move up"]:enabled').last().click();
	await main.locator('button[aria-label="Move down"]:enabled').first().click();
	await submit(p, form);
	const guest = await open();
	await go(guest, url);
	await press(guest, 'Apply');
	await guest.locator('main form button[type=submit]').click();
	assert.ok(await guest.locator('[role=alert]').count());
	await fill(guest, { '#car-name': 'Lina Farah', '#car-email': 'lina@example.com', '#car-phone': '+971501234567', '#car-msg': 'Five years behind the bar', '#car-cv': { name: 'cv.pdf', mimeType: 'application/pdf', buffer: PDF } });
	await guest.locator('main form input[type=checkbox]').check();
	await guest.locator('main form button[type=submit]').click();
	await settle(guest);
	await sees(guest, /thank|received|sent/i);
	await go(guest, url.replace(/[0-9a-f]{8}-/, '00000000-'));
	await go(p, co.at('/recruitment'));
	await sees(p, 'Lina Farah', 'main');
	await main.locator('button').filter({ hasText: 'Lina Farah' }).click();
	await settle(p);
	await download(p, () => press(p, /^CV$/, dialog));
	await fill(p, { '#ap-rating': '5', '#ap-start': day(10), '#ap-salary': '5000', '#ap-onote': 'Shift lead' });
	await submit(p, dialog.locator('form').first());
	await fill(p, { '#iv-at': `${day(2)}T10:00`, '#iv-min': '30', '#iv-loc': 'Office' });
	await dialog.locator('form').nth(1).locator('input[type=checkbox]').first().check();
	await submit(p, dialog.locator('form').nth(1));
	await dialog.locator('input[aria-label="Add a note"]').fill('Knows the machine');
	await dialog.locator('input[aria-label="Add a note"]').press('Enter');
	await sees(p, 'Knows the machine');
	await press(p, /^Hire$/, dialog);
	await fill(p, { '#hire-nat': 'JO', '#hire-title': 'Barista', '#hire-join': day(10) });
	await p.locator('input[name=hire-pay-mode][value=later]').check({ force: true });
	await submit(p);
	await agree(p);
	await dismiss(p);
	const people = await co('GET', 'people');
	assert.ok((people.people ?? people).some((x) => x.name === 'Lina Farah'));
	await go(p, co.at('/recruitment'));
	await press(p, 'Add applicant', 'main');
	await fill(p, { '#ap-name': 'Sami', '#ap-email': 'sami@example.com' });
	await submit(p);
	await dismiss(p);
	await main.locator('button').filter({ hasText: 'Sami' }).click();
	await settle(p);
	await press(p, /^Reject$/, dialog);
	await fill(p, { '#rej-msg': 'Thank you for your time' });
	await submit(p);
	await mail('sami@example.com', /Thank you for your time/);
	await dismiss(p);
	await main.locator('label').filter({ hasText: 'Show hired' }).click();
	await main.locator('button').filter({ hasText: 'Sami' }).last().click();
	await settle(p);
	await press(p, 'Erase', dialog);
	await agree(p);
	await go(p, co.at('/recruitment'));
	await tab(/careers|settings/i);
	await press(p, 'Take offline', 'main');
	await agree(p);
});

everyPress(p, ['/payroll', '/people', '/recruitment', '/time', '/profile'], { skip: /employee$/i });

everyShape(p, 'Staff', () => ['/payroll', '/payroll?tab=employees', '/payroll?tab=settings', '/people', '/people?tab=documents', '/recruitment', '/time', '/profile'].map((x) => co.at(x)));
