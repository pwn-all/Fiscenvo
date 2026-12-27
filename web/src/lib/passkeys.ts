// Passkeys (WebAuthn + PRF). The PRF output unlocks the user's keys on the server, so a passkey
// without PRF support is refused before anything is stored.
import { post } from './api';
import { authenticate } from './auth';
import { t } from './i18n/index.svelte';
import type { User } from './types';

type Prf = { prf?: { enabled?: boolean; results?: { first?: ArrayBuffer } } };
type CreationOptions = {
	challenge: string;
	rp: { id: string; name: string };
	user: { id: string; name: string; displayName: string };
	pubKeyCredParams: PublicKeyCredentialParameters[];
	authenticatorSelection: AuthenticatorSelectionCriteria;
	timeout: number;
	excludeCredentials: { id: string }[];
	prfSalt: string;
};
type RequestOptions = { challenge: string; rpId: string; timeout: number; prfSalt: string };

const bytes = (b64u: string): Uint8Array<ArrayBuffer> => {
	const b64 = b64u.replace(/-/g, '+').replace(/_/g, '/');
	return Uint8Array.from(atob(b64 + '='.repeat((4 - (b64.length % 4)) % 4)), (c) => c.charCodeAt(0));
};
const b64u = (buf: ArrayBuffer | Uint8Array): string =>
	btoa(String.fromCharCode(...new Uint8Array(buf)))
		.replace(/\+/g, '-')
		.replace(/\//g, '_')
		.replace(/=+$/, '');
const prfOf = (cred: PublicKeyCredential) => (cred.getClientExtensionResults() as Prf).prf;

export class PasskeyError extends Error {
	code: 'unsupported' | 'no_prf' | 'cancelled';
	constructor(code: 'unsupported' | 'no_prf' | 'cancelled') {
		super(code);
		this.code = code;
	}
}

/** Message for a client-side passkey problem: '' when the user cancelled, null when it is not one. */
export function passkeyErrorText(e: unknown): string | null {
	if (!(e instanceof PasskeyError)) return null;
	return e.code === 'cancelled' ? '' : e.code === 'no_prf' ? t('pk.err_no_prf') : t('pk.err_unsupported');
}

export const passkeysAvailable = () => typeof window !== 'undefined' && 'PublicKeyCredential' in window && !!navigator.credentials;

/** The bell suggests a passkey after a password sign-in (the login page sets the flag for this tab) until the user
 * adds one, opens Settings from it, or answers "Not now" (never again on this browser). */
export const offerPasskey = (user: { passkeys?: number; email_verified?: boolean } | undefined) =>
	!!user && user.email_verified !== false && !user.passkeys && sessionStorage.getItem('offer_passkey') === '1' && localStorage.getItem('passkey_offer_dismissed') !== '1' && passkeysAvailable();

export function answerPasskeyOffer(later: boolean) {
	if (later) localStorage.setItem('passkey_offer_dismissed', '1');
	sessionStorage.removeItem('offer_passkey');
}

/** False only when the browser says for sure that it has no PRF support (Chrome 133+, Safari 18+). */
export async function prfMaybeSupported(): Promise<boolean> {
	const caps = (PublicKeyCredential as unknown as { getClientCapabilities?: () => Promise<Record<string, boolean>> }).getClientCapabilities;
	if (!caps) return true;
	try {
		return (await caps())['extension:prf'] !== false;
	} catch {
		return true;
	}
}

async function webauthn<T>(run: () => Promise<T>): Promise<T> {
	try {
		return await run();
	} catch (e) {
		if (e instanceof DOMException && (e.name === 'NotAllowedError' || e.name === 'AbortError')) throw new PasskeyError('cancelled');
		throw e;
	}
}

/** Creates a passkey for the signed-in user (re-checks the password first). */
export async function addPasskey(password: string, name: string): Promise<void> {
	if (!passkeysAvailable()) throw new PasskeyError('unsupported');
	if (!(await prfMaybeSupported())) throw new PasskeyError('no_prf');
	const o = await post<CreationOptions>('/api/auth/passkeys/options', { password });
	const salt = bytes(o.prfSalt);
	const cred = (await webauthn(() =>
		navigator.credentials.create({
			publicKey: {
				challenge: bytes(o.challenge),
				rp: o.rp,
				user: { ...o.user, id: bytes(o.user.id) },
				pubKeyCredParams: o.pubKeyCredParams,
				authenticatorSelection: o.authenticatorSelection,
				attestation: 'none',
				timeout: o.timeout,
				excludeCredentials: o.excludeCredentials.map((c) => ({ type: 'public-key' as const, id: bytes(c.id) })),
				extensions: { prf: { eval: { first: salt } } } as AuthenticationExtensionsClientInputs
			}
		})
	)) as PublicKeyCredential;
	let out = prfOf(cred)?.results?.first;
	// Some authenticators enable PRF at creation but only evaluate it during an assertion: ask once more.
	if (!out && prfOf(cred)?.enabled) {
		const again = (await webauthn(() =>
			navigator.credentials.get({
				publicKey: {
					challenge: crypto.getRandomValues(new Uint8Array(32)),
					rpId: o.rp.id,
					allowCredentials: [{ type: 'public-key', id: cred.rawId }],
					userVerification: 'required',
					extensions: { prf: { eval: { first: salt } } } as AuthenticationExtensionsClientInputs
				}
			})
		)) as PublicKeyCredential;
		out = prfOf(again)?.results?.first;
	}
	if (!out) throw new PasskeyError('no_prf');
	const r = cred.response as AuthenticatorAttestationResponse;
	await post('/api/auth/passkeys', {
		name,
		credential_id: b64u(cred.rawId),
		client_data_json: b64u(r.clientDataJSON),
		attestation_object: b64u(r.attestationObject),
		prf: b64u(out)
	});
}

/** Usernameless sign-in: the browser offers the passkeys it holds for this site. */
export async function signInWithPasskey(): Promise<User> {
	if (!passkeysAvailable()) throw new PasskeyError('unsupported');
	const o = await post<RequestOptions>('/api/auth/passkey/options');
	const cred = (await webauthn(() =>
		navigator.credentials.get({
			publicKey: {
				challenge: bytes(o.challenge),
				rpId: o.rpId,
				userVerification: 'required',
				timeout: o.timeout,
				extensions: { prf: { eval: { first: bytes(o.prfSalt) } } } as AuthenticationExtensionsClientInputs
			}
		})
	)) as PublicKeyCredential;
	const r = cred.response as AuthenticatorAssertionResponse;
	const prf = prfOf(cred)?.results?.first;
	return authenticate('/api/auth/passkey/login', {
		credential_id: b64u(cred.rawId),
		client_data_json: b64u(r.clientDataJSON),
		authenticator_data: b64u(r.authenticatorData),
		signature: b64u(r.signature),
		user_handle: r.userHandle ? b64u(r.userHandle) : undefined,
		prf: prf ? b64u(prf) : undefined
	});
}
