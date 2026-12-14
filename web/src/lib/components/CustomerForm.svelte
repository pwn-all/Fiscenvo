<script lang="ts">
	import { post, put } from '#lib/api.ts';
	import { emptyAddress, normalizeAddress, validateAddress } from '#lib/profile.ts';
	import { errorText, fieldErrors } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { clean, isTrn, length, normalizePhone, optEmail, optPhone, optTin, optTrn } from '#lib/validators.ts';
	import { LEGAL_ID_TYPES, type Customer, type CustomerInput } from '#lib/types.ts';
	import Field from './Field.svelte';
	import AddressFields from './AddressFields.svelte';
	import CountrySelect from './CountrySelect.svelte';
	import Icon from './Icon.svelte';
	import CustomFields from './CustomFields.svelte';
	import PaymentTermsField from './PaymentTermsField.svelte';

	let {
		cid,
		customer = null,
		onsaved,
		oncancel,
		ondelete
	}: { cid: string; customer?: Customer | null; onsaved: (c: Customer) => void; oncancel?: () => void; ondelete?: () => void } = $props();

	const initial = (): CustomerInput => {
		if (!customer) return { kind: 'business', name: '', address: emptyAddress(), custom_fields: {} };
		const { id: _id, created_at: _c, updated_at: _u, ...rest } = customer;
		return $state.snapshot({ ...rest, address: { ...emptyAddress(), ...rest.address }, custom_fields: { ...rest.custom_fields } });
	};
	let c = $state<CustomerInput>(initial());
	let errors = $state<Record<string, string>>({});
	let error = $state('');
	let busy = $state(false);

	const kinds = $derived((['business', 'government', 'individual'] as const).map((k) => ({ value: k, label: tc('kind', k) })));
	const idTypes = $derived([{ value: '', label: t('common.none') }, ...LEGAL_ID_TYPES.map((v) => ({ value: v, label: tc('legal_id_type', v) }))]);

	function validate() {
		return clean({
			name: length(c.name, 1, 200),
			legal_name: c.kind !== 'individual' ? length(c.legal_name, 2, 200) : length(c.legal_name, 2, 200, false),
			tin: optTin(c.tin),
			legal_id_authority: c.legal_id_type === 'TL' && c.legal_id ? length(c.legal_id_authority, 2, 120) : null,
			passport_country: c.legal_id_type === 'PAS' && c.legal_id && !/^[A-Z]{2}$/.test(c.passport_country ?? '') ? 'invalid' : null,
			email: optEmail(c.email),
			phone: optPhone(c.phone),
			// Self-billing is for VAT-registered suppliers only (Executive Regulation Art. 59(9)).
			trn: c.self_billing_agreed && !opt(c.trn) ? 'required' : optTrn(c.trn),
			...validateAddress(c.address)
		});
	}

	const opt = (v?: string) => (v && v.trim() ? v.trim() : undefined);
	// The server's rule (pint_ae::consumer): an individual without TRN, TIN or Peppol endpoint is a consumer.
	const consumer = $derived(c.kind === 'individual' && !opt(c.trn) && !opt(c.tin) && !opt(c.peppol_endpoint));

	async function submit(e: SubmitEvent) {
		e.preventDefault();
		errors = validate();
		if (Object.keys(errors).length) return;
		const trn = opt(c.trn);
		const body: CustomerInput = {
			kind: c.kind,
			name: c.name.trim(),
			legal_name: opt(c.legal_name),
			legal_name_ar: opt(c.legal_name_ar),
			trn,
			tin: opt(c.tin) ?? (trn && isTrn(trn) ? trn.slice(0, 10) : undefined),
			legal_id_type: c.legal_id && c.legal_id_type ? c.legal_id_type : undefined,
			legal_id: opt(c.legal_id),
			legal_id_authority: c.legal_id_type === 'TL' ? opt(c.legal_id_authority) : undefined,
			passport_country: c.legal_id_type === 'PAS' ? opt(c.passport_country)?.toUpperCase() : undefined,
			peppol_endpoint: opt(c.peppol_endpoint),
			email: opt(c.email),
			phone: c.phone?.trim() ? normalizePhone(c.phone) : undefined,
			address: normalizeAddress(c.address),
			notes: opt(c.notes),
			self_billing_agreed: opt(c.self_billing_agreed),
			custom_fields: c.custom_fields,
			payment_terms: c.payment_terms ?? null
		};
		busy = true;
		error = '';
		try {
			const saved = customer
				? await put<Customer>(`/api/companies/${cid}/customers/${customer.id}`, { ...body, updated_at: customer.updated_at })
				: await post<Customer>(`/api/companies/${cid}/customers`, body);
			onsaved(saved);
		} catch (err) {
			error = errorText(err);
			errors = fieldErrors(err);
		} finally {
			busy = false;
		}
	}
