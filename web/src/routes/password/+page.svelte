<script lang="ts">
	// An owner or admin asked this user for a new password (docs/SECURITY-MODEL.md "Passwords"): until it is
	// changed, the server answers nothing but this change and sign-out.
	import { onMount } from 'svelte';
	import { goto } from '$app/navigation';
	import { ApiError, post } from '#lib/api.ts';
	import { afterAuth, logout } from '#lib/auth.ts';
	import { errorText, fieldErrors, loadMe, toast } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { clean, length } from '#lib/validators.ts';
	import AuthShell from '#lib/components/AuthShell.svelte';
	import Field from '#lib/components/Field.svelte';

	let ready = $state(false);
	let busy = $state(false);
	let error = $state('');
	let errs = $state<Record<string, string>>({});
	let pw = $state({ current: '', next: '', repeat: '' });

	onMount(async () => {
		try {
			const me = await loadMe();
			if (!me.user.mfa || !me.user.password_change_required) return afterAuth();
		} catch (e) {
			if (e instanceof ApiError && e.status === 401) return goto('/login', { replaceState: true });
			error = errorText(e);
		}
		ready = true;
	});

	async function save(e: SubmitEvent) {
		e.preventDefault();
		error = '';
		errs = clean({
			current_password: length(pw.current, 1, 256),
			new_password: length(pw.next, 12, 256),
			repeat: pw.next === pw.repeat ? null : 'password_mismatch'
		});
		if (Object.keys(errs).length) return;
		busy = true;
		try {
			await post('/api/auth/password', { current_password: pw.current, new_password: pw.next });
			toast(t('sec.password_changed'));
			await afterAuth();
		} catch (err) {
			errs = fieldErrors(err);
			if (!Object.keys(errs).length) error = errorText(err);
		} finally {
			busy = false;
		}
	}
</script>

<svelte:head><title>{t('pwc.title')} · {t('app.name')}</title></svelte:head>

<AuthShell title={t('pwc.title')} sub={t('pwc.sub')}>
	{#if !ready}
		<p class="muted" aria-live="polite">{t('common.loading')}</p>
	{:else}
		<form class="stack" onsubmit={save} novalidate>
			{#if error}<div class="alert danger" role="alert">{error}</div>{/if}
			<Field id="pwc-current" label={t('sec.current')} type="password" bind:value={pw.current} autocomplete="current-password" error={errs.current_password} />
			<Field id="pwc-new" label={t('sec.new')} type="password" bind:value={pw.next} autocomplete="new-password" hint={t('auth.password_hint')} error={errs.new_password} />
			<Field id="pwc-repeat" label={t('sec.repeat')} type="password" bind:value={pw.repeat} autocomplete="new-password" error={errs.repeat} />
			<button class="btn primary block" type="submit" disabled={busy}>{busy ? t('common.loading') : t('sec.password')}</button>
		</form>
	{/if}

	{#snippet footer()}
		<button class="btn ghost sm" onclick={logout}>{t('mfa.sign_out')}</button>
	{/snippet}
</AuthShell>
