<script lang="ts">
	import { onMount } from 'svelte';
	import { page } from '$app/state';
	import { ApiError, get } from '#lib/api.ts';
	import { authenticate, afterAuth } from '#lib/auth.ts';
	import { errorText } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import AuthShell from '#lib/components/AuthShell.svelte';
	import Field from '#lib/components/Field.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import { passkeyErrorText, passkeysAvailable, signInWithPasskey } from '#lib/passkeys.ts';

	let email = $state('');
	let password = $state('');
	let totp = $state('');
	let needTotp = $state(false);
	let emailCode = $state('');
	let needEmailCode = $state(false);
	let busy = $state(false);
	let error = $state('');
	const reason = page.url.searchParams.get('reason');
	let emailReset = $state(false);

	// Password reset by email only exists when the server has SMTP configured.
	let canPasskey = $state(false);
	onMount(() => {
		get<{ email?: boolean }>('/api/health').then((h) => (emailReset = !!h.email), () => {});
		canPasskey = passkeysAvailable();
	});

	async function withPasskey() {
		busy = true;
		error = '';
		try {
			await signInWithPasskey();
			await afterAuth();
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
			await authenticate('/api/auth/login', {
				email: email.trim(),
				password,
				totp: needTotp ? totp.trim() : undefined,
				email_code: needEmailCode ? emailCode.trim() : undefined
			});
			sessionStorage.setItem('offer_passkey', '1'); // suggest a passkey once, after a password sign-in
			await afterAuth();
		} catch (err) {
			if (err instanceof ApiError && err.error === 'totp_required') {
				needTotp = true;
			} else if (err instanceof ApiError && err.error === 'email_code_required') {
				needEmailCode = true;
			} else {
				error = errorText(err);
				if (err instanceof ApiError && err.error === 'invalid_totp') totp = '';
				if (err instanceof ApiError && err.error === 'invalid_email_code') emailCode = '';
			}
		} finally {
			busy = false;
		}
	}
</script>

<svelte:head><title>{t('auth.login_title')} · {t('app.name')}</title></svelte:head>

<AuthShell title={t('auth.login_title')} sub={t('auth.login_sub')}>
	<form class="stack" onsubmit={submit} novalidate>
		{#if reason && !error}<div class="alert warn" role="status">{tc('err', reason)}</div>{/if}
		{#if error}<div class="alert danger" role="alert">{error}</div>{/if}

		{#if needEmailCode}
			<Field
				id="email_code"
				label={t('mfa.email_code')}
				hint={t('mfa.email_code_hint')}
				bind:value={emailCode}
				autocomplete="one-time-code"
				inputmode="numeric"
				maxlength={6}
				dir="ltr"
			/>
			<button type="button" class="btn ghost sm" onclick={resendCode} disabled={busy}>{t('mfa.resend_code')}</button>
		{:else if !needTotp}
			<Field id="email" label={t('auth.email')} type="email" bind:value={email} autocomplete="username" inputmode="email" />
			<div class="stack tight">
				<Field id="password" label={t('auth.password')} type="password" bind:value={password} autocomplete="current-password" />
				<span class="row small links">
					{#if emailReset}<a href="/forgot">{t('auth.forgot')}</a>{/if}
					<a href="/recover">{t('auth.use_recovery')}</a>
				</span>
			</div>
		{:else}
			<Field
				id="totp"
				label={t('auth.totp')}
				hint={t('auth.totp_hint')}
				bind:value={totp}
				autocomplete="one-time-code"
				inputmode="numeric"
				maxlength={6}
				dir="ltr"
			/>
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

	{#snippet footer()}
		{t('auth.no_account')} <a href="/register">{t('auth.create_account')}</a>
	{/snippet}
</AuthShell>

<style>
	.links {
		gap: var(--s2);
	}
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
