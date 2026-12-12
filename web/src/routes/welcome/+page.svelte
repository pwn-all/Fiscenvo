<script lang="ts">
	// Local mode's first screen, before any account exists: who should be able to open Fiscenvo. Opening it
	// beyond this computer waits until the account exists (Settings → Preferences), so nobody else can create
	// the install's first account meanwhile.
	import { onMount } from 'svelte';
	import { goto } from '$app/navigation';
	import { get } from '#lib/api.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import AuthShell from '#lib/components/AuthShell.svelte';
	import Picker from '#lib/components/Picker.svelte';
	import { accessOptions, type Access } from '#lib/components/LocalAccess.svelte';

	let access = $state<Access>('local');
	const options = $derived(accessOptions(t('local.safest')));

	onMount(async () => {
		const ok = await get<{ first_run: boolean }>('/api/local').then((r) => r.first_run, () => false);
		if (!ok) goto('/login', { replaceState: true });
	});
</script>

<svelte:head><title>{t('local.welcome_title')} · {t('app.name')}</title></svelte:head>

<AuthShell title={t('local.welcome_title')} sub={t('local.welcome_sub')}>
	<div class="stack">
		<Picker id="welcome-access" label={t('local.choice')} bind:value={access} {options} />
		{#if access !== 'local'}<div class="alert" role="note">{t('local.welcome_later')}</div>{/if}
		<p class="hint">{t('local.welcome_backup')}</p>
		<a class="btn primary block" href="/register">{t('local.welcome_continue')}</a>
	</div>
</AuthShell>
