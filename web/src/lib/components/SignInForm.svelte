<script lang="ts">
	// Signing in with the password and a one-time code, or with a passkey: on the sign-in page, and over a page whose
	// session ended (SignInAgain.svelte).
	import { onMount, type Snippet } from 'svelte';
	import { ApiError } from '#lib/api.ts';
	import { authenticate } from '#lib/auth.ts';
	import { errorText } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { passkeyErrorText, passkeysAvailable, signInWithPasskey } from '#lib/passkeys.ts';
	import type { User } from '#lib/types.ts';
	import Field from './Field.svelte';
	import CodeInput from './CodeInput.svelte';
	import Icon from './Icon.svelte';

	let {
		reason,
		who = '',
		idp = '',
		onsignedin,
		links
	}: {
		/** Why the session ended, an error code. */
		reason?: string | null;
		/** The email of the person whose page waits: fixed. */
		who?: string;
		idp?: string;
		onsignedin: (user: User) => Promise<unknown>;
		links?: Snippet;
	} = $props();

	let typedEmail = $state('');
	const email = $derived(who || typedEmail.trim());
	let password = $state('');
	let totp = $state('');
	let needTotp = $state(false);
	let emailCode = $state('');
	let needEmailCode = $state(false);
	/** The code is shown in the Fiscenvo window on this computer (a local install without email), not emailed. */
	let localCode = $state(false);
	let codeBoxes = $state<ReturnType<typeof CodeInput>>();
	let busy = $state(false);
	let error = $state('');
	let canPasskey = $state(false);
	onMount(() => void (canPasskey = passkeysAvailable()));

	async function withPasskey() {
		busy = true;
		error = '';
		try {
			await onsignedin(await signInWithPasskey());
		} catch (err) {
			error = passkeyErrorText(err) ?? errorText(err);
		} finally {
			busy = false;
		}
	}

	/** An empty code asks the server for a fresh one (after it expired or ran out of attempts). */
	function resendCode() {
		emailCode = '';
		void submit();
	}

	async function submit(e?: SubmitEvent) {
		e?.preventDefault();
		busy = true;
		error = '';
		try {
			const user = await authenticate('/api/auth/login', {
				email,
				password,
				totp: needTotp ? totp.trim() : undefined,
				email_code: needEmailCode ? emailCode.trim() : undefined
			});
			sessionStorage.setItem('offer_passkey', '1'); // suggest a passkey once, after a password sign-in
			await onsignedin(user);
		} catch (err) {
			if (err instanceof ApiError && err.error === 'totp_required') {
				needTotp = true;
			} else if (err instanceof ApiError && (err.error === 'email_code_required' || err.error === 'local_code_required')) {
				needEmailCode = true;
				localCode = err.error === 'local_code_required';
			} else {
				error = errorText(err);
				if (err instanceof ApiError && ['invalid_totp', 'totp_reused', 'invalid_email_code'].includes(err.error)) codeBoxes?.clear();
			}
		} finally {
			busy = false;
		}
	}
</script>

<form class="stack" onsubmit={submit} novalidate>
	{#if reason && !error}<div class="alert warn" role="status">{tc('err', reason)}</div>{/if}
	{#if error}<div class="alert danger" role="alert">{error}</div>{/if}

	{#if needEmailCode}
		<CodeInput id="{idp}email_code" label={t(localCode ? 'mfa.local_code' : 'mfa.email_code')} hint={t(localCode ? 'mfa.local_code_hint' : 'mfa.email_code_hint')} bind:value={emailCode} bind:this={codeBoxes} autofocus />
		<button type="button" class="btn ghost sm" onclick={resendCode} disabled={busy}>{t(localCode ? 'mfa.local_code_again' : 'mfa.resend_code')}</button>
	{:else if !needTotp}
		{#if who}
			<input type="email" value={who} autocomplete="username" readonly hidden />
		{:else}
			<Field id="{idp}email" label={t('auth.email')} type="email" bind:value={typedEmail} autocomplete="username" inputmode="email" />
		{/if}
		<div class="stack tight">
			<Field id="{idp}password" label={t('auth.password')} type="password" bind:value={password} autocomplete="current-password" />
			{@render links?.()}
		</div>
	{:else}
		<CodeInput id="{idp}totp" label={t('auth.totp')} hint={t('auth.totp_hint')} bind:value={totp} bind:this={codeBoxes} autofocus />
	{/if}

	<button
		class="btn primary block"
		type="submit"
		disabled={busy || !email || !password || (needTotp && totp.length < 6) || (needEmailCode && emailCode.length < 6)}
	>
		{busy ? t('common.loading') : t('auth.sign_in')}
	</button>
	{#if canPasskey && !needTotp && !needEmailCode}
		<div class="or small muted" aria-hidden="true"><span>{t('pk.or')}</span></div>
		<button class="btn block" type="button" onclick={withPasskey} disabled={busy}><Icon name="key" size={18} />{t('pk.sign_in')}</button>
	{/if}
	<p class="hint">{t('auth.device_note')}</p>
</form>

<style>
	.or {
		display: flex;
		align-items: center;
		gap: 12px;
	}
	.or::before,
	.or::after {
		content: '';
		flex: 1;
		border-block-start: 1px solid var(--border);
	}
</style>
