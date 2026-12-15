<script lang="ts">
	import { onMount } from 'svelte';
	import { get, put } from '#lib/api.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { toast, toastError } from '#lib/state.svelte.ts';
	import Field from './Field.svelte';

	// UAE PASS's two environments (docs.uaepass.ae "Endpoints"): staging for trying it out, production once onboarded.
	const ENVS = { production: 'https://id.uaepass.ae', staging: 'https://stg-id.uaepass.ae' };
	let { cid }: { cid: string } = $props();
	let base = $state(ENVS.production);
	const envs = $derived([
		{ value: ENVS.production, label: t('uae.env.production') },
		{ value: ENVS.staging, label: t('uae.env.staging') },
		...(Object.values(ENVS).includes(base) ? [] : [{ value: base, label: base }])
	]);
	let client = $state('');
	let secret = $state('');
	let saved = $state(false);
	let busy = $state(false);

	onMount(async () => {
		try {
			const s = await get<{ base_url: string | null; client_id: string | null; secret: boolean }>(`/api/companies/${cid}/uaepass/settings`);
			base = s.base_url ?? ENVS.production;
			client = s.client_id ?? '';
			saved = s.secret;
		} catch (e) {
			toastError(e);
		}
	});

	async function save(e: SubmitEvent) {
		e.preventDefault();
		busy = true;
		try {
			const body: Record<string, string> = { base_url: base.trim(), client_id: client.trim() };
			if (secret.trim()) body.client_secret = secret.trim();
			await put(`/api/companies/${cid}/uaepass/settings`, body);
			secret = '';
			saved = true;
			toast(t('uae.save'));
		} catch (err) {
			toastError(err);
		} finally {
			busy = false;
		}
	}
</script>

<section class="card stack">
	<h2>{t('uae.title')}</h2>
	<p class="small muted">{t('uae.sub')}</p>
	{#if saved}<p class="small">{t('uae.secret_set')}</p>{/if}
	<form class="stack" onsubmit={save}>
		<Field id="uae-base" label={t('uae.base')} bind:value={base} options={envs} hint={t('uae.env_hint')} />
		<Field id="uae-client" label={t('uae.client')} bind:value={client} dir="ltr" />
		<Field id="uae-secret" label={t('uae.secret')} type="password" bind:value={secret} autocomplete="new-password" dir="ltr" />
		<div class="row end"><button class="btn primary" type="submit" disabled={busy}>{t('uae.save')}</button></div>
	</form>
</section>
