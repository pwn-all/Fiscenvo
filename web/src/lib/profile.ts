// Company profile defaults, per-step validation and normalisation for the wizard and settings.
import type { Address, CompanyProfile } from './types';
import {
	clean,
	length,
	optDate,
	optDuns,
	optEmail,
	optIban,
	optLei,
	optPhone,
	optTin,
	optUrl,
	isTrn,
	normalizeIban,
	normalizePhone,
	type Code
} from './validators';

export function emptyAddress(country = 'AE'): Address {
	return { street: '', city: '', emirate: country === 'AE' ? 'DXB' : undefined, country };
}

export function emptyProfile(): CompanyProfile {
	return {
		legal_name: '',
		legal_form: 'llc',
		legal_id_type: 'TL',
		legal_id: '',
		vat_registered: true,
		address: emptyAddress(),
		invoice_prefix: 'INV-',
		credit_note_prefix: 'CN-',
		payment_terms_days: 30,
		bank: {},
		brand_color: '#0e7c66'
	};
}

/** Tax agency and agent (FAF header): each name goes with its FTA number (letters and digits, at most 20). */
function agentErrors(p: CompanyProfile): Record<string, Code> {
	const pair = (name: string | undefined, num: string | undefined, nameKey: string, numKey: string) => {
		const [n, k] = [name?.trim() ?? '', num?.trim() ?? ''];
		return {
			[nameKey]: n.length > 100 ? 'too_long' : !n && k ? 'required' : null,
			[numKey]: k && !/^[A-Za-z0-9]{1,20}$/.test(k) ? 'invalid' : n && !k ? 'required' : null
		};
	};
	return { ...pair(p.tax_agency_name, p.tan, 'tax_agency_name', 'tan'), ...pair(p.tax_agent_name, p.taan, 'tax_agent_name', 'taan') };
}

const country = (v?: string): Code => (!v ? 'required' : /^[A-Z]{2}$/.test(v) ? null : 'invalid');

export function validateAddress(a: Address, prefix = 'address.'): Record<string, Code> {
	return {
		[prefix + 'street']: length(a.street, 1, 200),
		[prefix + 'city']: length(a.city, 1, 100),
		[prefix + 'emirate']: a.country === 'AE' && !a.emirate ? 'required' : null,
		[prefix + 'region']: a.country !== 'AE' ? length(a.region, 1, 100) : null,
		[prefix + 'country']: country(a.country)
	};
}

export function validateStep(step: number, p: CompanyProfile): Record<string, string> {
	switch (step) {
		case 1:
			return clean({
				legal_name: length(p.legal_name, 2, 200),
				legal_name_ar: length(p.legal_name_ar, 2, 200, false),
				trade_name: length(p.trade_name, 1, 200, false),
				legal_id: length(p.legal_id, 1, 64),
				legal_id_authority: p.legal_id_type === 'TL' ? length(p.legal_id_authority, 2, 120) : null,
				passport_country: p.legal_id_type === 'PAS' ? country(p.passport_country) : null,
				licence_expiry: optDate(p.licence_expiry)
			});
		case 2:
			return clean({
				trn: p.vat_registered ? (!p.trn ? 'required' : isTrn(p.trn) ? null : 'invalid_trn') : p.trn && !isTrn(p.trn) ? 'invalid_trn' : null,
				vat_expected_on: optDate(p.vat_expected_on),
				tin: optTin(p.tin),
				ct_trn: p.ct_trn && !/^\d{15}$/.test(p.ct_trn) ? 'invalid' : null,
				lei: optLei(p.lei),
				duns: optDuns(p.duns),
				...agentErrors(p)
			});
		case 3:
			return clean({
				...validateAddress(p.address),
				phone: optPhone(p.phone),
				email: optEmail(p.email),
				website: optUrl(p.website)
			});
		case 4:
			return clean({
				invoice_prefix: length(p.invoice_prefix, 1, 16),
				credit_note_prefix: length(p.credit_note_prefix, 1, 16),
				payment_terms_days:
					Number.isInteger(Number(p.payment_terms_days)) && p.payment_terms_days >= 0 && p.payment_terms_days <= 365
						? null
						: 'out_of_range',
				'bank.iban': optIban(p.bank?.iban),
				brand_color: p.brand_color && !/^#[0-9a-fA-F]{6}$/.test(p.brand_color) ? 'invalid' : null
			});
		default:
			return {};
	}
}