</script>

<form class="stack loose" onsubmit={submit} novalidate>
	{#if error}<div class="alert danger" role="alert">{error}</div>{/if}
	<div class="grid c2">
		<Field id="cu-kind" label={t('cust.kind')} bind:value={c.kind} options={kinds} />
		<Field id="cu-name" label={t('cust.name')} bind:value={c.name} error={errors.name} />
		<Field id="cu-legal_name" label={t('cust.legal_name')} bind:value={c.legal_name} optional={c.kind === 'individual'} error={errors.legal_name} />
		<Field id="cu-legal_name_ar" label={t('cust.legal_name_ar')} bind:value={c.legal_name_ar} optional dir="rtl" />
	</div>

	<fieldset class="stack">
		<legend class="section-title">{t('cust.identifiers')}</legend>
		<div class="grid c2">
			<Field id="cu-trn" label={t('f.trn')} bind:value={c.trn} optional inputmode="numeric" maxlength={15} dir="ltr" hint={t('h.trn')} error={errors.trn} />
			<Field id="cu-tin" label={t('f.tin')} bind:value={c.tin} optional inputmode="numeric" maxlength={10} dir="ltr" error={errors.tin} />
			<Field id="cu-legal_id_type" label={t('f.legal_id_type')} bind:value={c.legal_id_type} options={idTypes} />
			<Field id="cu-legal_id" label={t('f.legal_id')} bind:value={c.legal_id} optional dir="ltr" error={errors.legal_id} />
			{#if c.legal_id_type === 'TL'}
				<Field id="cu-legal_id_authority" label={t('f.legal_id_authority')} bind:value={c.legal_id_authority} hint={t('h.legal_id_authority')} error={errors.legal_id_authority} />
			{:else if c.legal_id_type === 'PAS'}
				<CountrySelect id="cu-passport_country" label={t('f.passport_country')} bind:value={c.passport_country} error={errors.passport_country} />
			{/if}
			<Field id="cu-peppol" label={t('cust.peppol')} bind:value={c.peppol_endpoint} optional dir="ltr" hint={t('cust.peppol_hint')} error={errors.peppol_endpoint} />
		</div>
		{#if consumer}<p class="alert info small" role="status">{t('b2c.customer')}</p>{/if}
	</fieldset>

	<fieldset class="stack">
		<legend class="section-title">{t('cust.address')}</legend>
		<AddressFields bind:address={c.address} {errors} idp="cu" />
	</fieldset>

	<fieldset class="stack">
		<legend class="section-title">{t('cust.contact')}</legend>
		<div class="grid c2">
			<Field id="cu-email" label={t('f.email')} type="email" bind:value={c.email} optional dir="ltr" error={errors.email} />
			<Field id="cu-phone" label={t('f.phone')} type="tel" bind:value={c.phone} optional dir="ltr" error={errors.phone} />
		</div>
		<Field id="cu-notes" label={t('cust.notes')} type="textarea" bind:value={c.notes} optional rows={2} />
	</fieldset>

	<fieldset class="stack tight">
		<legend class="section-title">{t('cust.sb')}</legend>
		<p class="small muted">{t('cust.sb_hint')}</p>
		<div class="grid c2">
			<Field id="cu-sb" label={t('cust.sb_date')} type="date" bind:value={c.self_billing_agreed} optional error={errors.self_billing_agreed} />
		</div>
	</fieldset>

	<PaymentTermsField id="cu-terms" section bind:value={c.payment_terms} hint={t('terms.customer_hint')} error={errors['payment_terms.days']} />

	<CustomFields {cid} record="customer" bind:values={c.custom_fields} {errors} fresh={!customer} idp="cu-cf" />

	<div class="row between">
		{#if ondelete}<button type="button" class="btn danger" onclick={ondelete}><Icon name="trash" size={18} />{t('common.delete')}</button>{:else}<span></span>{/if}
		<div class="row">
			{#if oncancel}<button type="button" class="btn" onclick={oncancel}>{t('common.cancel')}</button>{/if}
			<button type="submit" class="btn primary" disabled={busy}>{busy ? t('common.loading') : t('common.save')}</button>
		</div>
	</div>
</form>

<style>
	fieldset {
		border: 0;
		padding: 0;
		margin: 0;
	}
	legend {
		margin-block-end: var(--s1);
	}
</style>
