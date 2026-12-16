<script lang="ts">
	// A ledger report by tracking dimension (B115, docs/DIMENSIONS.md): a column per value, one for what no value takes
	// and the company's total. Each value takes its share of every line, so the columns add up to the total.
	import { untrack } from 'svelte';
	import { get } from '#lib/api.ts';
	import { errorText } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { date, money } from '#lib/format.ts';
	import { accountName, type BalanceSheet, type Basis, type PlGroup, type ProfitAndLoss, type TrialBalance } from '#lib/ledger.ts';

	let { cid, report, dimension, from, to, basis, ondrill }: { cid: string; report: 'pl' | 'tb' | 'bs'; dimension: string; from: string; to: string; basis: Basis; ondrill: (code: string, value: string) => void } = $props();

	type Report = ProfitAndLoss | TrialBalance | BalanceSheet;
	type Result = { dimension: { id: string; name: string }; report: string; columns: { value_id: string | null; name: string | null; archived: boolean; report: Report }[]; total: Report };
	// A balance sheet or trial balance is as of `to` (the server starts its year itself): the hidden `from` is not sent.
	const path = $derived(`/api/companies/${cid}/ledger/reports/by-dimension?dimension=${dimension}&report=${report}${report === 'pl' ? `&from=${from}` : ''}&to=${to}&as_of=${to}&basis=${basis}`);
	// The answer, its error and its loading are those of the latest request: shown only while it is the one the inputs
	// ask now, so neither another report's nor another date's figures appear under the heading, nor an older answer to
	// the same inputs (asked again after other filters) arriving after a newer one.
	let result = $state<{ path: string; data: Result | null; error: string } | null>(null);
	let pending = $state('');
	let seq = 0;
	const data = $derived(result?.path === path ? result.data : null);
	const error = $derived(result?.path === path ? result.error : '');
	const loading = $derived(pending === path);
	$effect(() => {
		const p = path;
		const n = ++seq;
		untrack(async () => {
			if (!/^\d{4}-\d{2}-\d{2}$/.test(to) || (report === 'pl' && !/^\d{4}-\d{2}-\d{2}$/.test(from))) return;
			pending = p;
			try {
				const r = await get<Result>(p);
				if (n === seq) result = { path: p, data: r, error: '' };
			} catch (e) {
				if (n === seq) result = { path: p, data: null, error: errorText(e) };
			} finally {
				if (n === seq) pending = '';
			}
		});
	});

	const all = $derived(data ? [...data.columns.map((c) => ({ value: c.value_id ?? 'none', name: c.name ?? t('dim.unassigned'), archived: c.archived, report: c.report })), { value: 'columns', name: t('lg.total'), archived: false, report: data.total }] : []);
	// Rows: every account any column has, in code order, with its amount in each column.
	type Row = { code: string; name: string; group?: string; amounts: string[] };
	const rows = $derived.by((): Row[] => {
		if (!data) return [];
		const lines = (r: Report): { code: string; name: string; group?: string; amount: string }[] => {
			if (report === 'pl') return (r as ProfitAndLoss).lines;
			if (report === 'tb') return (r as TrialBalance).rows.map((x) => ({ code: x.code, name: x.name, amount: (Number(x.debit) - Number(x.credit)).toFixed(2) }));
			const bs = r as BalanceSheet;
			return [...bs.assets.map((l) => ({ ...l, group: 'assets' })), ...bs.liabilities.map((l) => ({ ...l, group: 'liabilities' })), ...bs.equity.map((l) => ({ ...l, group: 'equity' }))];
		};
		const byCode = new Map<string, Row>();
		all.forEach((c, i) => {
			for (const l of lines(c.report)) {
				const row = byCode.get(l.code) ?? { code: l.code, name: l.name, group: l.group, amounts: all.map(() => '0') };
				row.amounts[i] = l.amount;
				byCode.set(l.code, row);
			}
		});
		return [...byCode.values()].sort((a, b) => a.code.localeCompare(b.code));
	});
	const plGroups: { group: PlGroup; total: keyof ProfitAndLoss }[] = [
		{ group: 'revenue', total: 'revenue' },
		{ group: 'cost_of_sales', total: 'cost_of_sales' },
		{ group: 'operating_expenses', total: 'operating_expenses' },
		{ group: 'other_income', total: 'other_income' },
		{ group: 'tax', total: 'corporate_tax' }
	];
	const bsGroups = [
		{ group: 'assets', title: 'lg.bs.assets', total: 'total_assets' },
		{ group: 'liabilities', title: 'lg.bs.liabilities', total: 'total_liabilities' },
		{ group: 'equity', title: 'lg.bs.equity', total: 'total_equity' }
	] as const;
	const cell = (v: string | undefined) => (Number(v) ? money(v!) : '—');
