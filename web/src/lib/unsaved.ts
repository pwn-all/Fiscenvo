// Unsaved work of pages, forms and modals: leaving the page asks first, and a lost session keeps the page (api.ts).
import { onDestroy } from 'svelte';
import { afterNavigate, beforeNavigate, goto } from '$app/navigation';
import { isEdit, leaveGuard } from './dismiss.ts';
import { ask, modals, reloads, signedOut } from './dialog.svelte.ts';
import { t } from './i18n/index.svelte.ts';
import { endUnanswered } from './api.ts';

export const discard = () => ask({ title: t('common.discard_title'), body: t('common.discard_body'), confirm: t('common.discard'), danger: true });

/** Whether leaving this way (SvelteKit's `NavigationType`) loses work. */
type Dirty = (how: string) => boolean;
const guards = new Set<Dirty>();
/** Something was typed or chosen on this page since it was opened, in a guarded form or not. */
let typed = false;
/** The same, outside its dialogs: what loading the page again would lose. */
let typedHere = false;
export function noteEdit(e: Event) {
	if (signedOut.reason || !isEdit(e)) return; // the sign-in over the page
	typed = true;
	typedHere ||= !(e.target as Element | null)?.closest?.('dialog');
}

/** A write whose answer has not come. */
export type Unanswered = {
	/** Its `Idempotency-Key`: sent again with it, it is done once. */
	key: string;
	/** Method and path. */
	at: string;
	/** The server is asked what became of it before anything else goes there; else only the same write finds it again. */
	ask: boolean;
	/** The dialog it was sent from. */
	dialog?: HTMLDialogElement;
	/** Its answer did not come (it is not on its way any more). */
	lost: boolean;
	/** Its dialog or page is gone: the same action is a new one from here on. */
	over: boolean;
};
/** By method, path and text. api.ts sends and settles them (docs/API.md "Repeating a request safely"). */
export const unanswered = new Map<string, Unanswered>();

/** Whether going away now could lose work; also true after a save on a page that stayed open. */
export const hasUnsaved = () => typed || [...guards].some((dirty) => dirty('leave'));

/** Call while a page or form component initialises; `dirty` tells whether leaving now loses work. */
export function guardUnsaved(dirty: Dirty) {
	guards.add(dirty);
	onDestroy(() => guards.delete(dirty));
}

let stale = false;
/** The page shows what was there before a write that turned out done (`now`): it loads again, once no dialog is open over
 * it and nothing typed on it would be lost. */
export function reloadBehind(now = false) {
	stale ||= now;
	if (!stale || modals.open.length || typedHere || [...guards].some((dirty) => dirty('leave'))) return;
	stale = false;
	reloads.n++;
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
		typed = typedHere = stale = false;
		for (const [write, w] of unanswered) if (!w.ask) unanswered.delete(write);
		endUnanswered((w) => !w.at.includes('/chats')); // the assistant stays open over every page
	});
}
