<script lang="ts">
	// The bank's consent page sends the user back here. The company and the pending connection were
	// remembered in this tab before leaving; the server checks the `state` against them.
	import { onMount } from 'svelte';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { post } from '#lib/api.ts';
	import { errorText, toast } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import AuthShell from '#lib/components/AuthShell.svelte';

	let error = $state('');
	let cid = $state('');

	onMount(async () => {
		const raw = sessionStorage.getItem('bankfeed_pending');
		sessionStorage.removeItem('bankfeed_pending');
		const pending = JSON.parse(raw ?? 'null') as { cid: string; id: string; at: number } | null;
		const params = Object.fromEntries(page.url.searchParams);
		// The code and state stay out of the history and of a reload.
		history.replaceState(history.state, '', '/bank-feeds/callback');
		if (!pending || Date.now() - pending.at > 15 * 60_000) {
			error = t('bf.callback_failed');
			return;
		}
		cid = pending.cid;
		try {
			await post(`/api/companies/${pending.cid}/bank-feeds/${pending.id}/complete`, { state: params.state ?? '', callback: params });
			toast(t('bf.connected_toast'));
			await goto(`/c/${pending.cid}/bank`, { replaceState: true });
		} catch (e) {
			error = `${t('bf.callback_failed')} ${errorText(e)}`;
		}
	});
</script>

<svelte:head><title>{t('bf.callback_title')} · {t('app.name')}</title></svelte:head>

<AuthShell title={t('bf.callback_title')}>
	{#if error}
		<div class="alert danger" role="alert">{error}</div>
		{#if cid}<a class="btn" href="/c/{cid}/bank">{t('bf.back')}</a>{/if}
	{:else}
		<p class="muted" role="status">{t('bf.callback_working')}</p>
	{/if}
</AuthShell>
