<script lang="ts">
	// Settings → E-invoicing: the accredited service provider (ASP) the company exchanges e-invoices through.
	// The API key is write-only. Self-contained (company id, on-done callback) so onboarding can embed it.
	import { onMount } from 'svelte';
	import { get, put } from '#lib/api.ts';
	import { app, fieldErrors, isAdmin, residency, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import type { EinvoicingSettings } from '#lib/types.ts';
	import Field from './Field.svelte';

	let { cid, ondone }: { cid: string; ondone?: () => void } = $props();
	let einv = $state<EinvoicingSettings | null>(null);
	let endpoint = $state('');
	let apiKey = $state('');
	let errs = $state<Record<string, string>>({});

	onMount(async () => {
		try {
			einv = await get<EinvoicingSettings>(`/api/companies/${cid}/einvoicing`);
			endpoint = einv.endpoint_url ?? '';
		} catch (e) {
			toastError(e);
		}
	});

	async function save(e: SubmitEvent) {
		e.preventDefault();
		if (!einv) return;
		errs = einv.provider === 'http' && !/^https:\/\//.test(endpoint.trim()) ? { endpoint_url: 'invalid_url' } : {};
		if (Object.keys(errs).length) return;
		try {
			einv = await put<EinvoicingSettings>(`/api/companies/${cid}/einvoicing`, {
				provider: einv.provider,
				endpoint_url: einv.provider === 'http' ? endpoint.trim() : undefined,
				api_key: apiKey ? apiKey : undefined
			});
			apiKey = '';
			toast(t('einv.saved'));
			ondone?.();
		} catch (err) {
			errs = fieldErrors(err);
			toastError(err);
		}
	}

	const providers = $derived((['none', 'sandbox', 'http'] as const).map((p) => ({ value: p, label: tc('prov', p) })));
	const peppolId = $derived(app.company?.profile.tin ? `0235:${app.company.profile.tin}` : null);
</script>

<section class="card stack">
	<p class="muted">{t('einv.intro')}</p>
	{#if peppolId}<p class="small">{t('einv.peppol_id', { id: peppolId })}</p>{/if}
	{#if !einv}
		<div class="skeleton" style="height: 120px"></div>
	{:else}
		<form class="stack" onsubmit={save} novalidate>
			<fieldset class="stack tight" disabled={!isAdmin()}>
				<legend class="label">{t('einv.provider')}</legend>
				{#each providers as p (p.value)}
					<label class="check"><input type="radio" name="provider" value={p.value} bind:group={einv.provider} /><span>{p.label}</span></label>
				{/each}
			</fieldset>
			{#if einv.provider === 'http'}
				<div class="grid c2">
					<Field id="einv-endpoint" label={t('einv.endpoint')} type="url" bind:value={endpoint} dir="ltr" placeholder="https://" hint={residency.mode === 'ae' ? t('res.endpoint_hint') : undefined} error={errs.endpoint_url} disabled={!isAdmin()} />
					<Field
						id="einv-key"
						label={t('einv.api_key')}
						type="password"
						bind:value={apiKey}
						autocomplete="off"
						dir="ltr"
						hint={einv.has_api_key ? t('einv.api_key_set') : undefined}
						error={errs.api_key}
						disabled={!isAdmin()}
					/>
				</div>
			{/if}
			{#if isAdmin()}<div class="row end"><button class="btn primary" type="submit">{t('common.save')}</button></div>{/if}
		</form>
	{/if}
</section>
