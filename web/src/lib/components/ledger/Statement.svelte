<script lang="ts">
	// One financial statement (docs/LEDGER.md "Financial statements"): its columns (periods, or a period beside earlier
	// ones with the change), headings, accounts, subtotals and totals. An account's amount opens its general ledger for
	// that column's dates.
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money, monthLabel } from '#lib/format.ts';
	import { accountName, type Statement, type StatementColumn, type StatementRow } from '#lib/ledger.ts';

	let { s, ondrill }: { s: Statement; ondrill: (code: string, c: StatementColumn) => void } = $props();

	const head = $derived(s.columns.length > 1 || s.columns[0]?.key !== 'period');
	const monthEnd = (ymd: string) => new Date(Date.UTC(+ymd.slice(0, 4), +ymd.slice(5, 7), 0)).getUTCDate() === +ymd.slice(8, 10);
	function column(c: StatementColumn): string {
		if (c.key !== 'period') return tc('st.col', c.key);
		if (!c.from) return t('st.at', { date: date(c.to) });
		const month = c.from.endsWith('-01') && !!c.to && monthEnd(c.to) && c.from.slice(0, 7) === c.to.slice(0, 7);
		return month ? `${monthLabel(c.from.slice(0, 7))} ${c.from.slice(0, 4)}` : `${date(c.from)} – ${date(c.to)}`;
	}
	const label = (r: StatementRow) => (r.kind === 'subtotal' ? tc('st.sub', r.key) : tc('st.row', r.key));
	const cell = (a: string | null, c: StatementColumn | undefined) => (a === null ? '—' : c?.key === 'percent' ? `${a}%` : money(a));
</script>

<div class="table-wrap">
	<table class="table stmt" class:compact={s.kind === 'trial_balance'}>
		{#if head}
			<thead>
				<tr><th class="first"></th>{#each s.columns as c, j (j)}<th class="num">{column(c)}</th>{/each}</tr>
			</thead>
		{/if}
		<tbody>
			{#each s.rows as r, i (i)}
				{#if r.kind === 'heading'}
					<tr class="group"><th class="first" colspan={s.columns.length + 1}>{label(r)}</th></tr>
				{:else}
					<tr class={r.kind}>
						<td class="first">
							{#if r.kind === 'account'}<span class="code">{r.key}</span>{accountName({ code: r.key, name: r.name ?? r.key, role: r.role })}{#if r.flow}{' · '}{t(`st.flow.${r.flow}`)}{/if}{:else}{label(r)}{/if}
						</td>
						{#each r.amounts as a, j (j)}
							<td class="num nowrap">
								{#if r.kind === 'account' && s.columns[j]?.to && a !== null && Number(a) !== 0}
									<button type="button" class="cellbtn" title={t('st.open_ledger')} onclick={() => ondrill(r.key, s.columns[j])}>{cell(a, s.columns[j])}</button>
								{:else}
									{cell(a, s.columns[j])}
								{/if}
							</td>
						{/each}
					</tr>
				{/if}
			{/each}
		</tbody>
	</table>
</div>

<style>
	.stmt th.first,
	.stmt td.first {
		position: sticky;
		inset-inline-start: 0;
		background: var(--surface);
		min-inline-size: 12rem;
	}
	@media (max-width: 639px) {
		.stmt th.first,
		.stmt td.first {
			min-inline-size: 8.5rem;
		}
		.stmt.compact .first {
			min-inline-size: 5rem;
			overflow-wrap: anywhere;
		}
	}
	.group th {
		padding-block-start: var(--s3);
		font-size: 0.86rem;
		color: var(--text);
		font-weight: 600;
	}
	.subtotal td {
		color: var(--muted);
		font-weight: 500;
	}
	.total td {
		font-weight: 600;
		border-block-start: 2px solid var(--border-strong);
	}
	.code {
		display: inline-block;
		min-width: 3.4em;
		color: var(--muted);
		font-variant-numeric: tabular-nums;
		font-size: 0.86em;
	}
	.nowrap {
		white-space: nowrap;
	}
	.cellbtn {
		border: 0;
		background: none;
		/* The amount lines up with those of the other rows. */
		margin: -2px -4px;
		padding: 2px 4px;
		font: inherit;
		color: inherit;
		cursor: pointer;
		border-radius: var(--radius-sm);
	}
	.cellbtn:hover,
	.cellbtn:focus-visible {
		background: var(--accent-soft);
		color: var(--accent);
	}
</style>
