import { ar, en, LOCALES, type Key, type Locale } from './dicts';
export { LOCALES, type Key, type Locale };

type Dict = Partial<Record<Key, string>>;
// English and Arabic ship with the app; the other languages are fetched when chosen (each ~200 KB) and
// fall back to English key by key until they arrive.
const loaders: Partial<Record<Locale, () => Promise<Dict>>> = {
	ru: () => import('./locales/ru').then((m) => m.ru as Dict),
	zh: () => import('./locales/zh').then((m) => m.zh as Dict),
	hi: () => import('./locales/hi').then((m) => m.hi as Dict),
	es: () => import('./locales/es').then((m) => m.es as Dict)
};
let dicts = $state.raw<Partial<Record<Locale, Dict>>>({ en, ar });

async function load(l: Locale) {
	const get = loaders[l];
	if (dicts[l] || !get) return;
	const dict = await get();
	dicts = { ...dicts, [l]: dict };
}

const isLocale = (l: string | null | undefined): l is Locale => LOCALES.includes(l as Locale);

function initial(): Locale {
	const saved = typeof localStorage !== 'undefined' ? localStorage.getItem('locale') : null;
	if (isLocale(saved)) return saved;
	const browser = typeof navigator !== 'undefined' ? navigator.language?.slice(0, 2) : '';
	return isLocale(browser) ? browser : 'en';
}

export const i18n = $state<{ locale: Locale }>({ locale: initial() });
if (typeof window !== 'undefined') load(i18n.locale).catch(() => {});

export function applyLocale(l: Locale = i18n.locale) {
	load(l).catch(() => {}); // offline: the strings stay English until the language can be fetched
	i18n.locale = l;
	localStorage.setItem('locale', l);
	document.documentElement.lang = l;
	document.documentElement.dir = l === 'ar' ? 'rtl' : 'ltr';
}

export function t(key: Key, params?: Record<string, string | number>): string {
	let s = dicts[i18n.locale]?.[key] ?? en[key] ?? key;
	for (const [k, v] of Object.entries(params ?? {})) {
		const text = String(v);
		// "31 дек. 2026 г." and "80,000.00 د.إ." bring the full stop of their sentence along.
		if (/\.[\u200e\u200f\u2069]*$/.test(text)) s = s.replaceAll(`{${k}}.`, text);
		s = s.replaceAll(`{${k}}`, text);
	}
	return s;
}

/** Translate a dynamic code (`prefix.code`), falling back to the raw code. */
export function tc(prefix: string, code: string | null | undefined, params?: Record<string, string | number>): string {
	if (!code) return '';
	const key = `${prefix}.${code}` as Key;
	return key in en ? t(key, params) : code;
}

/** Both languages at once, for bilingual print documents. */
export function bi(key: Key): { en: string; ar: string } {
	return { en: en[key], ar: ar[key] };
}

// Intl locales keep Latin digits in Arabic, as is usual on UAE business documents.
const INTL: Record<Locale, string> = { en: 'en-AE', ar: 'ar-AE-u-nu-latn', ru: 'ru', zh: 'zh-CN', hi: 'hi-IN-u-nu-latn', es: 'es' };
export const intlLocale = () => INTL[i18n.locale];
