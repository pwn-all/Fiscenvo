<script lang="ts">
	import { onMount } from 'svelte';
	import { goto } from '$app/navigation';
	import { loadMe, errorText } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { ApiError, get } from '#lib/api.ts';

	let error = $state('');

	onMount(async () => {
		// Local mode before its first account: the welcome screen (a server answers 404).
		if (await get<{ first_run: boolean }>('/api/local').then((r) => r.first_run, () => false)) {
			return goto('/welcome', { replaceState: true });
		}
		try {
			const me = await loadMe();
			// The server answers nothing else, not even enrolling a second factor, until the password is changed.
			if (me.user.password_change_required) return goto('/password', { replaceState: true });
			if (!me.user.mfa) return goto('/mfa', { replaceState: true });
			if (sessionStorage.getItem('invite_token')) return goto('/invite', { replaceState: true });
			const last = localStorage.getItem('last_company');
			const target = me.companies.find((c) => c.id === last) ?? me.companies[0];
			await goto(target ? `/c/${target.id}` : '/onboarding', { replaceState: true });
		} catch (e) {
			if (e instanceof ApiError && e.status === 401) return goto('/login', { replaceState: true });
			error = errorText(e);
		}
	});
</script>

<div class="page narrow">
	{#if error}
		<div class="alert danger" role="alert">{error}</div>
		<button class="btn" style="margin-top: 16px" onclick={() => location.reload()}>{t('common.retry')}</button>
	{:else}
		<p class="muted" aria-live="polite">{t('common.loading')}</p>
	{/if}
</div>
