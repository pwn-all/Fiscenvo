<script lang="ts">
	// One supplier (docs/SUPPLIERS.md): its details and bank details, address, offices, licence and representative, its
	// checks before input tax is deducted (FTA Decision 13/2026), its portal link, its orders and its bills with their
	// payment state, and the history of its profile.
	import { untrack } from 'svelte';
	import BillAmounts from '#lib/components/BillAmounts.svelte';
	import { page } from '$app/state';
	import { goto } from '$app/navigation';
	import { del, get, put } from '#lib/api.ts';
	import { changedMeanwhile } from '#lib/changed.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { trackEdits } from '#lib/dismiss.ts';
	import { guardUnsaved } from '#lib/unsaved.ts';
	import { canWrite, errorText, fieldErrors, level, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money } from '#lib/format.ts';
	import { PO_TONE, type PoSummary } from '#lib/purchasing.ts';
	import { tone, type Bill, type Licence, type Office, type Representative, type Supplier } from '#lib/suppliers.ts';
	import { decimalInput } from '#lib/calc.ts';
	import AddressFields from '#lib/components/AddressFields.svelte';
	import History from '#lib/components/History.svelte';
	import SupplierChecks from '#lib/components/SupplierChecks.svelte';
	import Field from '#lib/components/Field.svelte';
	import CountrySelect from '#lib/components/CountrySelect.svelte';
	import CustomerPortal from '#lib/components/CustomerPortal.svelte';
	import AccountStatement from '#lib/components/AccountStatement.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import CustomFields from '#lib/components/CustomFields.svelte';
	import DimsPicker from '#lib/components/DimsPicker.svelte';
	import CustomValues from '#lib/components/CustomValues.svelte';
	import LinkedFiles from '#lib/components/LinkedFiles.svelte';
	import PaymentTermsField from '#lib/components/PaymentTermsField.svelte';
	import RcDeclarations from '#lib/components/RcDeclarations.svelte';
	import type { Address, PaymentTerms, RcDeclaration } from '#lib/types.ts';
	import type { Values } from '#lib/custom.ts';

	const cid = $derived(page.params.cid!);
	const id = $derived(page.params.id!);
	let supplier = $state<Supplier | null>(null);
	let orders = $state<(PoSummary & { supplier_ack?: string | null })[]>([]);
	let bills = $state<Bill[]>([]);
	/** Transfers to companies count for the money laundering register, and nothing on the profile says what this one is. */
	let askKind = $state(false);
	const blankAddress = (country: string): Address => ({ street: '', city: '', country });
	const blankLicence = (): Licence => ({ number: '', authority: '', activities: '', expiry: '' });
	const blankRep = (): Representative => ({ name: '', id_type: 'emirates_id', id_number: '', id_expiry: '' });
	let form = $state({
		name: '',
		trn: '',
		kind: '',
		email: '',
		country: 'AE',
		iban: '',
		bic: '',
		custom_fields: {} as Values,
		dims: {} as Record<string, string>,
		payment_terms: null as PaymentTerms | null,
		address: null as Address | null,
		offices: [] as Office[],
		licence: blankLicence(),
		representative: blankRep(),
		expected: '',
		einvoicing_since: '',
		rc_declarations_given: [] as RcDeclaration[],
		outsourcing: { on: false, ct_trn: '', fte: '', supervised: false }
	});
	// The registered address takes the profile's country.
	$effect(() => {
		if (form.address && form.address.country !== form.country) form.address.country = form.country;
	});
	let errors = $state<Record<string, string>>({});
	let error = $state('');
	let busy = $state(false);
	const edits = trackEdits(() => form);
	guardUnsaved(() => edits.edited);

	async function load(path: string) {
		try {
			const r = await get<{ supplier: Supplier; orders: PoSummary[]; bills: Bill[]; ask_kind: boolean }>(path);
			supplier = r.supplier;
			orders = r.orders;
			bills = r.bills;
			askKind = r.ask_kind;
			edits.edited = false;
			const s = r.supplier;
			form = {
				name: s.name,
				trn: s.trn ?? '',
				kind: s.kind ?? '',
				email: s.email ?? '',
				country: s.country,
				iban: s.iban ?? '',
				bic: s.bic ?? '',
				custom_fields: { ...(s.custom_fields ?? {}) },
				dims: { ...(s.dims ?? {}) },
				payment_terms: s.payment_terms ?? null,
				address: s.address ? { ...s.address } : null,
				offices: (s.offices ?? []).map((o) => ({ label: o.label, address: { ...o.address } })),
				licence: { ...blankLicence(), ...(s.licence ?? {}) },
				representative: { ...blankRep(), ...(s.representative ?? {}) },
				expected: s.expected_annual_aed ?? '',
				einvoicing_since: s.einvoicing_since ?? '',
				rc_declarations_given: (s.rc_declarations_given ?? []).map((d) => ({ ...d, valid_until: d.valid_until ?? '' })),
				outsourcing: { on: !!s.outsourcing, ct_trn: s.outsourcing?.ct_trn ?? '', fte: s.outsourcing?.fte ?? '', supervised: !!s.outsourcing?.supervised }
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
			const blank = (v: string | null | undefined) => v?.trim() || null;
			const l = form.licence;
			const r = form.representative;
			supplier = await put<Supplier>(`/api/companies/${cid}/suppliers/${id}`, {
				name: form.name,
				trn: blank(form.trn),
				kind: form.kind || null,
				email: blank(form.email),
				country: form.country,
				iban: blank(form.iban),
				bic: blank(form.bic),
				custom_fields: $state.snapshot(form.custom_fields),
				dims: $state.snapshot(form.dims),
				payment_terms: $state.snapshot(form.payment_terms),
				address: form.address ? { ...$state.snapshot(form.address), country: form.country } : null,
				offices: $state.snapshot(form.offices),
				licence: [l.number, l.authority, l.activities, l.expiry].some(blank) ? { number: l.number.trim(), authority: blank(l.authority), activities: blank(l.activities), expiry: blank(l.expiry) } : null,
				representative: [r.name, r.id_number, r.id_expiry].some(blank) ? { name: r.name.trim(), id_type: r.id_type, id_number: r.id_number.trim(), id_expiry: blank(r.id_expiry) } : null,
				expected_annual_aed: blank(decimalInput(form.expected)),
				einvoicing_since: form.einvoicing_since || null,
				rc_declarations_given: $state.snapshot(form.rc_declarations_given).map((d) => ({ ...d, valid_until: d.valid_until || undefined })),
				outsourcing: form.outsourcing.on
					? { ct_trn: blank(form.outsourcing.ct_trn), fte: blank(decimalInput(form.outsourcing.fte)), supervised: form.outsourcing.supervised }
					: null,
				// Against the version shown: another member's save since is refused (409), not overwritten.
				updated_at: supplier?.updated_at
			});
			edits.edited = false;
			toast(t('sup.saved'));
		} catch (err) {
			if (await changedMeanwhile(err, () => load(`/api/companies/${cid}/suppliers/${id}`))) return;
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
			edits.edited = false;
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
				<a href="/c/{cid}/suppliers" class="small"><span class="back-arrow">←</span> {t('sup.title')}</a>
				<h1>{supplier.name}</h1>
				<p class="muted small">{[supplier.trn, supplier.email].filter(Boolean).join(' · ')}</p>
			</div>
		</div>

		<div class="grid two">
			<form class="card stack" onsubmit={save} {...edits.on} novalidate>
				<h2>{t('sup.details')}</h2>
				<Field id="sup-name" label={t('sup.name')} bind:value={form.name} error={errors.name} readonly={!write} />
				<div class="grid two-tight">
					<Field id="sup-trn" label={t('sup.trn')} bind:value={form.trn} optional dir="ltr" inputmode="numeric" error={errors.trn} readonly={!write} />
					<CountrySelect id="sup-country" label={t('sup.country')} bind:value={form.country} error={errors.country} disabled={!write} />
				</div>
				{#if askKind}
					<Field
						id="sup-kind"
						label={t('sup.kind')}
						bind:value={form.kind}
						options={[{ value: '', label: t('sup.kind_unsaid') }, { value: 'business', label: t('sup.kind.business') }, { value: 'individual', label: t('sup.kind.individual') }]}
						hint={t('sup.kind_hint')}
						error={errors.kind}
						disabled={!write}
					/>
				{/if}
				<Field id="sup-email" label={t('sup.email')} bind:value={form.email} optional dir="ltr" inputmode="email" error={errors.email} readonly={!write} />
				<div class="grid two-tight">
					<Field id="sup-iban" label={t('sup.iban')} bind:value={form.iban} optional dir="ltr" hint={t('sup.iban_hint')} error={errors.iban} readonly={!write} />
					<Field id="sup-bic" label={t('sup.bic')} bind:value={form.bic} optional dir="ltr" error={errors.bic} readonly={!write} />
				</div>
				{#key supplier.updated_at}<PaymentTermsField id="sup-terms" bind:value={form.payment_terms} hint={t('terms.supplier_hint')} error={errors['payment_terms.days']} />{/key}
				<Field id="sup-einv" label={t('sup.einvoicing_since')} type="date" bind:value={form.einvoicing_since} optional hint={t('sup.einvoicing_since_hint')} error={errors.einvoicing_since} readonly={!write} />
				<div class="grid c2 sup-dims"><DimsPicker {cid} id="sup-dims" bind:value={form.dims} disabled={!write} error={errors.dims} /></div>
				{#if write}<CustomFields {cid} record="supplier" bind:values={form.custom_fields} {errors} idp="sup-cf" />{/if}

				<fieldset class="stack tight section" disabled={!write}>
					<legend class="strong">{t('sup.address')}</legend>
					<p class="small muted">{t('sup.address_hint')}</p>
					{#if form.address}
						<AddressFields bind:address={form.address} {errors} idp="sup-addr" withCountry={false} />
						<div><button type="button" class="btn sm ghost" onclick={() => (form.address = null)}>{t('sup.address_remove')}</button></div>
					{:else}
						<div><button type="button" class="btn sm" onclick={() => (form.address = blankAddress(form.country))}><Icon name="plus" size={16} />{t('sup.address_add')}</button></div>
					{/if}
				</fieldset>

				<fieldset class="stack tight section" disabled={!write}>
					<legend class="strong">{t('sup.offices')}</legend>
					<p class="small muted">{t('sup.offices_hint')}</p>
					{#each form.offices as o, i (i)}
						<div class="stack tight office">
							<div class="row between">
								<div class="grow"><Field id="sup-office-{i}" label={t('sup.office_label')} bind:value={o.label} maxlength={100} error={errors[`offices.${i}.label`]} /></div>
								<button type="button" class="btn ghost icon" aria-label={t('common.delete')} onclick={() => (form.offices = form.offices.filter((_, n) => n !== i))}><Icon name="trash" size={18} /></button>
							</div>
							<AddressFields bind:address={o.address} {errors} idp="sup-office-{i}" prefix="offices.{i}.address." />
						</div>
					{/each}
					<div><button type="button" class="btn sm" onclick={() => form.offices.push({ label: '', address: blankAddress(form.country) })}><Icon name="plus" size={16} />{t('sup.office_add')}</button></div>
				</fieldset>

				<fieldset class="stack tight section" disabled={!write}>
					<legend class="strong">{t('sup.licence')}</legend>
					<div class="grid two-tight">
						<Field id="sup-lic" label={t('sup.licence_number')} bind:value={form.licence.number} optional dir="ltr" maxlength={50} error={errors['licence.number']} />
						<Field id="sup-lic-auth" label={t('sup.licence_authority')} bind:value={form.licence.authority as string} optional maxlength={100} error={errors['licence.authority']} />
						<Field id="sup-lic-exp" label={t('sup.licence_expiry')} type="date" bind:value={form.licence.expiry as string} optional error={errors['licence.expiry']} />
					</div>
					<Field id="sup-lic-act" label={t('sup.licence_activities')} type="textarea" rows={2} bind:value={form.licence.activities as string} optional hint={t('sup.licence_activities_hint')} error={errors['licence.activities']} />
				</fieldset>

				<fieldset class="stack tight section" disabled={!write}>
					<legend class="strong">{t('sup.representative')}</legend>
					<p class="small muted">{t('sup.representative_hint')}</p>
					<div class="grid two-tight">
						<Field id="sup-rep" label={t('sup.rep_name')} bind:value={form.representative.name} optional maxlength={200} error={errors['representative.name']} />
						<Field id="sup-rep-type" label={t('sup.rep_id_type')} bind:value={form.representative.id_type} options={[{ value: 'emirates_id', label: t('sup.rep_id.emirates_id') }, { value: 'passport', label: t('sup.rep_id.passport') }]} error={errors['representative.id_type']} />
						<Field id="sup-rep-id" label={t('sup.rep_id_number')} bind:value={form.representative.id_number} optional dir="ltr" maxlength={50} error={errors['representative.id_number']} />
						<Field id="sup-rep-exp" label={t('sup.rep_id_expiry')} type="date" bind:value={form.representative.id_expiry as string} optional error={errors['representative.id_expiry']} />
					</div>
				</fieldset>

				<Field id="sup-expected" label={t('sup.expected')} bind:value={form.expected} optional inputmode="decimal" dir="ltr" hint={t('sup.expected_hint')} error={errors.expected_annual_aed} readonly={!write} />
				<fieldset class="stack tight section" disabled={!write}>
					<legend class="strong">{t('ctx.outsourcing')}</legend>
					<label class="check"><input type="checkbox" bind:checked={form.outsourcing.on} /><span>{t('ctx.outsourcing_on')}</span></label>
					{#if form.outsourcing.on}
						<p class="small muted">{t('ctx.outsourcing_hint')}</p>
						<div class="grid two-tight">
							<Field id="sup-out-trn" label={t('ctx.ct_trn')} bind:value={form.outsourcing.ct_trn} optional dir="ltr" inputmode="numeric" error={errors['outsourcing.ct_trn']} />
							<Field id="sup-out-fte" label={t('ctx.provider_fte')} bind:value={form.outsourcing.fte} optional dir="ltr" inputmode="decimal" hint={t('ctx.fte_hint')} error={errors['outsourcing.fte']} />
						</div>
						<label class="check"><input type="checkbox" bind:checked={form.outsourcing.supervised} /><span>{t('ctx.supervised')}</span></label>
					{/if}
				</fieldset>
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
				{#key supplier.updated_at}<SupplierChecks {cid} supplierId={id} hasAddress={!!supplier.address} {write} />{/key}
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
							<BillAmounts bill={b} />
						</li>
					{/each}
				</ul>
			{/if}
		</section>
		<section class="card stack">
			<div class="stack tight">
				<h2>{t('rcv.statement')}</h2>
				<p class="small muted">{t('rcv.supplier_statement_intro')}</p>
			</div>
			<AccountStatement {cid} supplierId={id} />
		</section>
		<History {cid} kind="suppliers" {id} />
	{/if}
</div>

<style>
	.sup-dims:empty {
		display: none;
	}
	.two {
		display: grid;
		gap: var(--s2);
		grid-template-columns: minmax(0, 1fr);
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
			grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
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
	.section {
		border: 0;
		border-block-start: 1px solid var(--border);
		margin: 0;
		padding: var(--s2) 0 0;
		min-inline-size: 0;
	}
	.section legend {
		padding: 0;
		margin-block-end: 4px;
	}
	.office {
		padding: var(--s1);
		border: 1px solid var(--border);
		border-radius: var(--radius, 8px);
	}
</style>
