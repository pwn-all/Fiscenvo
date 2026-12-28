<script lang="ts">
	// The VAT return against the books' VAT accounts (docs/TAX-FILING.md "Reconciliation with the books"; FTA RD 3.2.3).
	import { money } from '#lib/format.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import type { Filing } from '#lib/types.ts';

	let { accounts }: { accounts: NonNullable<Filing['vat_accounts']> } = $props();
	const opening = $derived([accounts.output, accounts.input].some((x) => Number(x.opening) !== 0));
	// In the period the company moved in: the previous app's figures.
	const moved = $derived(accounts.output.previous_app !== undefined);
	const cols = $derived(
		(['books', 'entered', 'previous_app', 'timing', 'return', 'unexplained', 'opening'] as const).filter((c) => (c !== 'opening' || opening) && (c !== 'previous_app' || moved))
	);
</script>

<section class="card stack">
	<div class="row between wrap">
		<h2>{t('vacc.title')}</h2>
		{#if accounts.ok}
			<span class="badge ok">{t('vacc.ok')}</span>
		{:else}
			<span class="badge danger">{t('vacc.differs')}</span>
		{/if}
	</div>
	<p class="small muted">{t('vacc.hint')}</p>
	{#if opening}<p class="small">{t('vacc.opening_hint')}</p>{/if}
	{#if moved}<p class="small">{t('vacc.previous_app_hint')}</p>{/if}
	{#if accounts.basis === 'cash'}<p class="small">{t('vacc.cash')}</p>{/if}
	<div class="table-wrap">
		<table class="table">
			<thead>
				<tr>
					<th></th>
					{#each cols as c (c)}<th class="num">{t(`vacc.${c}`)}</th>{/each}
				</tr>
			</thead>
			<tbody>
				{#each [['output', accounts.output], ['input', accounts.input]] as const as [side, row] (side)}
					<tr>
						<td class="side">{t(`vacc.${side}`)}</td>
						{#each cols as c (c)}
							<td class="num" class:danger={c === 'unexplained' && Number(row[c]) !== 0}>
								<span class="label small muted">{t(`vacc.${c}`)}</span>
								<bdi>{money(row[c] ?? '0')}</bdi>
							</td>
						{/each}
					</tr>
				{/each}
			</tbody>
		</table>
	</div>
</section>

<style>
	.danger {
		color: var(--danger);
		font-weight: 650;
	}
	.side {
		font-weight: 550;
		white-space: nowrap;
	}
	.table-wrap {
		container-type: inline-size;
	}
	.label {
		display: none;
	}
	@container (max-width: 640px) {
		thead {
			display: none;
		}
		table, tbody, tr, .label {
			display: block;
		}
		.table td {
			display: flex;
			flex-wrap: wrap;
			justify-content: space-between;
			gap: var(--s1);
			padding: var(--s1) 0;
			border: 0;
		}
		.table tr + tr {
			margin-block-start: var(--s2);
			padding-block-start: var(--s2);
			border-block-start: 1px solid var(--border);
		}
		.label {
			font-weight: 400;
		}
	}
</style>
