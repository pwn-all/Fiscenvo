<script lang="ts">
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { LEGAL_FORMS, LEGAL_ID_TYPES, type CompanyProfile } from '#lib/types.ts';
	import Field from './Field.svelte';
	import CountrySelect from './CountrySelect.svelte';

	let { profile = $bindable(), errors = {} }: { profile: CompanyProfile; errors?: Record<string, string> } = $props();

	const forms = $derived(LEGAL_FORMS.map((f) => ({ value: f, label: tc('legal_form', f) })));
	const idTypes = $derived(LEGAL_ID_TYPES.map((f) => ({ value: f, label: tc('legal_id_type', f) })));
</script>

<div class="grid c2">
	<div class="span2">
		<Field id="co-legal_name" label={t('f.legal_name')} bind:value={profile.legal_name} hint={t('h.legal_name')} autocomplete="organization" error={errors.legal_name} />
	</div>
	<Field id="co-legal_name_ar" label={t('f.legal_name_ar')} bind:value={profile.legal_name_ar} optional dir="rtl" error={errors.legal_name_ar} />
	<Field id="co-trade_name" label={t('f.trade_name')} bind:value={profile.trade_name} optional error={errors.trade_name} />
	<Field id="co-legal_form" label={t('f.legal_form')} bind:value={profile.legal_form} options={forms} />
	<Field id="co-legal_id_type" label={t('f.legal_id_type')} bind:value={profile.legal_id_type} options={idTypes} />
	<Field id="co-legal_id" label={t('f.legal_id')} bind:value={profile.legal_id} dir="ltr" error={errors.legal_id} />
	{#if profile.legal_id_type === 'TL'}
		<Field id="co-legal_id_authority" label={t('f.legal_id_authority')} bind:value={profile.legal_id_authority} hint={t('h.legal_id_authority')} error={errors.legal_id_authority} />
	{:else if profile.legal_id_type === 'PAS'}
		<CountrySelect id="co-passport_country" label={t('f.passport_country')} bind:value={profile.passport_country} error={errors.passport_country} />
	{/if}
	<Field id="co-licence_expiry" label={t('f.licence_expiry')} type="date" bind:value={profile.licence_expiry} optional error={errors.licence_expiry} />
</div>
