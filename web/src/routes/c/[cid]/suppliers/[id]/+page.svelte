<script lang="ts">
	// One supplier (docs/SUPPLIERS.md): its details and bank details, its portal link, its orders and its bills
	// with their payment state.
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { goto } from '$app/navigation';
	import { del, get, put } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { canWrite, errorText, fieldErrors, level, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money } from '#lib/format.ts';
	import { PO_TONE, type PoSummary } from '#lib/purchasing.ts';
	import { tone, type Bill, type Supplier } from '#lib/suppliers.ts';
	import Field from '#lib/components/Field.svelte';
	import CountrySelect from '#lib/components/CountrySelect.svelte';
	import CustomerPortal from '#lib/components/CustomerPortal.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import CustomFields from '#lib/components/CustomFields.svelte';
	import CustomValues from '#lib/components/CustomValues.svelte';
	import LinkedFiles from '#lib/components/LinkedFiles.svelte';
	import PaymentTermsField from '#lib/components/PaymentTermsField.svelte';
	import RcDeclarations from '#lib/components/RcDeclarations.svelte';
	import type { PaymentTerms, RcDeclaration } from '#lib/types.ts';
	import type { Values } from '#lib/custom.ts';

	const cid = $derived(page.params.cid!);
	const id = $derived(page.params.id!);
	let supplier = $state<Supplier | null>(null);
	let orders = $state<(PoSummary & { supplier_ack?: string | null })[]>([]);
	let bills = $state<Bill[]>([]);
	let form = $state({ name: '', trn: '', email: '', country: 'AE', iban: '', bic: '', custom_fields: {} as Values, payment_terms: null as PaymentTerms | null, rc_declarations_given: [] as RcDeclaration[] });
	let errors = $state<Record<string, string>>({});
	let error = $state('');
	let busy = $state(false);

	async function load(path: string) {
		try {
			const r = await get<{ supplier: Supplier; orders: PoSummary[]; bills: Bill[] }>(path);
			supplier = r.supplier;
			orders = r.orders;
			bills = r.bills;
			const s = r.supplier;
			form = {
				name: s.name,
				trn: s.trn ?? '',
				email: s.email ?? '',
				country: s.country,
				iban: s.iban ?? '',
				bic: s.bic ?? '',
				custom_fields: { ...(s.custom_fields ?? {}) },
				payment_terms: s.payment_terms ?? null,
				rc_declarations_given: (s.rc_declarations_given ?? []).map((d) => ({ ...d, valid_until: d.valid_until ?? '' }))
			};
		} catch (e) {
			error = errorText(e);
		}
	}

	$effect(() => {
		const path = `/api/companies/${cid}/suppliers/${id}`;
		untrack(() => load(path));
	});

	async function save(e: SubmitEvent) {
		e.preventDefault();
		busy = true;
		errors = {};
		try {
			const blank = (v: string) => v.trim() || null;
			supplier = await put<Supplier>(`/api/companies/${cid}/suppliers/${id}`, {
				name: form.name,
				trn: blank(form.trn),
				email: blank(form.email),
				country: form.country,
				iban: blank(form.iban),
				bic: blank(form.bic),
				custom_fields: $state.snapshot(form.custom_fields),
				payment_terms: $state.snapshot(form.payment_terms),
				rc_declarations_given: $state.snapshot(form.rc_declarations_given).map((d) => ({ ...d, valid_until: d.valid_until || undefined }))
			});
			toast(t('sup.saved'));
		} catch (err) {
			errors = fieldErrors(err);
			if (!Object.keys(errors).length) toastError(err);
		} finally {
			busy = false;
		}
	}

	async function remove() {
		if (!(await ask({ title: t('sup.delete_title'), body: t('sup.delete_body'), confirm: t('common.delete'), danger: true }))) return;
		try {
			await del(`/api/companies/${cid}/suppliers/${id}`);
			toast(t('sup.deleted'));
			goto(`/c/${cid}/suppliers`);
		} catch (e) {
			toastError(e);
		}
	}

	const write = $derived(canWrite() && level('purchases') === 'full');
</script>

