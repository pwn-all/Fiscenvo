// Promise-based confirm / password prompt rendered once by <ConfirmHost/> in the root layout.
export type Ask = {
	title: string;
	body?: string;
	confirm?: string;
	danger?: boolean;
	/** Another way to go on, beside `confirm`; resolves with 'other'. */
	other?: string;
	/** Ask for the user's password; resolves with it. */
	password?: boolean;
	/** Ask for a reason (this label, at least 3 characters); resolves with it. */
	reason?: string;
	/** Ask for a date (this label, `value` proposed, none before `min`); resolves with it, `''` for none when `optional`. */
	date?: { label: string; value: string; min?: string; optional?: boolean };
};

type Pending = Ask & { resolve: (v: string | boolean) => void };

export const dialog = $state<{ current: Pending | null }>({ current: null });

/** The open <Modal>s, the latest last, how many forms were refused with field errors while one was open, and the
 * fields of the last refusal: the latest lists them at its top (Modal.svelte), so no toast. */
export const modals = $state<{ open: HTMLDialogElement[]; refused: number; fields: Record<string, string> }>({ open: [], refused: 0, fields: {} });

/** The dialog the last write that saved something came from (api.ts): what was sent there is no unsaved work any more. */
export const saved = $state<{ from: { dialog?: HTMLDialogElement } }>({ from: {} });

/** How often the company's page is to be loaded again behind what is open (unsaved.ts `reloadBehind`). */
export const reloads = $state({ n: 0 });

/** Why the session ended while the page stays open (SignInAgain.svelte asks over it); null while signed in. */
export const signedOut = $state<{ reason: string | null }>({ reason: null });

/** Resolves `false` on cancel, 'other' for the other way, the password, the reason or the date when asked for, otherwise `true`. */
export function ask(opts: Ask): Promise<string | boolean> {
	dialog.current?.resolve(false);
	return new Promise((resolve) => (dialog.current = { ...opts, resolve }));
}
