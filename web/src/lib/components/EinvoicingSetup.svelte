<script lang="ts">
	// Settings → E-invoicing: the accredited service provider (ASP) the company exchanges e-invoices through
	// (docs/E-INVOICING.md "Connecting an ASP"). Secrets are write-only and stay with the provider, URL and account
	// they were given for. Self-contained (company id, on-done callback) so onboarding can embed it.
	import { onMount } from 'svelte';
	import { get, post, put } from '#lib/api.ts';
	import { app, errorText, fieldErrors, isAdmin, residency, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import type { EinvoicingSettings } from '#lib/types.ts';
	import EinvoiceWebhook from './EinvoiceWebhook.svelte';
	import AcubeRegistration from './AcubeRegistration.svelte';
	import EinvoicingProfile from './EinvoicingProfile.svelte';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';
	import Picker from './Picker.svelte';

	// asp.rs ACUBE_PRODUCTION / ACUBE_SANDBOX.
	const ACUBE = { production: 'https://ae.api.acubeapi.com', sandbox: 'https://ae-sandbox.api.acubeapi.com' };
	const DOCS = { acube: 'https://docs.acubeapi.com/documentation/gov-ae/', flick: 'https://developer.flick.network/api-references/regional/uae/reference' };

	let { cid, ondone }: { cid: string; ondone?: () => void } = $props();
	let einv = $state<EinvoicingSettings | null>(null);
	let form = $state({ provider: 'none' as EinvoicingSettings['provider'], endpoint: '', env: ACUBE.production, account: '', apiKey: '', auto: false, fetch: false });
	let errs = $state<Record<string, string>>({});
	let busy = $state<'' | 'save' | 'test'>('');

	function fill(s: EinvoicingSettings) {
		einv = s;
		const acube = s.provider === 'acube';
		form = {
			provider: s.provider,
			endpoint: acube ? '' : (s.endpoint_url ?? ''),
			env: acube && s.endpoint_url ? s.endpoint_url : ACUBE.production,
			account: s.account ?? '',
			apiKey: '',
			auto: !!s.auto_submit,
			fetch: !!s.fetch_inbound
		};
		errs = {};
	}

	let failed = $state('');
	async function load() {
		failed = '';
		try {
			fill(await get<EinvoicingSettings>(`/api/companies/${cid}/einvoicing`));
		} catch (e) {
			failed = errorText(e);
		}
	}
	onMount(load);

	const native = $derived(form.provider === 'acube' || form.provider === 'flick');
	const endpointUrl = $derived(form.provider === 'acube' ? form.env : form.provider === 'http' || form.provider === 'flick' ? form.endpoint.trim() : undefined);
	const account = $derived(native ? form.account.trim() : undefined);
	// The saved secret serves only the provider, URL and account it was given for (company.rs `put_asp`).
	const same = $derived(!!einv && einv.provider === form.provider && (einv.endpoint_url ?? undefined) === endpointUrl && (einv.account ?? undefined) === (account || undefined));
	const kept = $derived(!!einv?.has_api_key && same);
	// The server tests the saved connection: no test while a new secret waits to be saved.
	const testable = $derived(!!einv && (einv.provider === 'acube' || einv.provider === 'flick') && kept && !form.apiKey);

	async function save(e: SubmitEvent) {
		e.preventDefault();
		if (!einv) return;
		const v: Record<string, string> = {};
		if ((form.provider === 'http' || form.provider === 'flick') && !/^https:\/\//.test(form.endpoint.trim())) v.endpoint_url = 'invalid_url';
		if (native && !account) v.account = 'required';
		if (native && !form.apiKey && !kept) v.api_key = 'required';
		errs = v;
		if (Object.keys(v).length) return;
		busy = 'save';
		try {
			const receives = form.provider !== 'none' && form.provider !== 'sandbox';
			const body = { provider: form.provider, endpoint_url: endpointUrl, account, api_key: form.apiKey || undefined, auto_submit: form.auto && form.provider !== 'none', fetch_inbound: form.fetch && receives };
			fill(await put<EinvoicingSettings>(`/api/companies/${cid}/einvoicing`, body));
			toast(t('einv.saved'));
			ondone?.();
		} catch (err) {
			errs = fieldErrors(err);
			toastError(err);
		} finally {
			busy = '';
		}
	}

	async function test() {
		busy = 'test';
		try {
			await post(`/api/companies/${cid}/einvoicing/test`);
			toast(t('asp.test_ok'));
		} catch (err) {
			toastError(err);
		} finally {
			busy = '';
		}
	}

	const providers = $derived(
		(['none', 'sandbox', 'acube', 'flick', 'http'] as const).map((p) => ({
			value: p,
			label: tc('prov', p),
			hint: t(`asp.h.${p}`),
			badge: p === 'acube' || p === 'flick' ? t('asp.accredited') : undefined,
			tone: p === 'acube' || p === 'flick' ? ('ok' as const) : undefined
		}))
	);
	const envs = $derived([
		{ value: ACUBE.production, label: t('asp.env.production'), hint: t('asp.env.production_hint') },
		{ value: ACUBE.sandbox, label: t('asp.env.sandbox'), hint: t('asp.env.sandbox_hint'), badge: t('asp.env.sandbox'), tone: 'warn' as const }
	]);
	const peppolId = $derived(app.company?.profile.tin ? `0235:${app.company.profile.tin}` : null);
</script>

<section class="card stack">
	<p class="muted">{t('einv.intro')}</p>
	{#if peppolId}<p class="small">{t('einv.peppol_id', { id: peppolId })}</p>{/if}
	{#if failed}
		<div class="alert danger row between wrap" role="alert">{failed}<button class="btn sm" onclick={load}>{t('common.retry')}</button></div>
	{:else if !einv}
		<div class="skeleton" style="height: 120px"></div>
	{:else}
		<form class="stack" onsubmit={save} novalidate>
			<Picker id="einv-provider" label={t('einv.provider')} bind:value={form.provider} options={providers} error={errs.provider} disabled={!isAdmin()} />
			{#if form.provider === 'acube'}
				<Picker id="einv-env" field="endpoint_url" label={t('asp.env')} bind:value={form.env} options={envs} error={errs.endpoint_url} disabled={!isAdmin()} />
				{#if form.env === ACUBE.sandbox}<div class="alert warn" role="status">{t('asp.sandbox_note')}</div>{/if}
				<div class="grid c2">
					<Field id="einv-account" label={t('asp.acube.email')} type="email" bind:value={form.account} dir="ltr" autocomplete="off" error={errs.account} disabled={!isAdmin()} />
					<Field
						id="einv-key"
						label={t('asp.acube.password')}
						type="password"
						bind:value={form.apiKey}
						autocomplete="new-password"
						dir="ltr"
						hint={kept ? t('svc.secret_kept') : undefined}
						error={errs.api_key}
						disabled={!isAdmin()}
					/>
				</div>
				<p class="small muted">{t('asp.acube.note')}</p>
			{:else if form.provider === 'flick'}
				<Field id="einv-endpoint" label={t('asp.flick.url')} type="url" bind:value={form.endpoint} dir="ltr" placeholder="https://" hint={t('asp.flick.url_hint')} error={errs.endpoint_url} disabled={!isAdmin()} />
				<div class="grid c2">
					<Field id="einv-account" label={t('asp.flick.participant')} bind:value={form.account} dir="ltr" autocomplete="off" hint={t('asp.flick.participant_hint')} error={errs.account} disabled={!isAdmin()} />
					<Field
						id="einv-key"
						label={t('asp.flick.key')}
						type="password"
						bind:value={form.apiKey}
						autocomplete="new-password"
						dir="ltr"
						hint={kept ? t('svc.secret_kept') : t('asp.flick.key_hint')}
						error={errs.api_key}
						disabled={!isAdmin()}
					/>
				</div>
			{:else if form.provider === 'http'}
				<div class="grid c2">
					<Field id="einv-endpoint" label={t('einv.endpoint')} type="url" bind:value={form.endpoint} dir="ltr" placeholder="https://" hint={residency.mode === 'ae' ? t('res.endpoint_hint') : undefined} error={errs.endpoint_url} disabled={!isAdmin()} />
					<Field
						id="einv-key"
						label={t('einv.api_key')}
						type="password"
						bind:value={form.apiKey}
						autocomplete="off"
						dir="ltr"
						hint={kept ? t('einv.api_key_set') : undefined}
						error={errs.api_key}
						disabled={!isAdmin()}
					/>
				</div>
			{/if}
			{#if native}
				<p class="small"><a href={DOCS[form.provider as 'acube' | 'flick']} target="_blank" rel="noopener noreferrer">{t('asp.docs')}</a></p>
			{/if}
			{#if form.provider === 'sandbox'}<div class="alert warn" role="status">{t('asp.not_live')}</div>{/if}
			{#if form.provider !== 'none'}
				<label class="check auto">
					<input type="checkbox" bind:checked={form.auto} disabled={!isAdmin()} aria-describedby="einv-auto-hint" />
					<span class="stack tight">
						<span>{t('asp.auto_submit')}</span>
						<span id="einv-auto-hint" class="small muted">{t('asp.auto_submit_hint')}</span>
					</span>
				</label>
			{/if}
			{#if form.provider !== 'none' && form.provider !== 'sandbox'}
				<label class="check auto">
					<input type="checkbox" bind:checked={form.fetch} disabled={!isAdmin()} aria-describedby="einv-fetch-hint" />
					<span class="stack tight">
						<span>{t('mnd.fetch_inbound')}</span>
						<span id="einv-fetch-hint" class="small muted">{t('mnd.fetch_inbound_hint')}</span>
					</span>
				</label>
			{/if}
			{#if isAdmin()}
				<div class="row between actions">
					<span class="row">
						{#if testable}<button type="button" class="btn" onclick={test} disabled={!!busy}><Icon name="refresh" size={18} />{busy === 'test' ? t('common.loading') : t('svc.test')}</button>{/if}
					</span>
					<button class="btn primary" type="submit" disabled={!!busy}>{busy === 'save' ? t('common.loading') : t('common.save')}</button>
				</div>
			{/if}
		</form>
	{/if}
</section>

{#if einv && (einv.provider === 'flick' || einv.provider === 'acube')}
	<!-- Saving another provider, URL or account revokes the grant (company.rs `put_asp`): shown afresh. -->
	{#key `${einv.provider}|${einv.endpoint_url}|${einv.account}`}<EinvoiceWebhook {cid} provider={einv.provider} />{/key}
{/if}
{#if einv?.provider === 'acube' && isAdmin()}
	{#key `${einv.endpoint_url}|${einv.account}`}<AcubeRegistration {cid} />{/key}
{/if}

<EinvoicingProfile {cid} />

<style>
	.auto {
		align-items: flex-start;
	}
	.actions {
		padding-block-start: var(--s2);
		border-block-start: 1px solid var(--border);
	}
</style>
