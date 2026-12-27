// Unsaved work of pages, forms and modals: leaving the page asks first, and a lost session keeps the page (api.ts).
import { onDestroy } from 'svelte';
import { afterNavigate, beforeNavigate, goto } from '$app/navigation';
import { isEdit, leaveGuard } from './dismiss.ts';
import { ask, signedOut } from './dialog.svelte.ts';
import { t } from './i18n/index.svelte.ts';

export const discard = () => ask({ title: t('common.discard_title'), body: t('common.discard_body'), confirm: t('common.discard'), danger: true });

/** Whether leaving this way (SvelteKit's `NavigationType`) loses work. */
type Dirty = (how: string) => boolean;
const guards = new Set<Dirty>();
/** Something was typed or chosen on this page since it was opened, in a guarded form or not. */
let typed = false;
export const noteEdit = (e: Event) => void (typed ||= !signedOut.reason && isEdit(e)); // not the sign-in over the page

/**
 * The `Idempotency-Key` of each write whose answer has not come (api.ts), by method, path and text. It ends with the page
 * whose form would send it again: the same payment entered later is another one. The assistant stays open over every page.
 */
export const unanswered = new Map<string, string>();

/** Whether going away now could lose work; also true after a save on a page that stayed open. */
export const hasUnsaved = () => typed || [...guards].some((dirty) => dirty('leave'));

/** Call while a page or form component initialises; `dirty` tells whether leaving now loses work. */
export function guardUnsaved(dirty: Dirty) {
	guards.add(dirty);
	onDestroy(() => guards.delete(dirty));
}

/** Called once, by the root layout: one question however many forms are open. */
export function askBeforeLeaving() {
	beforeNavigate(
		leaveGuard((how) => [...guards].some((dirty) => dirty(how)), discard, (nav) => {
			if (nav.type === 'popstate') history.go(nav.delta);
			else if (nav.willUnload) location.href = nav.to!.url.href;
			else void goto(nav.to!.url);
		})
	);
	afterNavigate(({ from, to }) => {
		if (from?.url.pathname === to?.url.pathname) return;
		typed = false;
		for (const write of unanswered.keys()) if (!write.includes('/chats')) unanswered.delete(write);
	});
}