</script>

{#snippet accountRow(r: Row)}
	<tr>
		<td><button type="button" title={t('st.open_ledger')} onclick={() => ondrill(r.code, 'columns')}><span class="code">{r.code}</span>{accountName(r)}</button></td>
		{#each all as c, i (i)}
			<td class="num"><button type="button" title={t('st.open_ledger')} onclick={() => ondrill(r.code, c.value)}>{cell(r.amounts[i])}</button></td>
		{/each}
	</tr>
{/snippet}

{#if error}<div class="alert danger" role="alert">{error}</div>{/if}
<section class="card flush" class:dim={loading} aria-busy={loading}>
	{#if data}
		<div class="head">
			<div>
				<h2>{t(`lg.view.${report}`)} · {data.dimension.name}</h2>
				<p class="small muted">{report === 'pl' ? `${date(from)} – ${date(to)}` : `${t('lg.as_of')} ${date(to)}`} · {t(`lg.basis.${basis}`)}</p>
			</div>
		</div>
		<p class="small muted pad">{t('dim.report_hint')}</p>
		<div class="table-wrap">
			<table class="table">
				<thead>
					<tr>
						<th>{t('lg.account')}</th>
						{#each all as c, i (i)}<th class="num" class:muted={c.archived} class:total={i === all.length - 1}>{c.name}</th>{/each}
					</tr>
				</thead>
				<tbody>
					{#if report === 'pl'}
						{#each plGroups as g (g.group)}
							{@const list = rows.filter((r) => r.group === g.group)}
							{#if list.length}
								<tr class="group"><th colspan={all.length + 1}>{t(`lg.pl.${g.group}`)}</th></tr>
								{#each list as r (r.code)}
									{@render accountRow(r)}
								{/each}
								<tr class="sub"><td>{t('lg.total')} {t(`lg.pl.${g.group}`).toLowerCase()}</td>{#each all as c, i (i)}<td class="num">{money((c.report as ProfitAndLoss)[g.total] as string)}</td>{/each}</tr>
							{/if}
							{#if g.group === 'cost_of_sales'}<tr class="key"><td>{t('lg.pl.gross_profit')}</td>{#each all as c, i (i)}<td class="num">{money((c.report as ProfitAndLoss).gross_profit)}</td>{/each}</tr>{/if}
						{/each}
						<tr class="key total"><td>{t('lg.pl.net_profit')}</td>{#each all as c, i (i)}<td class="num">{money((c.report as ProfitAndLoss).net_profit)}</td>{/each}</tr>
					{:else if report === 'bs'}
						{#each bsGroups as g (g.group)}
							<tr class="group"><th colspan={all.length + 1}>{t(g.title)}</th></tr>
							{#each rows.filter((r) => r.group === g.group) as r (r.code)}
								{@render accountRow(r)}
							{/each}
							{#if g.group === 'equity'}
								<tr><td>{t('lg.bs.prior_years')}</td>{#each all as c, i (i)}<td class="num">{money((c.report as BalanceSheet).prior_years_earnings)}</td>{/each}</tr>
								<tr><td>{t('lg.bs.current_year')}</td>{#each all as c, i (i)}<td class="num">{money((c.report as BalanceSheet).current_year_earnings)}</td>{/each}</tr>
							{/if}
							<tr class="sub"><td>{t('lg.total')}</td>{#each all as c, i (i)}<td class="num">{money((c.report as BalanceSheet)[g.total])}</td>{/each}</tr>
						{/each}
					{:else}
						{#each rows as r (r.code)}
							{@render accountRow(r)}
						{/each}
					{/if}
				</tbody>
			</table>
		</div>
	{:else if loading}
		<div class="skeleton" style="height: 240px"></div>
	{/if}
</section>

<style>
	.head {
		display: flex;
		justify-content: space-between;
		gap: var(--s2);
		padding: var(--s3);
	}
	.pad {
		padding-inline: var(--s3);
		margin: 0;
	}
	th.total,
	td.num:last-child {
		font-weight: 600;
	}
	td button {
		border: 0;
		background: none;
		padding: 0;
		font: inherit;
		color: inherit;
		cursor: pointer;
	}
	td button:hover,
	td button:focus-visible {
		color: var(--accent);
		text-decoration: underline;
	}
	.code {
		display: inline-block;
		min-width: 3.4em;
		font-variant-numeric: tabular-nums;
	}
	td:first-child {
		white-space: nowrap;
	}
</style>
