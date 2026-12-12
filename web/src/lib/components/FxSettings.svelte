<script lang="ts">
	// Settings → Services → Exchange rates (owners and admins; docs/FX-RATES.md). Tax documents always take the
	// Central Bank of the UAE's rate; this picks the provider for everything else, with its API key (write-only,
	// sealed with the company key) and a test. Self-contained (company id, on-done callback) so onboarding can
	// embed it.
	import { onMount } from 'svelte';
	import { get, post, put } from '#lib/api.ts';
	import { date } from '#lib/format.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';
	import Picker from './Picker.svelte';
	import SetupCard from './SetupCard.svelte';

	type Provider = { id: string; name: string; short: string; keyed: boolean; vat: boolean; server_key: boolean; allowed: boolean };
	type Settings = { provider: string; own: boolean; has_api_key: boolean; ready: boolean; default: string; vat_provider: string; providers: Provider[] };

	let { cid, ondone }: { cid: string; ondone?: () => void } = $props();
	const url = $derived(`/api/companies/${cid}/fx-settings`);
	let current = $state<Settings | null>(null);
	let form = $state({ provider: '', api_key: '' });
	let errs = $state<Record<string, string>>({});
	let busy = $state<'' | 'save' | 'test'>('');
	let open = $state(false);

	function fill(s: Settings) {
		current = s;
		form = { provider: s.provider, api_key: '' };
		errs = {};
	}

	onMount(async () => {
		try {
			fill(await get<Settings>(url));
		} catch (e) {
			toastError(e);
		}
	});

	const chosen = $derived(current?.providers.find((p) => p.id === form.provider));
	// A saved key stays with its provider; the server's key serves its own default provider.
	const kept = $derived(!!current?.has_api_key && current.provider === form.provider);
	// The test asks the saved provider: offered while the form still shows it.
	const testable = $derived(!!current?.ready && current.provider === form.provider);
	const options = $derived(
		(current?.providers ?? []).map((p) => ({
			value: p.id,
			label: p.name,
			hint: t(`fx.p.${p.id}` as 'fx.p.cbuae'),
			badge: p.vat ? 'VAT' : p.keyed ? t('fx.api_key') : undefined,
			tone: p.vat ? ('ok' as const) : undefined,
			disabled: !p.allowed
		}))
	);

	async function save() {
		const e: Record<string, string> = {};
		if (chosen?.keyed && !form.api_key.trim() && !kept && !chosen.server_key) e.api_key = 'required';
		errs = e;
		if (Object.keys(e).length) return;
		busy = 'save';
		try {
			fill(await put<Settings>(url, { provider: form.provider, api_key: form.api_key.trim() || undefined }));
			toast(t('fx.saved'));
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
			const q = await post<{ short: string; rate: string; rate_date: string }>(`${url}/test`);
			toast(t('fx.test_ok', { source: q.short, rate: q.rate, date: date(q.rate_date) }));
		} catch (err) {
			toastError(err);
		} finally {
			busy = '';
		}
	}

	const name = (id: string) => current?.providers.find((p) => p.id === id)?.name ?? id;
	const status = $derived(
		!current
			? t('common.loading')
			: !current.ready
				? t('fx.needs_key')
				: current.own
					? t('fx.status', { name: name(current.provider) })
					: t('fx.status_default', { name: name(current.provider) })
	);
</script>

<SetupCard id="svc-fx" icon="globe" title={t('fx.title')} {status} done={!!current?.own && current.ready} bind:open>
	{#snippet actions()}
		{#if current?.ready}<button type="button" class="btn" onclick={test} disabled={!!busy}><Icon name="refresh" size={18} />{busy === 'test' ? t('common.loading') : t('svc.test')}</button>{/if}
	{/snippet}
	<p class="muted">{t('fx.intro')}</p>
	<p class="small row vat"><Icon name="check" size={16} /><span>{t('fx.vat_fixed')}</span></p>
	<form
		class="stack"
		novalidate
		onsubmit={(e) => {
			e.preventDefault();
			save();
		}}
	>
		<Picker id="svc-fx-provider" label={t('fx.provider')} bind:value={form.provider} {options} error={errs.provider} />
		{#if chosen && !chosen.allowed}<div class="alert warn" role="status">{t('svc.residency')}</div>{/if}
		{#if chosen?.keyed}
			<Field
				id="svc-fx-key"
				label={t('fx.api_key')}
				type="password"
				bind:value={form.api_key}
				dir="ltr"
				autocomplete="new-password"
				hint={kept ? t('svc.secret_kept') : chosen.server_key ? t('fx.server_key') : t('fx.api_key_hint', { name: chosen.name })}
				error={errs.api_key}
			/>
			<p class="small muted">{t('fx.terms')}</p>
			<p class="small muted row note"><Icon name="lock" size={16} /><span>{t('svc.secure_note')}</span></p>
		{/if}
		<div class="row between actions">
			<span class="row">
				{#if testable}<button type="button" class="btn" onclick={test} disabled={!!busy}><Icon name="refresh" size={18} />{busy === 'test' ? t('common.loading') : t('svc.test')}</button>{/if}
			</span>
			<button type="submit" class="btn primary" disabled={!!busy || !current}>{busy === 'save' ? t('common.loading') : t('common.save')}</button>
		</div>
	</form>
</SetupCard>

<style>
	.note,
	.vat {
		gap: 8px;
		align-items: flex-start;
		flex-wrap: nowrap;
	}
	.note span,
	.vat span {
		flex: 1;
		min-width: 0;
	}
	.vat {
		color: var(--ok);
		margin: 0;
	}
	.actions {
		padding-block-start: var(--s2);
		border-block-start: 1px solid var(--border);
	}
</style>