<svelte:head><title>{supplier?.name ?? t('sup.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !supplier}
		<div class="skeleton" style="height: 240px"></div>
	{:else}
		<div class="page-head">
			<div class="stack tight">
				<a href="/c/{cid}/suppliers" class="small">← {t('sup.title')}</a>
				<h1>{supplier.name}</h1>
				<p class="muted small">{[supplier.trn, supplier.email].filter(Boolean).join(' · ')}</p>
			</div>
		</div>

		<div class="grid two">
			<form class="card stack" onsubmit={save} novalidate>
				<h2>{t('sup.details')}</h2>
				<Field id="sup-name" label={t('sup.name')} bind:value={form.name} error={errors.name} readonly={!write} />
				<div class="grid two-tight">
					<Field id="sup-trn" label={t('sup.trn')} bind:value={form.trn} optional dir="ltr" inputmode="numeric" error={errors.trn} readonly={!write} />
					<CountrySelect id="sup-country" label={t('sup.country')} bind:value={form.country} error={errors.country} disabled={!write} />
				</div>
				<Field id="sup-email" label={t('sup.email')} bind:value={form.email} optional dir="ltr" inputmode="email" error={errors.email} readonly={!write} />
				<div class="grid two-tight">
					<Field id="sup-iban" label={t('sup.iban')} bind:value={form.iban} optional dir="ltr" hint={t('sup.iban_hint')} error={errors.iban} readonly={!write} />
					<Field id="sup-bic" label={t('sup.bic')} bind:value={form.bic} optional dir="ltr" error={errors.bic} readonly={!write} />
				</div>
				{#key supplier.id}<PaymentTermsField id="sup-terms" bind:value={form.payment_terms} hint={t('terms.supplier_hint')} error={errors['payment_terms.days']} />{/key}
				{#if write}<CustomFields {cid} record="supplier" bind:values={form.custom_fields} {errors} idp="sup-cf" />{/if}
				{#if write || form.rc_declarations_given.length}
					<details open={!!form.rc_declarations_given.length}>
						<summary class="strong small">{t('rcd.given_title')}</summary>
						<p class="small muted">{t('rcd.given_hint')}</p>
						<RcDeclarations bind:list={form.rc_declarations_given} idp="sup-rcd" prefix="rc_declarations_given." scrap {errors} />
					</details>
				{/if}
				{#if write}
					<div class="row between">
						<button type="button" class="btn ghost danger" onclick={remove}><Icon name="trash" size={16} />{t('common.delete')}</button>
						<button type="submit" class="btn primary" disabled={busy}>{busy ? t('common.loading') : t('common.save')}</button>
					</div>
				{/if}
			</form>

			<div class="stack">
				{#if write}
					<CustomerPortal {cid} supplierId={id} customerEmail={supplier.email} />
				{:else}
					<CustomValues {cid} object="supplier" {id} values={supplier.custom_fields} />
				{/if}
				<LinkedFiles {cid} kind="supplier" {id} />
			</div>
		</div>

		<section class="card flush">
			<h2 class="pad">{t('sup.orders')}</h2>
			{#if !orders.length}
				<p class="muted pad">{t('sup.no_orders')}</p>
			{:else}
				<ul class="list">
					{#each orders as o (o.id)}
						<li>
							<a class="list-item" href="/c/{cid}/purchase-orders/{o.id}">
								<span class="grow stack tight">
									<span class="row wrap"><span class="strong mono">{o.number}</span><span class="badge {PO_TONE[o.status]}">{tc('pos', o.status)}</span>
										{#if o.supplier_ack}<span class="badge {o.supplier_ack === 'accepted' ? 'ok' : 'danger'}">{tc('sup.ack', o.supplier_ack)}</span>{/if}</span>
									<span class="small muted">{date(o.issue_date)}</span>
								</span>
								<span class="num strong">{money(o.total, o.currency)}</span>
							</a>
						</li>
					{/each}
				</ul>
			{/if}
		</section>

		<section class="card flush">
			<h2 class="pad">{t('sup.bills')}</h2>
			{#if !bills.length}
				<p class="muted pad">{t('sup.no_bills')}</p>
			{:else}
				<ul class="list">
					{#each bills as b (b.id)}
						<li class="list-item">
							<span class="grow stack tight">
								<span class="row wrap">
									<span class="strong mono">{b.number ?? '—'}</span>
									<span class="badge {tone(b.state)}">{tc('sup.state', b.state)}</span>
									{#if b.overdue}<span class="badge danger">{t('pay.overdue')}</span>{/if}
									{#if b.batch}<a class="small" href="/c/{cid}/supplier-payments/{b.batch.id}">{b.batch.number}</a>{/if}
								</span>
								<span class="small muted">
									{date(b.date)}{#if b.due_date && b.state !== 'paid'}{' · '}{t('sup.due', { date: date(b.due_date) })}{/if}{#if b.paid_at}{' · '}{t('sup.paid_on', { date: date(b.paid_at) })}{/if}
								</span>
							</span>
							<span class="num strong">{money(b.amount, b.currency)}</span>
						</li>
					{/each}
				</ul>
			{/if}
		</section>
	{/if}
</div>

<style>
	.two {
		display: grid;
		gap: var(--s2);
		grid-template-columns: 1fr;
		align-items: start;
		margin-block-end: var(--s2);
	}
	.two-tight {
		display: grid;
		gap: var(--s1);
		grid-template-columns: 1fr;
	}
	@media (min-width: 900px) {
		.two {
			grid-template-columns: 1fr 1fr;
		}
	}
	@media (min-width: 520px) {
		.two-tight {
			grid-template-columns: 1fr 1fr;
		}
	}
	.pad {
		padding: var(--s2) var(--s2) 0;
		margin: 0;
	}
	p.pad {
		padding-block-end: var(--s2);
	}
	section.card {
		margin-block-end: var(--s2);
	}
	.wrap {
		flex-wrap: wrap;
		gap: 6px;
	}
</style>
