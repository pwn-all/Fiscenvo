// Promise-based confirm / password prompt rendered once by <ConfirmHost/> in the root layout.
export type Ask = {
	title: string;
	body?: string;
	confirm?: string;
	danger?: boolean;
	/** Ask for the user's password; resolves with it. */
	password?: boolean;
};

type Pending = Ask & { resolve: (v: string | boolean) => void };

export const dialog = $state<{ current: Pending | null }>({ current: null });

/** Resolves `false` on cancel, the password when `password` is set, otherwise `true`. */
export function ask(opts: Ask): Promise<string | boolean> {
	dialog.current?.resolve(false);
	return new Promise((resolve) => (dialog.current = { ...opts, resolve }));
}
