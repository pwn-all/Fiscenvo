<script lang="ts">
	// Suppliers (docs/SUPPLIERS.md): profiles with bank details, a portal link and their checks before input tax is
	// deducted (FTA Decision 13/2026), plus the suppliers of orders and purchases that have no profile yet (opening one
	// creates it). The register of checks downloads for an FTA audit.
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { goto } from '$app/navigation';
	import { downloadBlob, get, getBlob, post } from '#lib/api.ts';
	import { canWrite, errorText, fieldErrors, toastError } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { fold, type Supplier } from '#lib/suppliers.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import Icon from '#lib/components/Icon.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import Field from '#lib/components/Field.svelte';
	import CustomFields from '#lib/components/CustomFields.svelte';
	import type { Values } from '#lib/custom.ts';

	const cid = $derived(page.params.cid!);
	let items = $state<Supplier[] | null>(null);
	let error = $state('');
	let q = $state('');
	let busy = $state(false);

	$effect(() => {
		const path = `/api/companies/${cid}/suppliers`;
		untrack(async () => {
			items = null;
			try {
				items = await get<Supplier[]>(path);
			} catch (e) {
				error = errorText(e);
			}
		});
	});

	async function register(format: 'csv' | 'pdf') {
		try {
			downloadBlob(await getBlob(`/api/companies/${cid}/suppliers/checks/export?format=${format}`), `supplier-checks.${format}`);
		} catch (e) {
			toastError(e);
		}
	}

	const shown = $derived((items ?? []).filter((s) => `${s.name} ${s.trn ?? ''}`.toLowerCase().includes(q.trim().toLowerCase())));

	// A profile about to be created: a new supplier's name and TRN are asked for first, and so are required custom
	// fields not filled yet. Nothing is created before it is saved.
	type Draft = { name: string; trn?: string | null; email?: string | null; country?: string };
	let pending = $state<Draft | null>(null);
	let naming = $state(false);
	let custom = $state<Values>({});
	let customErrors = $state<Record<string, string>>({});

	/** Opens a profile, creating it first for a supplier known only from orders and purchases. */
	async function openSupplier(s: Supplier | null) {
		if (s?.id) return goto(`/c/${cid}/suppliers/${s.id}`);
		naming = !s;
		customErrors = {};
		if (s) return create({ name: s.name, trn: s.trn, email: s.email, country: s.country });
		custom = {};
		pending = { name: q.trim(), trn: '' };
	}
	async function create(body: Draft, fields?: Values) {
		busy = true;
		try {
			const send = (allow_duplicate: boolean) =>
				post<Supplier>(`/api/companies/${cid}/suppliers`, { ...body, trn: body.trn?.trim() || null, custom_fields: fields, allow_duplicate });
			let made = await send(false);
			// The profile with this TRN goes by another name: the same company, or another member of its VAT group.
			if (body.trn?.trim() && fold(made.name) !== fold(body.name) && (await ask({ title: t('sup.same_trn', { name: made.name }), body: t('sup.same_trn_body'), confirm: t('sup.same_trn_new') }))) made = await send(true);
			pending = null;
			await goto(`/c/${cid}/suppliers/${made.id}`);
		} catch (e) {
			const errs = fieldErrors(e);
			if (naming ? Object.keys(errs).length : Object.keys(errs).some((k) => k.startsWith('custom_fields.'))) {
				if (!pending) custom = {};
				pending = body;
				customErrors = errs;
			} else toastError(e);
		} finally {
			busy = false;
		}
	}
</script>

<svelte:head><title>{t('sup.title')} · {t('app.name')}</title></svelte:head>

