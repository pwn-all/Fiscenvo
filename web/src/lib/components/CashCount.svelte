<script lang="ts">
	// A cash count (docs/BANK.md "Cash floats and entries"): what the float holds in the books against what was counted;
	// the difference is posted over or short to 7350.
	import { post } from '#lib/api.ts';
	import { fieldErrors, toastError } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { money, today } from '#lib/format.ts';
	import { decimalInput } from '#lib/calc.ts';
	import type { BankAccount } from '#lib/bank.ts';
	import Field from './Field.svelte';

	let { cid, account, ondone }: { cid: string; account: BankAccount; ondone: () => void } = $props();
	let form = $state({ date: today(), counted: '' });
	let result = $state<{ book: string; counted: string; difference: string } | null>(null);
	let errors = $state<Record<string, string>>({});
	let busy = $state(false);

	async function count(e: SubmitEvent) {
		e.preventDefault();
		busy = true;
		try {
			result = await post(`/api/companies/${cid}/bank/accounts/${account.id}/count`, { date: form.date, counted: decimalInput(form.counted) });
			errors = {};
		} catch (err) {
			errors = fieldErrors(err);
			if (!Object.keys(errors).length) toastError(err);
		} finally {
			busy = false;
		}
	}
</script>

{#if result}
	<div class="stack">
		<dl class="facts">
			<dt>{t('tr.count_book')}</dt><dd class="num">{money(result.book, account.currency)}</dd>
			<dt>{t('tr.count_counted')}</dt><dd class="num">{money(result.counted, account.currency)}</dd>
			<dt>{t('tr.count_difference')}</dt><dd class="num strong">{money(result.difference, account.currency)}</dd>
		</dl>
		<p class="small muted">{Number(result.difference) === 0 ? t('tr.count_even') : Number(result.difference) < 0 ? t('tr.count_short') : t('tr.count_over')}</p>
		<div class="row end"><button class="btn primary" onclick={ondone}>{t('tr.done')}</button></div>
	</div>
{:else}
	<form class="stack" onsubmit={count} novalidate>
		<p class="small muted">{t('tr.count_intro', { name: account.name, balance: money(account.balance, account.currency) })}</p>
		<div class="grid c2">
			<Field id="cc-date" label={t('tr.date')} type="date" bind:value={form.date} error={errors.date} />
			<Field id="cc-counted" label={t('tr.count_counted')} bind:value={form.counted} inputmode="decimal" dir="ltr" error={errors.counted} />
		</div>
		<div class="row end">
			<button type="button" class="btn ghost" onclick={ondone}>{t('common.cancel')}</button>
			<button type="submit" class="btn primary" disabled={busy || !form.counted}>{t('tr.count_post')}</button>
		</div>
	</form>
{/if}

<style>
	.facts {
		display: grid;
		grid-template-columns: 1fr auto;
		gap: 6px 16px;
		margin: 0;
	}
	.facts dd {
		margin: 0;
		text-align: end;
	}
</style>
