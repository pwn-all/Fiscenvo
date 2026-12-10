<script lang="ts">
	import { onMount } from 'svelte';
	import { authenticate, afterAuth } from '#lib/auth.ts';
	import { errorText, fieldErrors } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { clean, length } from '#lib/validators.ts';
	import AuthShell from '#lib/components/AuthShell.svelte';
	import Field from '#lib/components/Field.svelte';
	import PasswordMeter from '#lib/components/PasswordMeter.svelte';

	let token = $state<string | null>(null);
	let ready = $state(false);
	let password = $state('');
	let repeat = $state('');
	let busy = $state(false);
	let done = $state(false);
	let error = $state('');
	let errors = $state<Record<string, string>>({});

	// The token lives in the URL fragment (never sent to the server or in Referer); clear it at once.
	onMount(() => {
		token = location.hash.slice(1) || null;
		if (location.hash) history.replaceState(history.state, '', location.pathname);
		ready = true;
	});

	async function submit(e: SubmitEvent) {
		e.preventDefault();
		errors = clean({ new_password: length(password, 12, 256), repeat: repeat === password ? null : 'password_mismatch' });
		if (Object.keys(errors).length) return;
		busy = true;
		error = '';
		try {
			await authenticate('/api/auth/reset', { token, new_password: password });
			done = true;
		} catch (err) {
			error = errorText(err);
			errors = fieldErrors(err);
		} finally {
			busy = false;
		}
	}
</script>

<svelte:head><title>{t('auth.reset_title')} · {t('app.name')}</title></svelte:head>

<AuthShell title={done ? t('auth.reset_done_title') : t('auth.reset_title')} sub={done ? undefined : t('auth.reset_sub')}>
	{#if done}
		<div class="stack">
			<div class="alert ok" role="status">{t('auth.reset_done_body')}</div>
			<a class="small" href="/recover">{t('auth.reset_recover_link')}</a>
			<button class="btn primary block" onclick={() => afterAuth()}>{t('common.continue')}</button>
		</div>
	{:else if ready && !token}
		<div class="alert danger" role="alert">{t('auth.reset_invalid')}</div>
	{:else if ready}
		<form class="stack" onsubmit={submit} novalidate>
			{#if error}<div class="alert danger" role="alert">{error}</div>{/if}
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
			<button class="btn primary block" type="submit" disabled={busy}>{busy ? t('common.loading') : t('auth.reset_submit')}</button>
		</form>
	{/if}

	{#snippet footer()}
		<a href="/forgot">{t('auth.forgot_send')}</a> · <a href="/login">{t('auth.sign_in')}</a>
	{/snippet}
</AuthShell>
