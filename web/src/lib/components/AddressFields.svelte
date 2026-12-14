<script lang="ts">
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { EMIRATES, type Address } from '#lib/types.ts';
	import Field from './Field.svelte';
	import CountrySelect from './CountrySelect.svelte';

	// `withCountry`: off where the form has the country already (a supplier's profile).
	let {
		address = $bindable(),
		errors = {},
		idp,
		prefix = 'address.',
		withCountry = true
	}: { address: Address; errors?: Record<string, string>; idp: string; prefix?: string; withCountry?: boolean } = $props();

	const emirates = $derived(EMIRATES.map((e) => ({ value: e, label: tc('emirate', e) })));
</script>

<div class="grid c2">
	<div class="span2">
		<Field id="{idp}-street" label={t('f.street')} bind:value={address.street} autocomplete="address-line1" error={errors[prefix + 'street']} />
	</div>
	<Field id="{idp}-building" label={t('f.building')} bind:value={address.building} optional autocomplete="address-line2" />
	<Field id="{idp}-additional" label={t('f.additional')} bind:value={address.additional} optional />
	<Field id="{idp}-city" label={t('f.city')} bind:value={address.city} autocomplete="address-level2" error={errors[prefix + 'city']} />
	{#if address.country === 'AE'}
		<Field id="{idp}-emirate" label={t('f.emirate')} bind:value={address.emirate} options={emirates} placeholder={t('common.select')} error={errors[prefix + 'emirate']} />
	{:else}
		<Field id="{idp}-region" label={t('f.region')} bind:value={address.region} autocomplete="address-level1" error={errors[prefix + 'region']} />
	{/if}
	{#if withCountry}<CountrySelect id="{idp}-country" label={t('f.country')} bind:value={address.country} error={errors[prefix + 'country']} />{/if}
	<Field id="{idp}-po_box" label={t('f.po_box')} bind:value={address.po_box} optional dir="ltr" />
	<Field id="{idp}-postal_code" label={t('f.postal_code')} bind:value={address.postal_code} optional dir="ltr" autocomplete="postal-code" />
</div>
