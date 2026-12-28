<script lang="ts" generics="T">
	// The VAT in a document brought over as one amount (docs/MIGRATION.md "The VAT in what is brought over"), entered once:
	// a credit note or a bad debt gives it back later, and so does a bill unpaid for six months.
	import { post } from '#lib/api.ts';
	import { fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { decimalInput } from '#lib/calc.ts';
	import { money } from '#lib/format.ts';
	import Field from './Field.svelte';

	let { path, bill = false, total, currency, onchange }: { path: string; bill?: boolean; total: string; currency: string; onchange: (saved: T) => void } = $props();

	let vat = $state('');
	let error = $state('');
	let busy = $state(false);

	async function save(e: SubmitEvent) {
		e.preventDefault();
		busy = true;
		error = '';
		try {
			onchange(await post<T>(`${path}/opening-vat`, { vat: decimalInput(vat).trim() || undefined }));
			toast(t('ov.saved'));
		} catch (err) {
			error = fieldErrors(err).vat ?? '';
			if (!error) toastError(err);
		} finally {
			busy = false;
		}
	}
</script>

<form class="card stack tight no-print" onsubmit={save} novalidate>
	<h2>{t('ov.title')}</h2>
	<p class="small muted">{t(bill ? 'ov.bill_hint' : 'ov.invoice_hint', { amount: money(total, currency) })}</p>
	<Field id="ov-vat" label={t('ov.vat', { currency })} bind:value={vat} inputmode="decimal" dir="ltr" error={error === 'out_of_range' ? t('ov.too_much') : error ? tc('v', error) : ''} />
	<div class="row end"><button class="btn primary" disabled={busy || !vat.trim()}>{busy ? t('common.loading') : t('common.save')}</button></div>
</form>
