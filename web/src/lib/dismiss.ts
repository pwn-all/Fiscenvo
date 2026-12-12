// Light dismiss for modal <dialog>s and sheets: a tap on the backdrop, and on touch screens a swipe down from an
// element marked `data-handle` (the sheet's header). Returns the cleanup.
export function lightDismiss(dialog: HTMLDialogElement, dismiss: () => void): () => void {
	let fromBackdrop = false;
	let startY: number | null = null;
	// Backdrop events target the dialog itself; its own box (border, padding) is not the backdrop.
	const outside = (e: MouseEvent) => {
		const r = dialog.getBoundingClientRect();
		return e.target === dialog && (e.clientX < r.left || e.clientX > r.right || e.clientY < r.top || e.clientY > r.bottom);
	};
	const reset = () => {
		startY = null;
		dialog.style.translate = '';
	};
	const down = (e: PointerEvent) => {
		fromBackdrop = outside(e);
		const handle = e.pointerType !== 'mouse' && (e.target as Element).closest?.('[data-handle]');
		startY = handle ? e.clientY : null;
	};
	const move = (e: PointerEvent) => {
		if (startY !== null) dialog.style.translate = `0 ${Math.max(0, e.clientY - startY)}px`;
	};
	const up = (e: PointerEvent) => {
		const swiped = startY !== null && e.clientY - startY > 80;
		reset();
		if (swiped) dismiss();
	};
	// `click` comes after pointerup at the common target of both ends: a drag that starts inside the box and ends
	// outside does not count, and the page behind never gets the tap.
	const click = (e: MouseEvent) => {
		if (fromBackdrop && outside(e)) dismiss();
		fromBackdrop = false;
	};
	const on: [string, EventListener][] = [
		['pointerdown', down as EventListener],
		['pointermove', move as EventListener],
		['pointerup', up as EventListener],
		['pointercancel', reset],
		['click', click as EventListener]
	];
	for (const [type, f] of on) dialog.addEventListener(type, f);
	return () => on.forEach(([type, f]) => dialog.removeEventListener(type, f));
}

/** Whether an `input`/`change` event inside a modal is an edit worth guarding: search boxes only filter. */
export const isEdit = (e: Event) => (e.target as HTMLInputElement | null)?.type !== 'search';
