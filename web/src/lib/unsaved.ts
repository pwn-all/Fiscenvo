// A full page's unsaved work: leaving the page asks first, as closing a modal does (Modal.svelte `dismiss`).
import { beforeNavigate, goto } from '$app/navigation';
import { leaveGuard } from './dismiss.ts';
import { ask } from './dialog.svelte.ts';
import { t } from './i18n/index.svelte.ts';

export const discard = () => ask({ title: t('common.discard_title'), body: t('common.discard_body'), confirm: t('common.discard'), danger: true });

/** Call while a page or form component initialises; `dirty` tells whether leaving now loses work. */
export function guardUnsaved(dirty: () => boolean) {
	beforeNavigate(
		leaveGuard(dirty, discard, (nav) => {
			if (nav.type === 'popstate') history.go(nav.delta);
			else if (nav.willUnload) location.href = nav.to!.url.href;
			else void goto(nav.to!.url);
		})
	);
}
