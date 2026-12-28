<script lang="ts">
	import { onMount, untrack } from 'svelte';
	import { today } from '#lib/format.ts';
	import { get, post, put } from '#lib/api.ts';
	import { changedMeanwhile } from '#lib/changed.ts';
	import { askDuplicate } from '#lib/duplicate.ts';
	import { emptyAddress, normalizeAddress, validateAddress } from '#lib/profile.ts';
	import { errorText, fieldErrors, isAdmin, toast } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { clean, consumerContact, isTrn, length, normalizePhone, optEmail, optPhone, optTin, optTrn } from '#lib/validators.ts';
	import { EINVOICING_STATUSES, LEGAL_ID_TYPES, type Customer, type CustomerInput, type Delivery } from '#lib/types.ts';
	import Field from './Field.svelte';
	import AddressFields from './AddressFields.svelte';
	import CountrySelect from './CountrySelect.svelte';
	import Icon from './Icon.svelte';
	import CustomFields from './CustomFields.svelte';
	import DimsPicker from './DimsPicker.svelte';
	import PaymentTermsField from './PaymentTermsField.svelte';
	import RcDeclarations from './RcDeclarations.svelte';
	import { decimalInput } from '#lib/calc.ts';

	let {
		cid,
		customer = null,
		onsaved,
		oncancel,
		ondelete,
		onreload
	}: { cid: string; customer?: Customer | null; onsaved: (c: Customer) => void; oncancel?: () => void; ondelete?: () => void; onreload?: () => Promise<unknown> } = $props();

	const initial = (): CustomerInput => {
		if (!customer) return { kind: 'business', name: '', address: emptyAddress(), custom_fields: {}, cdd: {} };
		const { id: _id, created_at: _c, updated_at: _u, credit: _cr, overpaid: _o, ...rest } = customer;
		return $state.snapshot({ ...rest, address: { ...emptyAddress(), ...rest.address }, custom_fields: { ...rest.custom_fields }, cdd: { ...rest.cdd } });
	};
	// Credit and reminders: the limit as typed, the pause as two fields.
	let optIn = $state(untrack(() => customer?.whatsapp_consent?.phone ?? ''));
	let consentDate = $state(untrack(() => customer?.whatsapp_consent?.date ?? today()));
	let language = $state<'en' | 'ar'>(untrack(() => customer?.whatsapp_consent?.language ?? 'en'));
	let limit = $state(untrack(() => customer?.credit_limit ?? ''));
	let pause = $state(untrack(() => ({ on: !!customer?.dunning_pause, until: customer?.dunning_pause?.until ?? '', reason: customer?.dunning_pause?.reason ?? '' })));
	let c = $state<CustomerInput>(initial());
	const number = $derived(c.phone?.trim() ? normalizePhone(c.phone) : '');
	let errors = $state<Record<string, string>>({});
	let error = $state('');
	let busy = $state(false);
	// The version a save is checked against: a participant lookup saves the record too.
	let version = $state(untrack(() => customer?.updated_at));
	let checking = $state(false);
	// Price lists to choose from (docs/ITEMS.md "Price lists"); archived ones only when already chosen.
	let lists = $state<{ id: string; name: string; currency: string; archived: boolean }[]>([]);
	onMount(() => get<typeof lists>(`/api/companies/${cid}/price-lists`).then((x) => (lists = x), () => {}));
	const statuses = $derived([
		{ value: '', label: t('pe.status.auto') },
		...EINVOICING_STATUSES.map((s) => ({ value: s, label: t(`pe.status.${s}`) }))
	]);
	const abroad = $derived(c.address.country !== 'AE');

	/** Not live yet: the start of its phase (MD 244/2025 as amended: government entities 1 October 2027, others 1 July 2027). */
	function onStatus() {
		if (c.einvoicing_status === 'not_onboarded') c.einvoicing_from ||= c.kind === 'government' ? '2027-10-01' : '2027-07-01';
	}

	/** Asks the company's e-invoicing provider whether the saved customer is on Peppol; the server records the answer. */
	async function lookup() {
		if (!customer) return;
		checking = true;
		try {
			const r = await post<Customer & { registered: boolean }>(`/api/companies/${cid}/customers/${customer.id}/peppol-check`, { updated_at: version });
			[c.einvoicing_status, c.einvoicing_from, version] = [r.einvoicing_status, r.einvoicing_from, r.updated_at];
			toast(r.registered ? t('pe.found') : t('pe.not_found'));
		} catch (err) {
			toast(errorText(err), 'err');
		} finally {
			checking = false;
		}
	}

	const addShipTo = () => (c.ship_to = [...(c.ship_to ?? []), { address: emptyAddress(c.address.country) }]);
	const shipTo = (d: Delivery): Delivery => ({
		...d,
		party_name: opt(d.party_name),
		party_id: opt(d.party_id),
		address: normalizeAddress(d.address ?? emptyAddress())
	});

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
			// Self-billing is between VAT registrants only (Executive Regulation Art. 59(9)).
			trn: (c.self_billing_agreed || c.self_billed_by) && !opt(c.trn) ? 'required' : optTrn(c.trn),
			self_billing_until: c.self_billing_agreed && c.self_billing_until && c.self_billing_until < c.self_billing_agreed ? 'out_of_range' : null,
			'self_billed_by.agreed_on': c.self_billed_by && !c.self_billed_by.agreed_on ? 'required' : null,
			'self_billed_by.valid_until':
				c.self_billed_by?.valid_until && c.self_billed_by.agreed_on && c.self_billed_by.valid_until < c.self_billed_by.agreed_on ? 'out_of_range' : null,
			...validateAddress(c.address),
			...Object.assign({}, ...(c.ship_to ?? []).map((d, i) => validateAddress(d.address ?? emptyAddress(), `ship_to.${i}.address.`)))
		});
	}

	const opt = (v?: string) => (v && v.trim() ? v.trim() : undefined);
	// The server's rule (pint_ae::consumer): an individual without TRN, TIN, or Peppol ID is a consumer.
	const registrationChanged = $derived(!!customer?.trn && customer.trn !== opt(c.trn));
	const consumer = $derived(consumerContact(c));

	// Due diligence (AML): only the fields filled in; nothing at all when none is.
	const cddBody = () => {
		const out = Object.fromEntries(Object.entries(c.cdd ?? {}).map(([k, v]) => [k, opt(v)]).filter(([, v]) => v));
		return Object.keys(out).length ? out : undefined;
	};

	async function submit(e: SubmitEvent) {
		e.preventDefault();
		errors = validate();
		if (Object.keys(errors).length) return;
		const trn = opt(c.trn);
		const body: CustomerInput = {
			...c,
			kind: c.kind,
			name: c.name.trim(),
			legal_name: opt(c.legal_name),
			legal_name_ar: opt(c.legal_name_ar),
			trn,
			tin: (registrationChanged && opt(c.tin) === customer?.trn?.slice(0, 10) ? undefined : opt(c.tin)) ?? (trn && isTrn(trn) ? trn.slice(0, 10) : undefined),
			legal_id_type: c.legal_id && c.legal_id_type ? c.legal_id_type : undefined,
			legal_id: opt(c.legal_id),
			legal_id_authority: c.legal_id_type === 'TL' ? opt(c.legal_id_authority) : undefined,
			passport_country: c.legal_id_type === 'PAS' ? opt(c.passport_country)?.toUpperCase() : undefined,
			peppol_endpoint: opt(c.peppol_endpoint),
			einvoicing_status: c.einvoicing_status || undefined,
			einvoicing_from: c.einvoicing_status === 'not_onboarded' ? opt(c.einvoicing_from) : undefined,
			foreign_tax_id: opt(c.foreign_tax_id),
			ship_to: (c.ship_to ?? []).map(shipTo),
			email: opt(c.email),
			phone: number || undefined,
			whatsapp_consent: number && optIn === number ? { phone: number, date: consentDate, language } : undefined,
			address: normalizeAddress(c.address),
			notes: opt(c.notes),
			self_billing_agreed: opt(c.self_billing_agreed),
			self_billing_until: c.self_billing_agreed ? opt(c.self_billing_until ?? undefined) : undefined,
			self_billing_invoices_only: !!c.self_billing_agreed && !!c.self_billing_invoices_only,
			self_billed_by: c.self_billed_by?.agreed_on
				? { agreed_on: c.self_billed_by.agreed_on, valid_until: opt(c.self_billed_by.valid_until ?? undefined), invoices_only: !!c.self_billed_by.invoices_only }
				: undefined,
			custom_fields: c.custom_fields,
			payment_terms: c.payment_terms ?? null,
			same_vat_group: c.kind !== 'individual' && !!c.same_vat_group,
			designated_zone: opt(c.designated_zone),
			trn_verified_on: registrationChanged ? undefined : opt(c.trn_verified_on),
			trn_verification_file_id: registrationChanged ? undefined : c.trn_verification_file_id,
			rc_declarations: registrationChanged ? [] : (c.rc_declarations ?? []).map((d) => ({ ...d, valid_until: opt(d.valid_until) })),
			credit_limit: String(limit).trim() ? decimalInput(String(limit)) : null,
			credit_hold: !!c.credit_hold,
			dunning_pause: pause.on ? { until: opt(pause.until) ?? null, reason: opt(pause.reason) ?? null } : null,
			cdd: cddBody(),
			free_zone_person: !!c.free_zone_person,
			beneficial_recipient: !!c.free_zone_person && !!c.beneficial_recipient,
			reseller_evidence: opt(c.reseller_evidence),
			dims: c.dims
		};
		busy = true;
		error = '';
		try {
			const saved = await askDuplicate(
				(allow_duplicate) =>
					customer
						? put<Customer>(`/api/companies/${cid}/customers/${customer.id}`, { ...body, allow_duplicate, updated_at: version })
						: post<Customer>(`/api/companies/${cid}/customers`, { ...body, allow_duplicate }),
				t('cust.duplicate')
			);
			if (saved) onsaved(saved);
		} catch (err) {
			if (onreload && (await changedMeanwhile(err, onreload))) return;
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
		</div>
		{#if consumer}<p class="alert info small" role="status">{t('b2c.customer')}</p>{/if}
	</fieldset>

	<fieldset class="stack">
		<legend class="section-title">{t('pe.section')}</legend>
		<div class="grid c2">
			<Field id="cu-einv" label={t('pe.status')} bind:value={c.einvoicing_status} options={statuses} oninput={onStatus} error={errors.einvoicing_status} />
			{#if c.einvoicing_status === 'not_onboarded'}
				<Field id="cu-einv-from" label={t('pe.from')} type="date" bind:value={c.einvoicing_from} optional hint={t('pe.from_hint')} error={errors.einvoicing_from} />
			{/if}
			<Field id="cu-peppol" label={t('pe.peppol')} bind:value={c.peppol_endpoint} optional dir="ltr" hint={t('pe.peppol_hint')} error={errors.peppol_endpoint} />
			{#if abroad || c.foreign_tax_id}
				<Field id="cu-ftid" field="foreign_tax_id" label={t('pe.foreign_tax_id')} bind:value={c.foreign_tax_id} optional dir="ltr" hint={t('pe.foreign_tax_id_hint')} error={errors.foreign_tax_id} />
			{/if}
		</div>
		<p class="small muted">{t('pe.status_hint')}</p>
		{#if customer?.tin || customer?.peppol_endpoint}
			<div class="row wrap">
				<button type="button" class="btn sm" onclick={lookup} disabled={checking}><Icon name="search" size={16} />{checking ? t('common.loading') : t('pe.check')}</button>
				<span class="small muted">{t('pe.check_hint')}</span>
			</div>
		{/if}
	</fieldset>

	<fieldset class="stack">
		<legend class="section-title">{t('cust.address')}</legend>
		<AddressFields bind:address={c.address} {errors} idp="cu" />
	</fieldset>

	<fieldset class="stack">
		<legend class="section-title">{t('pe.ship_to')}</legend>
		<p class="small muted">{t('pe.ship_to_hint')}</p>
		{#each c.ship_to ?? [] as d, i (i)}
			<div class="ship stack">
				<div class="row between">
					<strong class="small">{d.party_name || d.address?.city || t('pe.ship_to')}</strong>
					<button type="button" class="btn ghost icon sm" aria-label={t('pe.remove_ship_to')} onclick={() => c.ship_to?.splice(i, 1)}><Icon name="trash" size={16} /></button>
				</div>
				<div class="grid c2">
					<Field id="cu-st{i}-name" label={t('dv.party_name')} bind:value={d.party_name} optional error={errors[`ship_to.${i}.party_name`]} />
					<Field id="cu-st{i}-id" label={t('dv.party_id')} bind:value={d.party_id} optional dir="ltr" hint={t('dv.party_id_hint')} error={errors[`ship_to.${i}.party_id`]} />
				</div>
				<AddressFields bind:address={() => d.address ?? emptyAddress(), (v) => (d.address = v)} {errors} idp="cu-st{i}" prefix="ship_to.{i}.address." />
			</div>
		{/each}
		<div><button type="button" class="btn sm" onclick={addShipTo}><Icon name="plus" size={16} />{t('pe.add_ship_to')}</button></div>
	</fieldset>

	<fieldset class="stack">
		<legend class="section-title">{t('cust.contact')}</legend>
		<div class="grid c2">
			<Field id="cu-email" label={t('f.email')} type="email" bind:value={c.email} optional dir="ltr" error={errors.email} />
			<Field id="cu-phone" label={t('f.phone')} type="tel" bind:value={c.phone} optional dir="ltr" error={errors.phone} />
		</div>
		{#if number}
			<label class="check">
				<input type="checkbox" checked={optIn === number} onchange={(e) => { optIn = e.currentTarget.checked ? number : ''; consentDate = today(); }} />
				<span>{t('rcv.wa_consent')}</span>
			</label>
			{#if optIn === number}
				<div class="grid c2">
					<Field id="cu-wa-date" field="whatsapp_consent" label={t('rcv.wa_date')} type="date" bind:value={consentDate} error={errors.whatsapp_consent} />
					<Field id="cu-wa-lang" label={t('rcv.wa_language')} bind:value={language} options={[{ value: 'en', label: t('rcv.wa_en') }, { value: 'ar', label: t('rcv.wa_ar') }]} />
				</div>
			{/if}
		{/if}
		<Field id="cu-notes" label={t('cust.notes')} type="textarea" bind:value={c.notes} optional rows={2} />
	</fieldset>

	{#if c.kind !== 'individual'}
		<label class="check" style="align-items: flex-start">
			<input type="checkbox" bind:checked={c.same_vat_group} aria-describedby="cu-group-hint" />
			<span class="stack tight">
				<span>{t('mnd.same_vat_group')}</span>
				<span id="cu-group-hint" class="small muted">{t('mnd.same_vat_group_hint')}</span>
			</span>
		</label>
	{/if}
	<fieldset class="stack">
		<legend class="section-title">{t('rcd.section')}</legend>
		<div class="grid c2">
			<Field id="cu-zone" label={t('dz.zone')} bind:value={c.designated_zone} optional maxlength={100} hint={t('dz.zone_hint')} error={errors.designated_zone} />
			{#if registrationChanged}
				<p class="alert warn small">{t('rcd.registration_changed')}</p>
			{:else}
				<Field id="cu-trn-verified" label={t('rcd.trn_verified_on')} type="date" bind:value={c.trn_verified_on} optional hint={t('rcd.trn_verified_hint')} error={errors.trn_verified_on} />
			{/if}
		</div>
		{#if !registrationChanged}
		<details open={!!c.rc_declarations?.length}>
			<summary class="strong small">{t('rcd.title')}</summary>
			<div class="stack tight">
				<p class="small muted">{t('rcd.hint')}</p>
				<RcDeclarations bind:list={() => c.rc_declarations ?? [], (v) => (c.rc_declarations = v)} idp="cu-rcd" prefix="rc_declarations." {errors} />
			</div>
		</details>
		{/if}
		<details open={!!c.free_zone_person || !!c.reseller_evidence}>
			<summary class="strong small">{t('ctx.fz_title')}</summary>
			<div class="stack tight">
				<p class="small muted">{t('ctx.fz_hint')}</p>
				<label class="check"><input type="checkbox" bind:checked={c.free_zone_person} /><span>{t('ctx.fz_person')}</span></label>
				{#if c.free_zone_person}
					<label class="check"><input type="checkbox" bind:checked={c.beneficial_recipient} /><span>{t('ctx.fz_beneficial')}</span></label>
				{/if}
				<Field id="cu-reseller" label={t('ctx.reseller_evidence')} bind:value={c.reseller_evidence} optional maxlength={300} hint={t('ctx.reseller_hint')} error={errors.reseller_evidence} />
			</div>
		</details>
	</fieldset>

	<details open={!!c.cdd && Object.values(c.cdd).some(Boolean)}>
		<summary class="strong small">{t('cdd.title')}</summary>
		<div class="stack tight">
			<p class="small muted">{t('cdd.hint')}</p>
			<div class="grid c2">
				{#if c.kind === 'individual'}
					<Field id="cu-cdd-id" label={t('cdd.id_number')} bind:value={c.cdd!.id_number} optional maxlength={50} dir="ltr" error={errors['cdd.id_number']} />
					<Field id="cu-cdd-dob" label={t('cdd.dob')} type="date" bind:value={c.cdd!.dob} optional error={errors['cdd.dob']} />
					<Field id="cu-cdd-nat" label={t('cdd.nationality')} bind:value={c.cdd!.nationality} optional maxlength={100} error={errors['cdd.nationality']} />
				{:else}
					<Field id="cu-cdd-tl" label={t('cdd.trade_licence')} bind:value={c.cdd!.trade_licence} optional maxlength={100} dir="ltr" error={errors['cdd.trade_licence']} />
					<Field id="cu-cdd-rep" label={t('cdd.representative')} bind:value={c.cdd!.representative} optional maxlength={200} error={errors['cdd.representative']} />
				{/if}
				<Field id="cu-cdd-exp" label={t('cdd.expiry')} type="date" bind:value={c.cdd!.expiry} optional error={errors['cdd.expiry']} />
				<Field id="cu-cdd-purpose" label={t('cdd.purpose')} bind:value={c.cdd!.purpose} optional maxlength={1000} error={errors['cdd.purpose']} />
			</div>
		</div>
	</details>

	<fieldset class="stack tight">
		<legend class="section-title">{t('cust.sb')}</legend>
		<p class="small muted">{t('cust.sb_hint')}</p>
		<div class="grid c2">
			<Field id="cu-sb" field="self_billing_agreed" label={t('cust.sb_date')} type="date" bind:value={c.self_billing_agreed} optional error={errors.self_billing_agreed} />
			{#if c.self_billing_agreed}
				<Field id="cu-sb-until" label={t('ei.sb_until')} type="date" bind:value={() => c.self_billing_until ?? '', (v) => (c.self_billing_until = v || null)} optional hint={t('ei.sb_until_hint')} error={errors.self_billing_until} />
			{/if}
		</div>
		{#if c.self_billing_agreed}
			<label class="check"><input type="checkbox" bind:checked={c.self_billing_invoices_only} /><span>{t('ei.sb_invoices_only')}</span></label>
		{/if}
		<hr class="divider" />
		<label class="check">
			<input type="checkbox" checked={!!c.self_billed_by} onchange={(e) => (c.self_billed_by = e.currentTarget.checked ? { agreed_on: '' } : null)} />
			<span class="stack tight"><span class="strong">{t('ei.sbb_toggle')}</span><span class="small muted">{t('ei.sbb_hint')}</span></span>
		</label>
		{#if c.self_billed_by}
			<div class="grid c2">
				<Field id="cu-sbb-from" field="self_billed_by.agreed_on" label={t('ei.sbb_from')} type="date" bind:value={c.self_billed_by.agreed_on} error={errors['self_billed_by.agreed_on']} />
				<Field id="cu-sbb-until" label={t('ei.sbb_until')} type="date" bind:value={() => c.self_billed_by?.valid_until ?? '', (v) => c.self_billed_by && (c.self_billed_by.valid_until = v || null)} optional error={errors['self_billed_by.valid_until']} />
			</div>
			<label class="check"><input type="checkbox" bind:checked={c.self_billed_by.invoices_only} /><span>{t('ei.sbb_invoices_only')}</span></label>
		{/if}
	</fieldset>

	<PaymentTermsField id="cu-terms" section bind:value={c.payment_terms} hint={t('terms.customer_hint')} error={errors['payment_terms.days']} />

	{#if lists.length}
		<Field
			id="cu-price-list"
			label={t('pl.customer_list')}
			bind:value={() => c.price_list_id ?? '', (v) => (c.price_list_id = v || null)}
			options={lists.filter((l) => !l.archived || l.id === c.price_list_id).map((l) => ({ value: l.id, label: `${l.name} · ${l.currency}` }))}
			placeholder={t('pl.catalogue_prices')}
			optional
			hint={t('pl.customer_hint')}
			error={errors.price_list_id}
		/>
	{/if}

	<fieldset class="stack">
		<legend class="section-title">{t('rcv.credit_section')}</legend>
		<div class="grid c2">
			<Field id="cu-limit" label={t('rcv.limit_aed')} bind:value={limit} optional inputmode="decimal" dir="ltr" hint={isAdmin() ? t('rcv.limit_hint') : t('rcv.limit_admin')} error={errors.credit_limit} disabled={!isAdmin()} />
		</div>
		<label class="check"><input type="checkbox" bind:checked={c.credit_hold} disabled={!isAdmin()} /><span>{t('rcv.hold_label')}</span></label>
		<label class="check"><input type="checkbox" bind:checked={pause.on} /><span>{t('rcv.pause_label')}</span></label>
		{#if pause.on}
			<div class="grid c2">
				<Field id="cu-pause-until" label={t('rcv.pause_until')} type="date" bind:value={pause.until} optional hint={t('rcv.pause_until_hint')} error={errors['dunning_pause.until']} />
				<Field id="cu-pause-reason" label={t('rcv.pause_reason')} bind:value={pause.reason} optional maxlength={500} error={errors['dunning_pause.reason']} />
			</div>
		{/if}
	</fieldset>

	<div class="grid c2 dims"><DimsPicker {cid} id="cu-dims" bind:value={c.dims} error={errors.dims} /></div>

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
	.dims:empty {
		display: none;
	}
	fieldset {
		border: 0;
		padding: 0;
		margin: 0;
	}
	legend {
		margin-block-end: var(--s1);
	}
	.ship {
		border: 1px solid var(--border);
		border-radius: var(--radius);
		padding: 12px;
	}
</style>
