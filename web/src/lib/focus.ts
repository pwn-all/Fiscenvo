// Where the focus goes back to after a question or the sign-in over a form (ConfirmHost, SignInAgain): the button that
// asked is disabled while it waits, and a browser gives the focus back to no disabled button.

let last: HTMLElement | null = null;

/** Every focus on the page but those inside such a dialog (`aside`). */
export function noteFocus(e: { target: EventTarget | null }, aside: boolean) {
	if (!aside) last = e.target as HTMLElement;
}

/** The dialog closed: what had the focus has it again, once it can take it, unless something else took it meanwhile. */
export function giveFocusBack() {
	const el = last;
	if (!el) return;
	const settled = () => {
		const at = document.activeElement ?? document.body;
		// For a moment the closed question still has it.
		if ((at !== document.body && !at.closest?.('dialog:not([open])')) || !el.isConnected) return true;
		if (el.matches(':disabled')) return false;
		el.focus({ preventScroll: true });
		return true;
	};
	if (settled()) return;
	const watch = new MutationObserver(() => settled() && watch.disconnect());
	watch.observe(document, { subtree: true, childList: true, attributes: true, attributeFilter: ['disabled'] });
}
