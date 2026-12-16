<script lang="ts">
	import { ApiError } from '#lib/api.ts';
	import { authenticate, afterAuth } from '#lib/auth.ts';
	import { errorText, fieldErrors, toast } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { clean, isEmail, length, required } from '#lib/validators.ts';
	import AuthShell from '#lib/components/AuthShell.svelte';
	import Field from '#lib/components/Field.svelte';
	import CodeInput from '#lib/components/CodeInput.svelte';
	import PasswordMeter from '#lib/components/PasswordMeter.svelte';

	let email = $state('');
	let recoveryKey = $state('');
	let password = $state('');
	let repeat = $state('');
	let busy = $state(false);
	let error = $state('');
	let errors = $state<Record<string, string>>({});
	let emailCode = $state('');
	let needEmailCode = $state(false);
	/** The code is shown in the Fiscenvo window on this computer (a local install without email), not emailed. */
	let localCode = $state(false);
	let codeBoxes = $state<ReturnType<typeof CodeInput>>();

	/** An empty code asks the server for a fresh one (after it expired or ran out of attempts). */
	function resendCode() {
		emailCode = '';
		void submit();
	}

	async function submit(e?: SubmitEvent) {
		e?.preventDefault();
		errors = clean({
			email: !email.trim() ? 'required' : isEmail(email.trim()) ? null : 'invalid_email',
			recovery_key: required(recoveryKey),
			new_password: length(password, 12, 256),
			repeat: repeat === password ? null : 'password_mismatch'
		});
		if (Object.keys(errors).length) return;
		busy = true;
		error = '';
		try {
			await authenticate('/api/auth/recover', {
				email: email.trim(),
				recovery_key: recoveryKey.trim(),
				new_password: password,
				email_code: needEmailCode ? emailCode.trim() : undefined
			});
			toast(t('auth.recovered'));
			await afterAuth();
		} catch (err) {
			// The recovery key is one factor; the code sent by email (or shown on this computer) is the second.
			if (err instanceof ApiError && (err.error === 'email_code_required' || err.error === 'local_code_required')) {
				needEmailCode = true;
				localCode = err.error === 'local_code_required';
				return;
			}
			error = errorText(err);
			errors = fieldErrors(err);
			if (err instanceof ApiError && err.error === 'invalid_email_code') codeBoxes?.clear();
		} finally {
			busy = false;
		}
	}
</script>

<svelte:head><title>{t('auth.recover_title')} · {t('app.name')}</title></svelte:head>

<AuthShell title={t('auth.recover_title')} sub={t('auth.recover_sub')}>
	<form class="stack" onsubmit={submit} novalidate>
		{#if error}<div class="alert danger" role="alert">{error}</div>{/if}
		<Field id="email" label={t('auth.email')} type="email" bind:value={email} autocomplete="username" error={errors.email} />
		<Field id="recovery_key" label={t('auth.recovery_key')} type="textarea" rows={2} bind:value={recoveryKey} dir="ltr" error={errors.recovery_key} />
		<div class="stack tight">
			<Field
				id="new_password"
				label={t('auth.new_password')}
				type="password"
				bind:value={password}
				autocomplete="new-password"
				hint={t('auth.password_hint')}
				error={errors.new_password}
			/>
			<PasswordMeter {password} />
		</div>
		<Field id="repeat" label={t('auth.password_repeat')} type="password" bind:value={repeat} autocomplete="new-password" error={errors.repeat} />
		{#if needEmailCode}
			<CodeInput id="email_code" label={t(localCode ? 'mfa.local_code' : 'mfa.email_code')} hint={t(localCode ? 'mfa.local_code_hint' : 'mfa.email_code_hint')} bind:value={emailCode} bind:this={codeBoxes} autofocus />
			<button type="button" class="btn ghost sm" onclick={resendCode} disabled={busy}>{t(localCode ? 'mfa.local_code_again' : 'mfa.resend_code')}</button>
		{/if}
		<button class="btn primary block" type="submit" disabled={busy || (needEmailCode && emailCode.trim().length < 6)}>{busy ? t('common.loading') : t('auth.recover')}</button>
	</form>

	{#snippet footer()}
		<a href="/login">{t('auth.sign_in')}</a>
	{/snippet}
</AuthShell>