/** Which wizard step owns a field path (server errors use `profile.<path>`). */
export function stepOf(field: string): number {
	const f = field.replace(/^profile\./, '');
	if (/^(trn|tin|ct_trn|lei|duns|vat_registered|vat_expected_on|tax_agency_name|tan|tax_agent_name|taan)/.test(f)) return 2;
	if (/^(address|phone|email|website)/.test(f)) return 3;
	if (/^(invoice_prefix|credit_note_prefix|payment_terms_days|bank|invoice_footer|brand_color|logo)/.test(f)) return 4;
	return 1;
}

/** Strip the `profile.` prefix the server puts on field errors. */
export function profileErrors(fields: Record<string, string>): Record<string, string> {
	return Object.fromEntries(Object.entries(fields).map(([k, v]) => [k.replace(/^profile\./, ''), v]));
}

const trimOrUndef = (v?: string) => (v && v.trim() ? v.trim() : undefined);

/** Trim, drop empty optionals and canonicalise identifiers before sending. */
export function normalizeProfile(p: CompanyProfile): CompanyProfile {
	const trn = trimOrUndef(p.trn);
	const bank = {
		bank_name: trimOrUndef(p.bank?.bank_name),
		account_name: trimOrUndef(p.bank?.account_name),
		iban: p.bank?.iban ? normalizeIban(p.bank.iban) || undefined : undefined,
		swift: trimOrUndef(p.bank?.swift)?.toUpperCase()
	};
	return {
		...p,
		legal_name: p.legal_name.trim(),
		legal_name_ar: trimOrUndef(p.legal_name_ar),
		trade_name: trimOrUndef(p.trade_name),
		legal_id: p.legal_id.trim(),
		legal_id_authority: p.legal_id_type === 'TL' ? trimOrUndef(p.legal_id_authority) : undefined,
		passport_country: p.legal_id_type === 'PAS' ? trimOrUndef(p.passport_country)?.toUpperCase() : undefined,
		licence_expiry: trimOrUndef(p.licence_expiry),
		vat_expected_on: p.vat_registered ? undefined : trimOrUndef(p.vat_expected_on),
		trn,
		tin: trimOrUndef(p.tin) ?? trn?.slice(0, 10),
		ct_trn: trimOrUndef(p.ct_trn),
		lei: trimOrUndef(p.lei)?.toUpperCase(),
		duns: trimOrUndef(p.duns),
		address: normalizeAddress(p.address),
		phone: p.phone?.trim() ? normalizePhone(p.phone) : undefined,
		email: trimOrUndef(p.email),
		website: trimOrUndef(p.website),
		invoice_prefix: p.invoice_prefix.trim(),
		credit_note_prefix: p.credit_note_prefix.trim(),
		payment_terms_days: Number(p.payment_terms_days),
		bank: Object.values(bank).some(Boolean) ? bank : undefined,
		invoice_footer: trimOrUndef(p.invoice_footer),
		brand_color: trimOrUndef(p.brand_color),
		tax_agency_name: trimOrUndef(p.tax_agency_name),
		tan: trimOrUndef(p.tan)?.toUpperCase(),
		tax_agent_name: trimOrUndef(p.tax_agent_name),
		taan: trimOrUndef(p.taan)?.toUpperCase()
	};
}

export function normalizeAddress(a: Address): Address {
	const c = (a.country || 'AE').trim().toUpperCase();
	return {
		street: a.street.trim(),
		building: trimOrUndef(a.building),
		additional: trimOrUndef(a.additional),
		city: a.city.trim(),
		emirate: c === 'AE' ? a.emirate : undefined,
		region: c === 'AE' ? undefined : trimOrUndef(a.region),
		po_box: trimOrUndef(a.po_box),
		postal_code: trimOrUndef(a.postal_code),
		country: c
	};
}
