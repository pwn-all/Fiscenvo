// The company's profile (profile.ts) and the checks behind its fields (validators.ts).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { emptyAddress, emptyProfile, normalizeProfile, profileErrors, stepOf, validateAddress, validateStep } from './profile.ts';
import type { CompanyProfile } from './types.ts';
import { clean, isDate, isEmail, optUrl, required, safeUrl } from './validators.ts';

const TRN = '100123456700003';
const profile = (more: Partial<CompanyProfile> = {}): CompanyProfile => ({
	...emptyProfile(),
	legal_name: 'Acme LLC',
	legal_id: '12345',
	legal_id_authority: 'DET',
	trn: TRN,
	address: { street: 'Main', city: 'Dubai', emirate: 'DXB', country: 'AE' },
	...more
});
const steps = (p: CompanyProfile) => Object.assign({}, ...[1, 2, 3, 4].map((s) => validateStep(s, p)));

test('A complete profile passes every step; a new one lacks its names, licence, TRN and address', () => {
	assert.deepEqual(steps(profile()), {});
	assert.deepEqual(steps(emptyProfile()), {
		legal_name: 'required', legal_id: 'required', legal_id_authority: 'required', trn: 'required', 'address.street': 'required', 'address.city': 'required'
	});
	assert.deepEqual(validateStep(5, emptyProfile()), {});
});

test('Registration details: what each kind of owner must give', () => {
	assert.deepEqual(steps(profile({ legal_id_type: 'PAS', legal_id_authority: undefined })), { passport_country: 'required' });
	assert.deepEqual(steps(profile({ legal_id_type: 'PAS', passport_country: 'uae' })), { passport_country: 'invalid' });
	assert.deepEqual(steps(profile({ legal_name: 'A', legal_name_ar: 'أ', licence_expiry: '2026-13-01' })), { legal_name: 'too_short', legal_name_ar: 'too_short', licence_expiry: 'invalid_date' });
	assert.deepEqual(steps(profile({ trade_name: 'x'.repeat(201) })), { trade_name: 'too_long' });
});

test('Tax numbers: the TRN of a registered company, the others only when given', () => {
	assert.deepEqual(steps(profile({ trn: '123' })), { trn: 'invalid_trn' });
	assert.deepEqual(steps(profile({ vat_registered: false, trn: undefined })), {});
	assert.deepEqual(steps(profile({ vat_registered: false, trn: '123' })), { trn: 'invalid_trn' });
	assert.deepEqual(steps(profile({ tin: '9', ct_trn: '1', lei: 'x', duns: '1' })), { tin: 'invalid_tin', ct_trn: 'invalid', lei: 'invalid_lei', duns: 'invalid_duns' });
	// The agency and the agent: a name goes with its number.
	assert.deepEqual(steps(profile({ tax_agency_name: 'Agency', taan: 'A1' })), { tan: 'required', tax_agent_name: 'required' });
	assert.deepEqual(steps(profile({ tax_agency_name: 'x'.repeat(101), tan: 'no-dashes' })), { tax_agency_name: 'too_long', tan: 'invalid' });
	assert.deepEqual(steps(profile({ tax_agent_name: 'Agent', taan: 'a1' })), {});
});

test('Addresses: an emirate at home, a region abroad', () => {
	assert.deepEqual(clean(validateAddress({ ...emptyAddress(), street: 'S', city: 'C', emirate: undefined }, '')), { emirate: 'required' });
	assert.deepEqual(clean(validateAddress({ ...emptyAddress('GB'), street: 'S', city: 'C' }, '')), { region: 'required' });
	assert.deepEqual(clean(validateAddress({ street: 'S', city: 'C', region: 'R', country: '' })), { 'address.country': 'required' });
	assert.equal(emptyAddress('GB').emirate, undefined);
	assert.deepEqual(steps(profile({ phone: '050', email: 'a@b', website: 'http://acme.ae' })), { phone: 'invalid_phone', email: 'invalid_email', website: 'invalid_url' });
});

test('Invoicing defaults: prefixes, terms, bank and colour', () => {
	assert.deepEqual(steps(profile({ payment_terms_days: 366 })), { payment_terms_days: 'out_of_range' });
	assert.deepEqual(steps(profile({ payment_terms_days: 1.5, invoice_prefix: '', bank: { iban: 'AE07' }, brand_color: 'red' })), {
		payment_terms_days: 'out_of_range', invoice_prefix: 'required', 'bank.iban': 'invalid_iban', brand_color: 'invalid'
	});
	assert.deepEqual(steps(profile({ payment_terms_days: 0, bank: { iban: 'ae07 0331 2345 6789 0123 456' } })), {});
});

