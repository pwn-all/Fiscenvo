<script lang="ts">
	// Corrections of earlier VAT returns reported in this one (docs/TAX-FILING.md "Corrections of earlier returns"): each
	// goes in the Amount and VAT columns of its box, coded OA (output figures) or IA (boxes 9 and 10).
	import { t } from '#lib/i18n/index.svelte.ts';
	import type { VatCorrection } from '#lib/types.ts';
	import Field from './Field.svelte';

	let {
		corrections = $bindable(),
		errors,
		editable,
		excise = false
	}: { corrections: VatCorrection[]; errors: Record<string, string>; editable: boolean; excise?: boolean } = $props();

	const BOXES = ['1a', '1b', '1c', '1d', '1e', '1f', '1g', '3', '4', '5', '9', '10'];
	// An excise return's corrections of earlier months (docs/EXCISE.md): boxes 1-5 and 7, value and tax.
	const boxes = $derived(
		excise
			? ['1', '2', '3', '4', '5', '7'].map((b) => ({ value: b, label: b }))
			: BOXES.map((b) => ({ value: b, label: `${b} · ${b === '9' || b === '10' ? 'IA' : 'OA'}` }))
	);
	const err = (i: number, f: string) => errors[`corrections.${i}.${f}`];
</script>

<section class="card stack">
	<div class="stack tight">
		<h2>{excise ? t('exc.title') : t('vc.title')}</h2>
		<p class="small muted">{excise ? t('exc.hint') : t('vc.hint')}</p>
	</div>
	{#each corrections as c, i (i)}
		<div class="grid c3 row-item">
			<Field id="vc-period-{i}" label={t('vc.period')} type="date" bind:value={c.period} readonly={!editable} error={err(i, 'period')} />
			<Field id="vc-box-{i}" label={t('vc.box')} bind:value={() => c.box, (v) => { c.box = v; if (!/^1[a-g]$/.test(v)) c.online = undefined; }} options={boxes} disabled={!editable} error={err(i, 'box')} />
			<Field id="vc-found-{i}" label={t('vc.found_on')} type="date" bind:value={c.found_on} optional readonly={!editable} error={err(i, 'found_on')} />
			<Field id="vc-amount-{i}" label={t('vc.amount')} bind:value={c.amount} inputmode="decimal" readonly={!editable} error={err(i, 'amount')} />
			<Field id="vc-vat-{i}" label={t('vc.vat')} bind:value={c.vat} inputmode="decimal" readonly={!editable} error={err(i, 'vat')} />
			<Field id="vc-note-{i}" label={t('vc.note')} bind:value={c.note} maxlength={300} readonly={!editable} error={err(i, 'note')} />
			{#if !excise && /^1[a-g]$/.test(c.box)}
				<label class="check span3"><input type="checkbox" bind:checked={c.online} disabled={!editable} /><span>{t('vc.online')}</span></label>
			{/if}
			{#if editable}
				<div class="row end span3">
					<button type="button" class="btn ghost sm" onclick={() => (corrections = corrections.filter((_, k) => k !== i))}>{t('vc.remove')}</button>
				</div>
			{/if}
		</div>
	{/each}
	{#if editable}
		<div>
			<button type="button" class="btn" onclick={() => (corrections = [...corrections, { period: '', box: excise ? '1' : '1b', amount: '', vat: '', note: '' }])}>
				{t('vc.add')}
			</button>
		</div>
	{/if}
</section>

<style>
	.row-item {
		padding-block-end: var(--s2);
		border-block-end: 1px solid var(--border);
	}
	.span3 {
		grid-column: 1 / -1;
	}
</style>
