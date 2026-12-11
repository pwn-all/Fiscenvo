import { ar, en, LOCALES, type Key, type Locale } from './dicts';
export { LOCALES, type Key, type Locale };
import { ru } from './locales/ru';
import { zh } from './locales/zh';
import { hi } from './locales/hi';
import { es } from './locales/es';
// Arabic covers every key; the newer languages fall back to English key by key.
const dicts: Record<Locale, Partial<Record<Key, string>>> = { en, ar, ru, zh, hi, es };

const isLocale = (l: string | null | undefined): l is Locale => LOCALES.includes(l as Locale);

function initial(): Locale {
	const saved = typeof localStorage !== 'undefined' ? localStorage.getItem('locale') : null;
	if (isLocale(saved)) return saved;
	const browser = typeof navigator !== 'undefined' ? navigator.language?.slice(0, 2) : '';
	return isLocale(browser) ? browser : 'en';
}

export const i18n = $state<{ locale: Locale }>({ locale: initial() });

export function applyLocale(l: Locale = i18n.locale) {
	i18n.locale = l;
	localStorage.setItem('locale', l);
	document.documentElement.lang = l;
	document.documentElement.dir = l === 'ar' ? 'rtl' : 'ltr';
}

export function t(key: Key, params?: Record<string, string | number>): string {
	let s = dicts[i18n.locale][key] ?? en[key] ?? key;
	if (params) for (const [k, v] of Object.entries(params)) s = s.replaceAll(`{${k}}`, String(v));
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
