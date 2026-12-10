<script lang="ts">
	import { t } from '#lib/i18n/index.svelte.ts';
	import type { CompanyProfile } from '#lib/types.ts';
	import AddressFields from './AddressFields.svelte';
	import Field from './Field.svelte';

	let { profile = $bindable(), errors = {} }: { profile: CompanyProfile; errors?: Record<string, string> } = $props();
</script>

<div class="stack loose">
	<AddressFields bind:address={profile.address} {errors} idp="co" />
	<div class="grid c3">
		<Field id="co-phone" label={t('f.phone')} type="tel" bind:value={profile.phone} optional autocomplete="tel" dir="ltr" placeholder="+971 4 123 4567" error={errors.phone} />
		<Field id="co-email" label={t('f.email')} type="email" bind:value={profile.email} optional autocomplete="email" dir="ltr" error={errors.email} />
		<Field id="co-website" label={t('f.website')} type="url" bind:value={profile.website} optional dir="ltr" placeholder="https://" error={errors.website} />
	</div>
</div>
