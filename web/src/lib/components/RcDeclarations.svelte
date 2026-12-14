<script lang="ts">
	// Written declarations for the domestic reverse charge (Decree-Law Art. 48(4); Cabinet Decisions 127/2024 and
	// 153/2025): received from a buyer, or given to a supplier (`scrap`: metal scrap may be named, one per purchase).
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { RC_GOODS_TYPES, type RcDeclaration } from '#lib/types.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';

	let {
		list = $bindable([]),
		idp,
		prefix,
		scrap = false,
		errors = {}
	}: { list: RcDeclaration[]; idp: string; prefix: string; scrap?: boolean; errors?: Record<string, string> } = $props();

	const goods = $derived(RC_GOODS_TYPES.filter((g) => scrap || g !== 'DL8.48.8.3'));
	const add = () => (list = [...list, { goods_types: [], received_on: '' }]);
	function toggle(d: RcDeclaration, g: string, on: boolean) {
		d.goods_types = on ? [...d.goods_types, g] : d.goods_types.filter((x) => x !== g);
	}
</script>

<div class="stack tight">
	{#each list as d, i (i)}
		<div class="decl stack tight">
			<div class="row between">
				<strong class="small">{d.goods_types.map((g) => tc('rc', g)).join(', ') || t('rcd.new')}</strong>
				<button type="button" class="btn ghost icon sm" aria-label={t('rcd.remove')} onclick={() => list.splice(i, 1)}><Icon name="trash" size={16} /></button>
			</div>
			<fieldset class="goods">
				<legend class="small">{t('rcd.goods')}</legend>
				{#each goods as g (g)}
					<label class="check small"><input type="checkbox" checked={d.goods_types.includes(g)} onchange={(e) => toggle(d, g, e.currentTarget.checked)} /><span>{tc('rc', g)}</span></label>
				{/each}
				{#if errors[`${prefix}${i}.goods_types`]}<p class="small err" role="alert">{tc('v', errors[`${prefix}${i}.goods_types`])}</p>{/if}
			</fieldset>
			<div class="grid c2">
				<Field id="{idp}-{i}-on" label={t(scrap ? 'rcd.given_on' : 'rcd.received_on')} type="date" bind:value={d.received_on} error={errors[`${prefix}${i}.received_on`]} />
				<Field id="{idp}-{i}-until" label={t('rcd.valid_until')} type="date" bind:value={d.valid_until} optional error={errors[`${prefix}${i}.valid_until`]} />
			</div>
		</div>
	{/each}
	<div><button type="button" class="btn sm" onclick={add}><Icon name="plus" size={16} />{t('rcd.add')}</button></div>
</div>

<style>
	.decl {
		border: 1px solid var(--border);
		border-radius: var(--radius);
		padding: 12px;
	}
	.goods {
		border: 0;
		padding: 0;
		margin: 0;
		display: grid;
		gap: 4px var(--s2);
		grid-template-columns: repeat(auto-fill, minmax(220px, 1fr));
	}
	.goods legend,
	.goods p {
		grid-column: 1 / -1;
	}
</style>
