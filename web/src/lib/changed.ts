// Two people on one record (docs/API.md "Concurrent edits"): a form saves with `updated_at` of the version it read, a
// button acts with that of the version shown, and the second one is refused.
import { ApiError } from './api.ts';
import { ask } from './dialog.svelte.ts';
import { t } from './i18n/index.svelte.ts';
import { toastError } from './state.svelte.ts';

/**
 * Whether `e` says that someone else saved the record meanwhile (`409 …_changed`). The form stays open with what was
 * typed, and the person is offered the record as it is now: `load` reads it again and puts it into the form.
 */
export async function changedMeanwhile(e: unknown, load: () => unknown): Promise<boolean> {
	if (!(e instanceof ApiError && e.status === 409 && /(^|_)changed$/.test(e.error))) return false;
	if (await ask({ title: t('changed.title'), body: t('err.record_changed'), confirm: t('changed.load') })) {
		try {
			await load();
		} catch (x) {
			toastError(x);
		}
	}
	return true;
}

/** Record `id` of a list just read again, for the form to open on; an error (404) when it is gone. */
export function present<T extends { id: string }>(list: T[] | null | undefined, id: string): T {
	const found = list?.find((x) => x.id === id);
	if (!found) throw new ApiError(404, 'not_found', '');
	return found;
}
