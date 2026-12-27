// A record that repeats one already there (docs/API.md "Repeated records"): the server questions it (`409 duplicate`), the
// form asks the user and sends it again confirmed.
import { ApiError } from './api.ts';
import { ask } from './dialog.svelte.ts';
import { t } from './i18n/index.svelte.ts';

/** Runs `send`; when the server questions a repeated record, asks (`body`) and runs it again. `null`: the user said no. */
export async function askDuplicate<T>(send: (allow_duplicate?: true) => Promise<T>, body: string): Promise<T | null> {
	try {
		return await send();
	} catch (e) {
		if (!(e instanceof ApiError && e.error === 'duplicate')) throw e;
		if (!(await ask({ title: t('exp.duplicate_title'), body, confirm: t('exp.duplicate_confirm') }))) return null;
		return await send(true);
	}
}
