import { en as coreEn } from './en';
import { ar as coreAr } from './ar';
// Each feature keeps its strings in its own file.
import * as ledger from './modules/ledger';
import * as items from './modules/items';
import * as sales from './modules/sales';
import * as bank from './modules/bank';
import * as payroll from './modules/payroll';
import * as inbound from './modules/inbound';
import * as passkeys from './modules/passkeys';
import * as integrations from './modules/integrations';
import * as voice from './modules/voice';
import * as reporting from './modules/reporting';
import * as projects from './modules/projects';
import * as purchasing from './modules/purchasing';
import * as residency from './modules/residency';
import * as smtp from './modules/smtp';
import * as migrate from './modules/migrate';
import * as security from './modules/security';
import * as mfa from './modules/mfa';
import * as aiscope from './modules/aiscope';
import * as messengers from './modules/messengers';
import * as bankfeeds from './modules/bankfeeds';
import * as webhooks from './modules/webhooks';
import * as practice from './modules/practice';
import * as payrollimport from './modules/payrollimport';
import * as faf from './modules/faf';
import * as crm from './modules/crm';
import * as calls from './modules/calls';
import * as outreach from './modules/outreach';
import * as setup from './modules/setup';

const en = {
	...coreEn,
	...ledger.en,
	...items.en,
	...sales.en,
	...bank.en,
	...payroll.en,
	...inbound.en,
	...passkeys.en,
	...integrations.en,
	...voice.en,
	...reporting.en,
	...projects.en,
	...purchasing.en,
	...residency.en,
	...smtp.en,
	...bankfeeds.en,
	...migrate.en,
	...security.en,
	...mfa.en,
	...aiscope.en,
	...messengers.en,
	...webhooks.en,
	...practice.en,
	...payrollimport.en,
	...faf.en,
	...crm.en,
	...calls.en,
	...outreach.en,
	...setup.en,
};

export type Locale = 'en' | 'ar';
export type Key = keyof typeof en;

const ar: Record<Key, string> = {
	...coreAr,
	...ledger.ar,
	...items.ar,
	...sales.ar,
	...bank.ar,
	...payroll.ar,
	...inbound.ar,
	...passkeys.ar,
	...integrations.ar,
	...voice.ar,
	...reporting.ar,
	...projects.ar,
	...purchasing.ar,
	...residency.ar,
	...smtp.ar,
	...bankfeeds.ar,
	...migrate.ar,
	...security.ar,
	...mfa.ar,
	...aiscope.ar,
	...messengers.ar,
	...webhooks.ar,
	...practice.ar,
	...payrollimport.ar,
	...faf.ar,
	...crm.ar,
	...calls.ar,
	...outreach.ar,
	...setup.ar,
};

const dicts: Record<Locale, Record<Key, string>> = { en, ar };

function initial(): Locale {
	const saved = typeof localStorage !== 'undefined' ? localStorage.getItem('locale') : null;
	if (saved === 'en' || saved === 'ar') return saved;
	return typeof navigator !== 'undefined' && navigator.language?.startsWith('ar') ? 'ar' : 'en';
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
export const intlLocale = () => (i18n.locale === 'ar' ? 'ar-AE-u-nu-latn' : 'en-AE');