{#snippet badges(s: Supplier)}
	<span class="row badges">
		{#if s.verification?.level && s.verification.level !== 'none' && !s.verification.sufficient}
			<span class="badge warn">{t('vf.badge_enhanced_needed')}</span>
		{:else if s.verification?.level && s.verification.level !== 'none'}
			<span class="badge {s.verification.due_soon ? 'warn' : 'ok'}">{t('vf.badge_checked')}</span>
		{:else if s.verification?.expired}
			<span class="badge danger">{t('vf.badge_expired')}</span>
		{:else if s.verification && s.verification.requirement !== 'from_10000'}
			<span class="badge warn">{t('vf.badge_needed')}</span>
		{/if}
		<span class="badge {s.iban ? 'ok' : ''}">{s.iban ? t('sup.bank_ok') : t('sup.no_bank')}</span>
		{#if s.portal}<span class="badge info">{t('sup.portal_on')}</span>{/if}
	</span>
{/snippet}

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('sup.title')}</h1>
			<p class="muted small">{t('sup.intro')}</p>
		</div>
		<div class="row wrap-end">
			<button class="btn" onclick={() => register('pdf')}><Icon name="download" size={18} />{t('vf.register')}</button>
			<button class="btn ghost" onclick={() => register('csv')}>CSV</button>
			{#if canWrite()}<button class="btn primary" onclick={() => openSupplier(null)} disabled={busy}><Icon name="plus" size={18} />{t('sup.new')}</button>{/if}
		</div>
	</div>

	<div class="search">
		<Icon name="search" size={18} />
		<input type="search" placeholder={t('sup.search')} aria-label={t('sup.search')} bind:value={q} />
	</div>

	<section class="card flush" aria-live="polite">
		{#if error}
			<div class="alert danger" role="alert">{error}</div>
		{:else if !items}
			<div class="stack" style="padding: 16px">{#each [1, 2, 3] as i (i)}<div class="skeleton" style="height: 40px"></div>{/each}</div>
		{:else if shown.length}
			<ul class="list">
				{#each shown as s (s.id ?? `${s.name}|${s.trn}`)}
					<li>
						<button class="list-item plain" onclick={() => openSupplier(s)} disabled={busy || (!s.id && !canWrite())}>
							<Icon name="building" size={18} />
							<span class="grow stack tight">
								<span class="strong">{s.name}</span>
								<span class="small muted">{[s.trn, s.email].filter(Boolean).join(' · ') || s.country}</span>
							</span>
							{@render badges(s)}
							<Icon name="chevron" size={18} />
						</button>
					</li>
				{/each}
			</ul>
		{:else}
			<div class="empty">
				<h3>{items.length ? t('inv.empty_filtered') : t('sup.empty')}</h3>
				{#if !items.length}<p>{t('sup.empty_sub')}</p>{/if}
			</div>
		{/if}
	</section>
</div>

<Modal open={!!pending} title={t('sup.new')} onclose={() => (pending = null)}>
	<form
		class="stack"
		novalidate
		onsubmit={(e) => {
			e.preventDefault();
			if (pending) create($state.snapshot(pending), $state.snapshot(custom));
		}}
	>
		{#if pending && naming}
			<Field id="supn-name" label={t('sup.name')} bind:value={pending.name} maxlength={200} error={customErrors.name} />
			<Field id="supn-trn" label={t('sup.trn')} bind:value={pending.trn} optional dir="ltr" inputmode="numeric" error={customErrors.trn} />
		{/if}
		<CustomFields {cid} record="supplier" bind:values={custom} errors={customErrors} fresh idp="supn-cf" />
		<div class="row end">
			<button type="button" class="btn ghost" onclick={() => (pending = null)}>{t('common.cancel')}</button>
			<button class="btn primary" disabled={busy}>{busy ? t('common.loading') : t('common.save')}</button>
		</div>
	</form>
</Modal>

<style>
	.search {
		position: relative;
		display: flex;
		align-items: center;
		margin-block-end: var(--s2);
	}
	.search :global(svg) {
		position: absolute;
		inset-inline-start: 12px;
		color: var(--faint);
		pointer-events: none;
	}
	.search input {
		padding-inline-start: 40px;
	}
	.plain {
		width: 100%;
		background: none;
		border: 0;
		color: inherit;
		font: inherit;
		text-align: start;
		cursor: pointer;
	}
	.badges {
		gap: 6px;
		flex-wrap: wrap;
		justify-content: flex-end;
	}
	.wrap-end {
		flex-wrap: wrap;
		justify-content: flex-end;
	}
	@media (max-width: 639px) {
		.badges {
			display: none;
		}
	}
</style>
