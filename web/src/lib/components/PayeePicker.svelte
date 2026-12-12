<script lang="ts">
	// An admin links a bill to the supplier profile it is paid to (docs/SUPPLIERS.md): offered when the bill has
	// none, or its profile was deleted, and profiles fit it.
	import { put } from '#lib/api.ts';
	import { toast, toastError } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import type { Supplier } from '#lib/suppliers.ts';
	import type { Expense } from '#lib/types.ts';

	let { cid, billId, fits, onsaved }: { cid: string; billId: string; fits: Supplier[]; onsaved: (e: Expense) => void } = $props();
	let choice = $state('');
	let busy = $state(false);

	async function save() {
		busy = true;
		try {
			const e = await put<Expense>(`/api/companies/${cid}/expenses/${billId}/supplier`, { supplier_id: choice });
			toast(t('spay.payee_saved'));
			onsaved(e);
		} catch (e) {
			toastError(e);
		} finally {
			busy = false;
		}
	}
</script>

<div class="row wrap payee">
	<select aria-label={t('spay.payee_pick')} bind:value={choice}>
		<option value="">{t('spay.payee_pick')}</option>
		{#each fits as p (p.id)}
			<option value={p.id}>{[p.name, p.trn, p.iban ? `•••• ${p.iban.slice(-4)}` : t('spay.bill_no_iban')].filter(Boolean).join(' · ')}</option>
		{/each}
	</select>
	<button type="button" class="btn sm" onclick={save} disabled={!choice || busy}>{t('common.save')}</button>
</div>

<style>
	.payee {
		gap: var(--s1);
	}
	.payee select {
		flex: 1 1 14rem;
		width: auto;
		min-width: 0;
	}
</style>