test('A server’s field error opens the step that holds the field', () => {
	const steps = { 'profile.trn': 2, 'profile.tan': 2, 'profile.vat_expected_on': 2, 'profile.address.city': 3, website: 3, 'profile.bank.iban': 4, invoice_prefix: 4, 'profile.legal_name': 1, licence_expiry: 1 };
	for (const [field, step] of Object.entries(steps)) assert.equal(stepOf(field), step, field);
	assert.deepEqual(profileErrors({ 'profile.trn': 'invalid_trn', name: 'required' }), { trn: 'invalid_trn', name: 'required' });
	// Every error the form itself finds is on the step it was found in.
	const wrong = profile({
		legal_name: '', trade_name: 'x'.repeat(201), legal_id: '', licence_expiry: 'x', trn: 'x', tin: 'x', ct_trn: 'x', lei: 'x', duns: 'x', tan: 'x', taan: 'x', vat_expected_on: 'x',
		address: { street: '', city: '', country: 'AE' }, phone: 'x', email: 'x', website: 'x', invoice_prefix: '', credit_note_prefix: '', payment_terms_days: -1, bank: { iban: 'x' }, brand_color: 'x'
	});
	for (const step of [1, 2, 3, 4]) for (const field of Object.keys(validateStep(step, wrong))) assert.equal(stepOf(field), step, field);
});

test('What is sent: trimmed, identifiers in one form, nothing empty, nothing of another kind of owner or country', () => {
	const out = normalizeProfile(profile({
		legal_name: ' Acme LLC ', legal_name_ar: ' ', legal_id: ' 12345 ', passport_country: 'IN', lei: 'abc', tan: 'ab1', phone: '+971 (50) 123-4567', email: ' a@b.ae ',
		bank: { iban: 'ae07 0331 2345 6789 0123 456', swift: 'ebilaead', bank_name: ' ' }, payment_terms_days: '14' as never,
		address: { street: ' Main ', building: ' ', city: ' Dubai ', emirate: 'DXB', region: 'x', country: ' ae ' }
	}));
	assert.deepEqual(JSON.parse(JSON.stringify(out)), {
		legal_name: 'Acme LLC', legal_form: 'llc', legal_id_type: 'TL', legal_id: '12345', legal_id_authority: 'DET', vat_registered: true, trn: TRN, tin: '1001234567',
		lei: 'ABC', tan: 'AB1', phone: '+971501234567', email: 'a@b.ae', invoice_prefix: 'INV-', credit_note_prefix: 'CN-', payment_terms_days: 14,
		bank: { iban: 'AE070331234567890123456', swift: 'EBILAEAD' }, brand_color: '#0e7c66', address: { street: 'Main', city: 'Dubai', emirate: 'DXB', country: 'AE' }
	});
	const abroad = normalizeProfile(profile({ legal_id_type: 'PAS', passport_country: 'in', bank: { iban: ' ' }, tin: '1999999999', address: { street: 'S', city: 'C', emirate: 'DXB', region: ' Kent ', country: 'GB' } }));
	assert.deepEqual([abroad.passport_country, abroad.legal_id_authority, abroad.bank, abroad.tin, abroad.address.region, abroad.address.emirate], ['IN', undefined, undefined, '1999999999', 'Kent', undefined]);
});

test('Addresses that may be opened: web, mail, phone and this site’s own paths, never a script', () => {
	for (const ok of ['https://a.ae', 'http://a.ae', 'mailto:a@b.ae', 'tel:+971', '/c/c1']) assert.equal(safeUrl(ok), ok);
	for (const bad of ['javascript:alert(1)', 'java\tscript:alert(1)', ' javascript:x', 'data:text/html,x', 'blob:x', 'https://', '', null, undefined]) assert.equal(safeUrl(bad), undefined, String(bad));
	assert.deepEqual([optUrl('https://a.ae'), optUrl('nonsense'), optUrl(null), required(' '), required('x')], [null, 'invalid_url', null, 'required', null]);
	assert.deepEqual([isDate('2026-02-28'), isDate('28/02/2026'), isEmail('a@b.ae'), isEmail('a b@c.ae')], [true, false, true, false]);
});
