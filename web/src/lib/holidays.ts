import { tc } from './i18n/index.svelte.ts';

/** A public holiday the server names in English, in the reader's language; one the company named itself as it is. */
export function holidayName(name: string): string {
	const code = name
		.toLowerCase()
		.replace(/['’]/g, '')
		.replace(/[^a-z]+/g, '_')
		.replace(/_$/, '');
	const said = tc('hol.day', code);
	return said === code ? name : said;
}
