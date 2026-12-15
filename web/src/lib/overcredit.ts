// Going past a customer's credit limit or hold (docs/STATEMENTS.md "Credit control") from the pages that issue or confirm.
import { ApiError } from './api.ts';
import { ask } from './dialog.svelte.ts';
import { i18n } from './i18n/index.svelte.ts';
import { errorText } from './state.svelte.ts';

/**
 * Runs `send` (issue an invoice, confirm an order); past the customer's credit limit or hold (`409`), an owner or admin
 * is asked for a reason and it runs again with it. Anyone else gets the error.
 */
export async function overCredit<T>(send: (reason?: string) => Promise<T>, admin: boolean, prompt: { title: string; reason: string; confirm: string }): Promise<T | null> {
	try {
		return await send();
	} catch (e) {
		if (!(e instanceof ApiError && ['credit_limit_exceeded', 'credit_hold'].includes(e.error) && admin)) throw e;
		// The server's English names the amounts; other languages get the translated reason without them.
		const body = i18n.locale === 'en' ? e.message : errorText(e);
		const reason = await ask({ title: prompt.title, body, reason: prompt.reason, confirm: prompt.confirm });
		if (typeof reason !== 'string') return null;
		return await send(reason);
	}
}
