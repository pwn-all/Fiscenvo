// ISO 3166-1 alpha-2 countries: names come from Intl.DisplayNames (localized, no data to maintain),
// flags from regional-indicator symbols.

export const COUNTRY_CODES = (
	'AD AE AF AG AI AL AM AO AQ AR AS AT AU AW AX AZ BA BB BD BE BF BG BH BI BJ BL BM BN BO BQ BR BS BT BV BW BY BZ ' +
	'CA CC CD CF CG CH CI CK CL CM CN CO CR CU CV CW CX CY CZ DE DJ DK DM DO DZ EC EE EG EH ER ES ET FI FJ FK FM FO FR ' +
	'GA GB GD GE GF GG GH GI GL GM GN GP GQ GR GS GT GU GW GY HK HM HN HR HT HU ID IE IL IM IN IO IQ IR IS IT JE JM JO ' +
	'JP KE KG KH KI KM KN KP KR KW KY KZ LA LB LC LI LK LR LS LT LU LV LY MA MC MD ME MF MG MH MK ML MM MN MO MP MQ MR ' +
	'MS MT MU MV MW MX MY MZ NA NC NE NF NG NI NL NO NP NR NU NZ OM PA PE PF PG PH PK PL PM PN PR PS PT PW PY QA RE RO ' +
	'RS RU RW SA SB SC SD SE SG SH SI SJ SK SL SM SN SO SR SS ST SV SX SY SZ TC TD TF TG TH TJ TK TL TM TN TO TR TT TV ' +
	'TW TZ UA UG UM US UY UZ VA VC VE VG VI VN VU WF WS YE YT ZA ZM ZW'
).split(' ');

/** UAE first, then the other GCC states, then everything else alphabetically. */
export const PINNED = ['AE', 'SA', 'QA', 'KW', 'BH', 'OM'];

export const isCountry = (code: string) => COUNTRY_CODES.includes(code);

export const flag = (code: string) =>
	/^[A-Z]{2}$/.test(code) ? String.fromCodePoint(...[...code].map((c) => 0x1f1a5 + c.charCodeAt(0))) : '';

const names = new Map<string, Intl.DisplayNames>();
export function countryName(code: string, locale = 'en'): string {
	if (!names.has(locale)) names.set(locale, new Intl.DisplayNames([locale], { type: 'region' }));
	try {
		return names.get(locale)!.of(code) ?? code;
	} catch {
		return code;
	}
}

export type CountryOption = { code: string; name: string; flag: string };

export function countryOptions(locale = 'en'): CountryOption[] {
	const opt = (code: string) => ({ code, name: countryName(code, locale), flag: flag(code) });
	const rest = COUNTRY_CODES.filter((c) => !PINNED.includes(c))
		.map(opt)
		.sort((a, b) => a.name.localeCompare(b.name, locale));
	return [...PINNED.map(opt), ...rest];
}

const fold = (s: string) =>
	s
		.normalize('NFD')
		.replace(/[\u0300-\u036f]/g, '')
		.toLowerCase()
		.replace(/[^a-z0-9]/g, '');

let reverse: Map<string, string> | null = null;

/** Country name or code (English names, ISO alpha-2, common UAE spellings) → ISO alpha-2, or null. */
export function countryCode(input: string | undefined | null): string | null {
	const raw = (input ?? '').trim();
	if (!raw) return null;
	if (/^[A-Za-z]{2}$/.test(raw) && isCountry(raw.toUpperCase())) return raw.toUpperCase();
	if (!reverse) {
		reverse = new Map(COUNTRY_CODES.map((c) => [fold(countryName(c, 'en')), c]));
		for (const [alias, code] of [
			['uae', 'AE'], ['emirates', 'AE'], ['unitedarabemirates', 'AE'], ['ksa', 'SA'], ['saudi', 'SA'],
			['usa', 'US'], ['unitedstatesofamerica', 'US'], ['uk', 'GB'], ['greatbritain', 'GB'], ['england', 'GB'],
			['southkorea', 'KR'], ['russia', 'RU'], ['vietnam', 'VN'], ['turkey', 'TR'], ['czechrepublic', 'CZ']
		]) reverse.set(alias, code);
	}
	return reverse.get(fold(raw)) ?? null;
}
