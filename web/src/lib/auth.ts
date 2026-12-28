import { goto } from '$app/navigation';
import { fingerprint, newDeviceKey } from './device';
import { post } from './api';
import { app, loadMe } from './state.svelte';
import { signedOut } from './dialog.svelte';
import { unanswered } from './unsaved';
import type { User } from './types';

/** Register/login/recover all bind a fresh device key and fingerprint to the new session. */
export async function authenticate(path: string, body: Record<string, unknown>): Promise<User> {
	const { device_key, keep } = await newDeviceKey();
	const res = await post<{ user: User }>(path, { ...body, device_key, fingerprint: await fingerprint() });
	await keep();
	localStorage.setItem('signed_in', `${res.user.id} ${Date.now()}`); // tells the other tabs (`signedInElsewhere`)
	return res.user;
}

/** Whose page this is: the user it was loaded for, or who signed in last here (the till opened without the network). */
export const pageOwner = () => app.me?.user.id ?? localStorage.getItem('signed_in')?.split(' ')[0];

/** Someone signed in in another tab (the `storage` event): the same person's page goes on, another's is left. */
export function signedInElsewhere(e: { key: string | null; newValue: string | null }) {
	if (e.key !== 'signed_in' || !e.newValue || !app.me) return;
	if (e.newValue.split(' ')[0] === app.me.user.id) return void (signedOut.reason = null);
	return leavePage();
}

/** To the sign-in page, with nothing of this one kept. */
export async function leavePage() {
	sessionStorage.removeItem('return_to');
	await goto('/login', { replaceState: true });
	signedOut.reason = null;
	app.me = null;
	app.company = null;
}

/** Where to go after authentication: a pending app connection or invitation first, then `to`, the page the lost session
 * left (api.ts), or the app. */
export async function afterAuth(to?: string) {
	const me = await loadMe();
	// A required password change comes first (the server refuses even enrolling a second factor until then), then a
	// second factor; the MFA page calls this again once it is set up.
	if (me.user.password_change_required) return goto('/password', { replaceState: true });
	if (!me.user.mfa) return goto('/mfa', { replaceState: true });
	const oauth = takeOAuthReturn();
	const left = sessionStorage.getItem('return_to');
	sessionStorage.removeItem('return_to');
	if (oauth) return goto(oauth, { replaceState: true });
	await goto(sessionStorage.getItem('invite_token') ? '/invite' : (to ?? left ?? '/'), { replaceState: true });
}

/** The OAuth consent page sends people to sign in and asks to come back within 10 minutes. */
export function rememberOAuthReturn(url: string) {
	sessionStorage.setItem('oauth_return', JSON.stringify({ url, at: Date.now() }));
}

function takeOAuthReturn(): string | null {
	const raw = sessionStorage.getItem('oauth_return');
	sessionStorage.removeItem('oauth_return');
	try {
		const { url, at } = JSON.parse(raw ?? 'null') ?? {};
		return typeof url === 'string' && url.startsWith('/oauth/authorize?') && Date.now() - at < 600_000 ? url : null;
	} catch {
		return null;
	}
}

export function passwordStrength(pw: string): 0 | 1 | 2 {
	const classes = [/[a-z]/, /[A-Z]/, /\d/, /[^A-Za-z0-9]/].filter((r) => r.test(pw)).length;
	if (pw.length >= 16 || (pw.length >= 12 && classes >= 3)) return pw.length >= 20 || classes >= 3 ? 2 : 1;
	return pw.length >= 12 ? 1 : 0;
}

export async function logout() {
	try {
		await post('/api/auth/logout');
	} catch {
		/* session may already be gone */
	}
	unanswered.clear(); // nobody is left to be told
	const { clearDeviceKey } = await import('./device');
	await clearDeviceKey();
	// Signed out, the till no longer opens offline here (its queued sales stay, sealed, for the next sign-in).
	for (const k of Object.keys(localStorage)) if (k.startsWith('pos-shell:')) localStorage.removeItem(k);
	await leavePage();
}
