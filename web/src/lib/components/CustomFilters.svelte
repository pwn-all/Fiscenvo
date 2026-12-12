<script lang="ts">
	// Filters for the custom fields a list shows (choices and yes/no; docs/CUSTOMIZATION.md).
	import { i18n, t } from '#lib/i18n/index.svelte.ts';
	import { filterable, labelOf, type FieldDef } from '#lib/custom.ts';

	let { fields, filter = $bindable({}) }: { fields: FieldDef[]; filter?: Record<string, string> } = $props();
	const shown = $derived(fields.filter(filterable));
</script>

{#each shown as f (f.key)}
	{@const label = labelOf(f, i18n.locale)}
	<select class="cf-filter" aria-label={label} bind:value={filter[f.key]}>
		<option value="">{label}: {t('cf.any')}</option>
		{#if f.type === 'yes_no'}
			<option value="yes">{label}: {t('cf.yes')}</option>
			<option value="no">{label}: {t('cf.no')}</option>
		{:else}
			{#each f.options as o (o)}<option value={o}>{label}: {o}</option>{/each}
		{/if}
	</select>
{/each}

<style>
	.cf-filter {
		width: auto;
		min-width: 140px;
		max-width: 100%;
	}
</style>
