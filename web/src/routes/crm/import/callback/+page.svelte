<script lang="ts">
	// Salesforce sends the browser back here after consent (PUBLIC_URL/crm/import/callback). The server checks
	// `state` against the connection this user started for this company, then reads in the background.
	import { onMount } from 'svelte';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { post } from '#lib/api.ts';
	import { errorText } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import AuthShell from '#lib/components/AuthShell.svelte';

	let error = $state('');
	let back = $state('/');

	onMount(async () => {
		const q = page.url.searchParams;
		const raw = sessionStorage.getItem('crm_import_return');
		sessionStorage.removeItem('crm_import_return');
		// Keep the code out of the address bar and history.
		history.replaceState(history.state, '', '/crm/import/callback');
		try {
			const { cid, id } = JSON.parse(raw ?? 'null') ?? {};
			if (!/^[\w-]+$/.test(cid ?? '') || !/^[\w-]+$/.test(id ?? '')) throw new Error(t('crmi.callback_failed'));
			back = `/c/${cid}/crm`;
			await post(`/api/companies/${cid}/crm/import/jobs/${id}/callback`, { state: q.get('state') ?? '', code: q.get('code'), error: q.get('error') });
			await goto(`/c/${cid}/crm?import=${id}`, { replaceState: true });
		} catch (e) {
			error = errorText(e);
		}
	});
</script>

<AuthShell title={t('crmi.title')}>
	{#if error}
		<div class="alert danger" role="alert">{t('crmi.callback_failed')}</div>
		<p class="small muted" dir="auto">{error}</p>
		<a class="btn" href={back}>{t('common.back')}</a>
	{:else}
		<p class="muted" aria-live="polite">{t('crmi.callback')}</p>
	{/if}
</AuthShell>
