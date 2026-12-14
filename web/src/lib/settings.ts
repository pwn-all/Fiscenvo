// The settings tabs a member sees, for the settings page and the quick search.
import { en } from './i18n/dicts.ts';
import { t, type Key } from './i18n/index.svelte.ts';
import { seesAll } from './access.ts';
import { isAdmin, isEmployee, level } from './state.svelte.ts';

export type Tab = 'company' | 'einvoicing' | 'email' | 'payments' | 'tax' | 'ai' | 'packs' | 'customize' | 'integrations' | 'services' | 'plugins' | 'compliance' | 'data' | 'security' | 'preferences';

export function settingsTabs(): { id: Tab; label: string; en: string }[] {
	// Company settings need the settings area (docs/SECURITY-MODEL.md "Access per area"); the tax tab, the tax area.
	const manage = isAdmin() && level('settings') === 'full';
	// Management packs span every area, as custom reports do.
	const managePacks = manage && seesAll(level, true);
	// An employee, or a member without the settings area, has only their own security settings and preferences.
	const personal = isEmployee() || level('settings') === 'none';
	const all: [Tab, Key, boolean][] = [
		['company', 'set.tab_company', true],
		['einvoicing', 'set.tab_einvoicing', true],
		['email', 'smtp.tab', manage],
		['payments', 'set.tab_payments', true],
		['tax', 'set.tab_tax', level('tax') !== 'none'],
		['ai', 'set.tab_ai', true],
		['packs', 'mp.tab', managePacks],
		['customize', 'cz.tab', manage],
		['integrations', 'intg.tab', true],
		['services', 'svc.tab', manage],
		['compliance', 'set.tab_compliance', manage],
		['plugins', 'plg.tab', manage],
		['data', 'set.tab_data', true],
		['security', 'set.tab_security', true],
		['preferences', 'set.tab_preferences', true]
	];
	return all
		.filter(([id, , shown]) => (personal ? id === 'security' || id === 'preferences' : shown))
		.map(([id, key]) => ({ id, label: t(key), en: en[key] }));
}
