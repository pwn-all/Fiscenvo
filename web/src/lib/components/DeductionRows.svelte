<script lang="ts">
	// Typed deductions of a pay run line or a final settlement (docs/PAYROLL.md "Deductions"): kind, amount, note.
	// Loan and advance instalments name their loan; their amount is editable, the loan is not.
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import type { Deduction, DeductionKind } from '#lib/payroll.ts';
	import Icon from './Icon.svelte';

	let {
		items = $bindable(),
		kinds,
		loans = {},
		idp,
		errors = {},
		prefix = '',
		readonly = false
	}: {
		items: Deduction[];
		kinds: DeductionKind[];
		/** Loan id → label. */
		loans?: Record<string, string>;
		idp: string;
		errors?: Record<string, string>;
		/** Error keys of these rows: `${prefix}${i}.amount`. */
		prefix?: string;
		readonly?: boolean;
	} = $props();

	const err = (i: number, f: string) => errors[`${prefix}${i}.${f}`];
</script>

<div class="stack tight">
	{#each items as d, i (i)}
		<div class="ded">
			{#if d.loan_id}
				<span class="grow small">{tc('dedk', d.kind)} · {loans[d.loan_id] ?? ''}{#if err(i, 'loan_id')}<span class="err" role="alert"> · {tc('v', err(i, 'loan_id'))}</span>{/if}</span>
			{:else}
				<select class="grow" aria-label="{t('ded.kind')} {i + 1}" bind:value={d.kind} disabled={readonly} aria-invalid={!!err(i, 'kind')}>
					{#each kinds as k (k)}<option value={k}>{tc('dedk', k)}</option>{/each}
				</select>
				<input class="grow note" aria-label="{t('ded.note')} {i + 1}" placeholder={t('ded.note')} bind:value={d.note} readonly={readonly} maxlength="200" />
			{/if}
			<input class="amt" inputmode="decimal" dir="ltr" aria-label="{t('ded.amount')} {i + 1}" bind:value={d.amount} readonly={readonly} aria-invalid={!!err(i, 'amount')} />
			{#if !readonly}<button type="button" class="btn sm ghost" aria-label="{t('ded.remove')} {i + 1}" onclick={() => (items = items.filter((_, j) => j !== i))}><Icon name="trash" size={16} /></button>{/if}
		</div>
		{#if err(i, 'amount')}<span class="err small" role="alert">{tc('v', err(i, 'amount'))}</span>{/if}
	{/each}
	{#if !readonly}
		<button type="button" class="btn sm add" onclick={() => (items = [...items, { kind: kinds[0]!, amount: '', note: '' }])}><Icon name="plus" size={16} />{t('ded.add')}</button>
	{/if}
</div>

<style>
	/* Kind, note, amount, remove: one row on a wide screen, kind and note above amount on a phone. */
	.ded {
		display: grid;
		grid-template-columns: minmax(150px, 220px) minmax(0, 1fr) 110px auto;
		gap: var(--s1);
		align-items: center;
	}
	.ded:has(> span.grow) {
		grid-template-columns: minmax(0, 1fr) 110px auto;
	}
	.ded select,
	.ded input {
		min-height: 38px;
		padding: 6px 10px;
		min-width: 0;
		width: 100%;
	}
	.amt {
		text-align: end;
	}
	.add {
		align-self: flex-start;
	}
	.err {
		color: var(--danger);
	}
	@media (max-width: 640px) {
		.ded {
			grid-template-columns: minmax(0, 1fr) 96px auto;
		}
		.ded .note {
			grid-column: 1 / -1;
			grid-row: 2;
		}
	}
</style>
