<script lang="ts">
	import { post } from '#lib/api.ts';
	import { errorText } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { isEmail } from '#lib/validators.ts';
	import AuthShell from '#lib/components/AuthShell.svelte';
	import Field from '#lib/components/Field.svelte';

	let email = $state('');
	let sent = $state('');
	let error = $state('');
	let fieldError = $state<string | null>(null);
	let busy = $state(false);

	async function submit(e: SubmitEvent) {
		e.preventDefault();
		const value = email.trim();
		fieldError = !value ? 'required' : isEmail(value) ? null : 'invalid_email';
		if (fieldError) return;
		busy = true;
		error = '';
		try {
			// Always 204: the response never reveals whether the account exists.
			await post('/api/auth/forgot', { email: value });
			sent = value;
		} catch (err) {
			error = errorText(err);
		} finally {
			busy = false;
		}
	}
</script>

<svelte:head><title>{t('auth.forgot_title')} · {t('app.name')}</title></svelte:head>

<AuthShell title={t('auth.forgot_title')} sub={sent ? undefined : t('auth.forgot_sub')}>
	{#if sent}
		<div class="alert ok" role="status">{t('auth.forgot_sent', { email: sent })}</div>
	{:else}
		<form class="stack" onsubmit={submit} novalidate>
			{#if error}<div class="alert danger" role="alert">{error}</div>{/if}
			<Field id="email" label={t('auth.email')} type="email" bind:value={email} autocomplete="username" inputmode="email" error={fieldError} />
			<button class="btn primary block" type="submit" disabled={busy}>{busy ? t('common.loading') : t('auth.forgot_send')}</button>
		</form>
	{/if}

	{#snippet footer()}
		<a href="/login">{t('auth.sign_in')}</a> · <a href="/recover">{t('auth.use_recovery')}</a>
	{/snippet}
</AuthShell>
