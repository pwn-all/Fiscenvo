<script lang="ts">
	// Boxes EmaraTax fills in itself (docs/TAX-FILING.md "VAT 201 prefill"): box 2 (tourist refunds, for a retailer in the
	// scheme) and box 6 (imports, from customs) as the portal shows them, and box 7 completing or correcting box 6.
	import { importDifference } from '#lib/calc.ts';
	import { money } from '#lib/format.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import type { BoxFigure, Filing, ImportAdjustment } from '#lib/types.ts';
	import Field from './Field.svelte';

	let {
		f,
		tourist,
		editable,
		pre2 = $bindable(),
		pre6 = $bindable(),
		box7 = $bindable(),
		errors,
		onbox7
	}: {
		f: Filing;
		tourist: boolean;
		editable: boolean;
		pre2: BoxFigure;
		pre6: BoxFigure;
		box7: ImportAdjustment;
		errors: Record<string, string>;
		/** Box 7 was edited (it is sent only then). */
		onbox7: () => void;
	} = $props();

	// The server sends `recorded_6` once customs' figure is saved; before that, box 6 itself holds the imports recorded.
	const box6 = $derived(f.vat?.boxes.find((b) => b.box === '6'));
	const recorded = $derived(f.vat?.recorded_6 ?? (box6 && { amount: box6.amount ?? '0', vat: box6.vat ?? '0' }));
	const proposed = $derived(recorded && importDifference(recorded, pre6));
	const showBox2 = $derived(tourist || !!f.prefilled?.['2']);
	const useProposed = () => {
		if (!proposed) return;
		box7 = { ...box7, amount: proposed.amount, vat: proposed.vat };
		onbox7();
	};
</script>

<section class="card stack">
	<div class="stack tight">
		<h2>{t('vbx.title')}</h2>
		<p class="small muted">{t('vbx.hint')}</p>
	</div>
	{#if showBox2}
		<fieldset class="stack tight" disabled={!editable}>
			<legend class="strong">{t('vbx.box2')}</legend>
			<div class="grid c2">
				<Field id="vbx-2-amount" label={t('vbx.amount')} bind:value={pre2.amount} inputmode="decimal" dir="ltr" placeholder="0.00" hint={t('vbx.box2_hint')} error={errors['prefilled.2.amount'] ?? errors['prefilled.2']} />
				<Field id="vbx-2-vat" label={t('vbx.vat')} bind:value={pre2.vat} inputmode="decimal" dir="ltr" placeholder="0.00" error={errors['prefilled.2.vat']} />
			</div>
		</fieldset>
	{/if}
	<fieldset class="stack tight" disabled={!editable}>
		<legend class="strong">{t('vbx.box6')}</legend>
		<div class="grid c2">
			<Field id="vbx-6-amount" label={t('vbx.amount')} bind:value={pre6.amount} inputmode="decimal" dir="ltr" optional hint={t('vbx.box6_hint')} error={errors['prefilled.6.amount'] ?? errors['prefilled.6']} />
			<Field id="vbx-6-vat" label={t('vbx.vat')} bind:value={pre6.vat} inputmode="decimal" dir="ltr" optional error={errors['prefilled.6.vat']} />
		</div>
		{#if recorded && proposed}<p class="small muted">{t('vbx.recorded', { amount: money(recorded.amount), vat: money(recorded.vat) })}</p>{/if}
	</fieldset>
	{#if proposed && (Number(proposed.amount) || Number(proposed.vat))}
		<div class="alert info row between wrap" role="status">
			<span>{t('vbx.proposed', { amount: money(proposed.amount), vat: money(proposed.vat) })}</span>
			{#if editable}<button type="button" class="btn sm" onclick={useProposed}>{t('vbx.use_proposed')}</button>{/if}
		</div>
	{/if}
	<fieldset class="stack tight" disabled={!editable}>
		<legend class="strong">{t('vbx.box7')}</legend>
		<div class="grid c2">
			<Field id="vbx-7-amount" label={t('vbx.amount')} bind:value={box7.amount} inputmode="decimal" dir="ltr" placeholder="0.00" oninput={onbox7} error={errors['box7.amount']} />
			<Field id="vbx-7-vat" label={t('vbx.vat')} bind:value={box7.vat} inputmode="decimal" dir="ltr" placeholder="0.00" oninput={onbox7} error={errors['box7.vat']} />
			<Field id="vbx-7-ref" label={t('vbx.reference')} bind:value={box7.reference} dir="ltr" maxlength={50} optional oninput={onbox7} error={errors['box7.reference']} />
			<Field id="vbx-7-note" label={t('vbx.note')} bind:value={box7.note} maxlength={300} oninput={onbox7} error={errors['box7.note']} />
		</div>
	</fieldset>
</section>

<style>
	legend {
		padding: 0;
		margin-block-end: 4px;
	}
</style>
