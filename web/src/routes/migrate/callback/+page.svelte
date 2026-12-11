<script lang="ts">
	// Zoho, QuickBooks and Xero send the browser back here after consent (PUBLIC_URL/migrate/callback).
	// The server checks `state` against the move it started for this user and company.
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
		const raw = sessionStorage.getItem('migrate_return');
		sessionStorage.removeItem('migrate_return');
		// Keep the code out of the address bar and history.
		history.replaceState(history.state, '', '/migrate/callback');
		try {
			const { cid, id } = JSON.parse(raw ?? 'null') ?? {};
			if (!/^[\w-]+$/.test(cid ?? '') || !/^[\w-]+$/.test(id ?? '')) throw new Error(t('mig.callback_failed'));
			back = `/c/${cid}/settings?tab=data`;
			await post(`/api/companies/${cid}/migrate/${id}/callback`, {
				state: q.get('state') ?? '',
				code: q.get('code'),
				error: q.get('error'),
				realm_id: q.get('realmId'),
				accounts_server: q.get('accounts-server')
			});
			await goto(back, { replaceState: true });
		} catch (e) {
			error = errorText(e);
		}
	});
</script>

<AuthShell title={t('mig.title')}>
	{#if error}
		<div class="alert danger" role="alert">{t('mig.callback_failed')}</div>
		<p class="small muted" dir="auto">{error}</p>
		<a class="btn" href={back}>{t('common.back')}</a>
	{:else}
		<p class="muted" aria-live="polite">{t('mig.callback')}</p>
	{/if}
</AuthShell>
