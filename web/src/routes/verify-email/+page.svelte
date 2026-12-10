<script lang="ts">
	import { onMount } from 'svelte';
	import { goto } from '$app/navigation';
	import { post } from '#lib/api.ts';
	import { app, loadMe } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import AuthShell from '#lib/components/AuthShell.svelte';

	let state = $state<'working' | 'done' | 'invalid'>('working');

	// The token lives in the URL fragment (never sent in requests or Referer); clear it at once.
	onMount(async () => {
		const token = location.hash.slice(1);
		if (location.hash) history.replaceState(history.state, '', location.pathname);
		try {
			if (!token) throw new Error('missing');
			await post('/api/auth/verify-email', { token });
			state = 'done';
			if (app.me) await loadMe().catch(() => {});
		} catch {
			state = 'invalid';
		}
	});
</script>

<svelte:head><title>{t('ev.title')} · {t('app.name')}</title></svelte:head>

<AuthShell title={t('ev.title')}>
	{#if state === 'working'}
		<p class="muted" aria-live="polite">{t('ev.working')}</p>
	{:else if state === 'done'}
		<div class="stack">
			<div class="alert ok" role="status">{t('ev.done')}</div>
			<button class="btn primary block" onclick={() => goto('/', { replaceState: true })}>{t('common.continue')}</button>
		</div>
	{:else}
		<div class="stack">
			<div class="alert danger" role="alert">{t('ev.invalid')}</div>
			<a class="btn block" href="/login">{t('auth.sign_in')}</a>
		</div>
	{/if}
</AuthShell>
