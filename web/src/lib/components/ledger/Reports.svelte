<script lang="ts">
	// Financial reports from the ledger: P&L, balance sheet, trial balance, general ledger (drill-down).
	import { untrack } from 'svelte';
	import { get, downloadBlob } from '#lib/api.ts';
	import { errorText } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money, today } from '#lib/format.ts';
	import { accountName, toCsv, type Account, type BalanceSheet, type Basis, type FxReport, type GeneralLedger, type PlGroup, type ProfitAndLoss, type TrialBalance } from '#lib/ledger.ts';
	import Field from '#lib/components/Field.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import Amount from '#lib/components/Amount.svelte';

	let { cid, accounts, basis: defaultBasis }: { cid: string; accounts: Account[]; basis: Basis } = $props();

	type View = 'pl' | 'bs' | 'tb' | 'gl' | 'fx';
	let view = $state<View>('pl');
	const now = today();
	let from = $state(`${now.slice(0, 4)}-01-01`);
	let to = $state(now);
	let basis = $state<Basis>(untrack(() => defaultBasis));
	let account = $state('1010');
	// The report and the view it was loaded for, so a view switch never renders another view's data.
	let result = $state<{ view: View; value: ProfitAndLoss | BalanceSheet | TrialBalance | GeneralLedger | FxReport } | null>(null);
	const data = $derived(result?.view === view ? result.value : null);
	let error = $state('');
	let loading = $state(false);

	const path = $derived(
		{
			pl: `profit-and-loss?from=${from}&to=${to}`,
			bs: `balance-sheet?as_of=${to}`,
			tb: `trial-balance?as_of=${to}`,
			gl: `general-ledger?account=${account}&from=${from}&to=${to}`,
			fx: `fx?from=${from}&to=${to}`
		}[view] + `&basis=${basis}`
	);

	$effect(() => {
		const p = path;
		const v = view;
		untrack(() => load(p, v));
	});

	async function load(p: string, v: View) {
		if (!/^\d{4}-\d{2}-\d{2}$/.test(to) || (view !== 'bs' && view !== 'tb' && !/^\d{4}-\d{2}-\d{2}$/.test(from))) return;
		loading = true;
		error = '';
		try {
			const value = await get<ProfitAndLoss | BalanceSheet | TrialBalance | GeneralLedger | FxReport>(`/api/companies/${cid}/ledger/reports/${p}`);
			if (p === path) result = { view: v, value }; // a slower, older request must not win
		} catch (e) {
			error = errorText(e);
		} finally {
			loading = false;
		}
	}

	function drill(code: string) {
		account = code;
		view = 'gl';
	}

	const pl = $derived(view === 'pl' ? (data as ProfitAndLoss | null) : null);
	const bs = $derived(view === 'bs' ? (data as BalanceSheet | null) : null);
	const tb = $derived(view === 'tb' ? (data as TrialBalance | null) : null);
	const gl = $derived(view === 'gl' ? (data as GeneralLedger | null) : null);
	const fx = $derived(view === 'fx' ? (data as FxReport | null) : null);
	// The general ledger shows amounts in another currency beside AED when the account has any (FTA Audit File
	// guide, Appendix 1).
	const glFcy = $derived(!!gl?.lines.some((l) => l.fcy));
	const fcy = (l: GeneralLedger['lines'][number]) => (l.fcy ? money(l.fcy.amount, l.fcy.currency) : '');
	const plGroups: { group: PlGroup; total: keyof ProfitAndLoss }[] = [
		{ group: 'revenue', total: 'revenue' },
		{ group: 'cost_of_sales', total: 'cost_of_sales' },
		{ group: 'operating_expenses', total: 'operating_expenses' },
		{ group: 'other_income', total: 'other_income' },
		{ group: 'tax', total: 'corporate_tax' }
	];
	const balanced = $derived(bs ? Math.abs(Number(bs.total_assets) - Number(bs.total_liabilities) - Number(bs.total_equity)) < 0.005 : true);

	function exportCsv() {
		if (!data) return;
		let rows: (string | number)[][] = [];
		if (pl) {
			rows = [[t('lg.code'), t('lg.account'), t('lg.group'), t('lg.amount')], ...pl.lines.map((l) => [l.code, accountName(l), t(`lg.pl.${l.group}`), l.amount])];
			rows.push([], ['', t('lg.pl.net_profit'), '', pl.net_profit]);
		} else if (bs) {
			const part = (title: string, list: { code: string; name: string; amount: string }[]) => [[title], ...list.map((l) => [l.code, accountName(l), l.amount])];
			rows = [...part(t('lg.bs.assets'), bs.assets), ...part(t('lg.bs.liabilities'), bs.liabilities), ...part(t('lg.bs.equity'), bs.equity)];
			rows.push(['', t('lg.bs.prior_years'), bs.prior_years_earnings], ['', t('lg.bs.current_year'), bs.current_year_earnings]);
		} else if (tb) {
			rows = [[t('lg.code'), t('lg.account'), t('lg.debit'), t('lg.credit')], ...tb.rows.map((r) => [r.code, accountName(r), r.debit, r.credit])];
			rows.push(['', t('lg.total'), tb.total_debit, tb.total_credit]);
		} else if (gl) {
			rows = [[t('lg.date'), t('lg.source'), t('lg.reference'), t('lg.memo'), t('lg.debit'), t('lg.credit'), t('lg.balance'), t('mny.fx_currency'), t('mny.gl_fcy')]];
			rows.push(['', '', '', t('lg.opening'), '', '', gl.opening]);
			rows.push(...gl.lines.map((l) => [l.date, tc('lg.src', l.source), l.reference, l.memo, l.debit, l.credit, l.balance, l.fcy?.currency ?? '', l.fcy?.amount ?? '']));
		} else if (fx) {
			rows = [[t('mny.fx_currency'), t('lg.date'), t('lg.source'), t('lg.reference'), t('mny.gl_fcy'), t('lg.amount')]];
			for (const c of fx.currencies) rows.push(...c.items.map((i) => [c.currency, i.date, t(`mny.fx_kind.${i.kind}`), i.reference, i.amount, i.gain]));
			rows.push(['', '', '', t('mny.fx_total'), '', fx.total]);
		}
		downloadBlob(toCsv(rows), `${view}-${basis}-${to}.csv`);
	}
</script>

<div class="stack">
	<div class="row between wrap">
		<div class="tabs" role="tablist">
			{#each ['pl', 'bs', 'tb', 'gl', 'fx'] as const as v (v)}
				<button role="tab" aria-selected={view === v} onclick={() => (view = v)}>{t(`lg.view.${v}`)}</button>
			{/each}
		</div>
		<button class="btn" onclick={exportCsv} disabled={!data}><Icon name="download" size={18} />CSV</button>
	</div>

	<div class="filters">
		{#if view === 'gl'}
			<Field id="lg-account" label={t('lg.account')} bind:value={account} options={accounts.map((a) => ({ value: a.code, label: `${a.code} · ${accountName(a)}` }))} />
		{/if}
		{#if view === 'pl' || view === 'gl' || view === 'fx'}<Field id="lg-from" label={t('lg.from')} type="date" bind:value={from} />{/if}
		<Field id="lg-to" label={view === 'pl' || view === 'gl' || view === 'fx' ? t('lg.to') : t('lg.as_of')} type="date" bind:value={to} />
		<Field
			id="lg-basis"
			label={t('lg.basis')}
			bind:value={basis}
			options={[
				{ value: 'accrual', label: t('lg.basis.accrual') },
				{ value: 'cash', label: t('lg.basis.cash') }
			]}
		/>
	</div>

	{#if error}<div class="alert danger" role="alert">{error}</div>{/if}

	<section class="card flush" class:dim={loading} aria-busy={loading}>
		{#if pl}
			<div class="head">
				<div>
					<h2>{t('lg.view.pl')}</h2>
					<p class="small muted">{date(pl.from)} – {date(pl.to)} · {t(`lg.basis.${pl.basis}`)}</p>
				</div>
				<div class="figure">
					<span class="small muted">{t('lg.pl.net_profit')}</span>
					<span class="big" class:neg={Number(pl.net_profit) < 0}><Amount value={pl.net_profit} /></span>
				</div>
			</div>
			<table class="table">
				<tbody>
					{#each plGroups as g (g.group)}
						{@const lines = pl.lines.filter((l) => l.group === g.group)}
						{#if lines.length}
							<tr class="group"><th colspan="2">{t(`lg.pl.${g.group}`)}</th></tr>
							{#each lines as l (l.code)}
								<tr class="link" onclick={() => drill(l.code)}><td><span class="code">{l.code}</span>{accountName(l)}</td><td class="num">{money(l.amount)}</td></tr>
							{/each}
							<tr class="sub"><td>{t('lg.total')} {t(`lg.pl.${g.group}`).toLowerCase()}</td><td class="num">{money(pl[g.total] as string)}</td></tr>
						{/if}
						{#if g.group === 'cost_of_sales'}<tr class="key"><td>{t('lg.pl.gross_profit')}</td><td class="num">{money(pl.gross_profit)}</td></tr>{/if}
						{#if g.group === 'other_income'}<tr class="key"><td>{t('lg.pl.profit_before_tax')}</td><td class="num">{money(pl.profit_before_tax)}</td></tr>{/if}
					{/each}
					<tr class="key total"><td>{t('lg.pl.net_profit')}</td><td class="num">{money(pl.net_profit)}</td></tr>
				</tbody>
			</table>
			<p class="small muted pad">{t('lg.pl.income_bases', { accrual: money(pl.income_accrual_basis), cash: money(pl.income_cash_basis) })}</p>
		{:else if bs}
			<div class="head">
				<div>
					<h2>{t('lg.view.bs')}</h2>
					<p class="small muted">{t('lg.as_of')} {date(bs.as_of)} · {t(`lg.basis.${bs.basis}`)}</p>
				</div>
				<span class="badge {balanced ? 'ok' : 'danger'}">{balanced ? t('lg.bs.balanced') : t('lg.bs.unbalanced')}</span>
			</div>
			<table class="table">
				<tbody>
					{#each [{ title: t('lg.bs.assets'), list: bs.assets, total: bs.total_assets }, { title: t('lg.bs.liabilities'), list: bs.liabilities, total: bs.total_liabilities }] as part (part.title)}
						<tr class="group"><th colspan="2">{part.title}</th></tr>
						{#each part.list as l (l.code)}
							<tr class="link" onclick={() => drill(l.code)}><td><span class="code">{l.code}</span>{accountName(l)}</td><td class="num">{money(l.amount)}</td></tr>
						{/each}
						<tr class="sub"><td>{t('lg.total')}</td><td class="num">{money(part.total)}</td></tr>
					{/each}
					<tr class="group"><th colspan="2">{t('lg.bs.equity')}</th></tr>
					{#each bs.equity as l (l.code)}
						<tr class="link" onclick={() => drill(l.code)}><td><span class="code">{l.code}</span>{accountName(l)}</td><td class="num">{money(l.amount)}</td></tr>
					{/each}
					<tr><td>{t('lg.bs.prior_years')}</td><td class="num">{money(bs.prior_years_earnings)}</td></tr>
					<tr><td>{t('lg.bs.current_year')} ({t('lg.bs.since', { date: date(bs.year_start) })})</td><td class="num">{money(bs.current_year_earnings)}</td></tr>
					<tr class="sub"><td>{t('lg.total')}</td><td class="num">{money(bs.total_equity)}</td></tr>
					<tr class="key total"><td>{t('lg.bs.liabilities_equity')}</td><td class="num">{money(String(Number(bs.total_liabilities) + Number(bs.total_equity)))}</td></tr>
				</tbody>
			</table>
		{:else if tb}
			<div class="head">
				<div>
					<h2>{t('lg.view.tb')}</h2>
					<p class="small muted">{t('lg.as_of')} {date(tb.as_of)} · {t(`lg.basis.${tb.basis}`)}</p>
				</div>
				<span class="badge {tb.total_debit === tb.total_credit ? 'ok' : 'danger'}">{tb.total_debit === tb.total_credit ? t('lg.bs.balanced') : t('lg.bs.unbalanced')}</span>
			</div>
			<div class="table-wrap">
				<table class="table">
					<thead><tr><th>{t('lg.account')}</th><th class="num">{t('lg.debit')}</th><th class="num">{t('lg.credit')}</th></tr></thead>
					<tbody>
						{#each tb.rows as r (r.code)}
							<tr class="link" onclick={() => drill(r.code)}>
								<td><span class="code">{r.code}</span>{accountName(r)}</td>
								<td class="num">{Number(r.debit) ? money(r.debit) : ''}</td>
								<td class="num">{Number(r.credit) ? money(r.credit) : ''}</td>
							</tr>
						{/each}
						<tr class="key total"><td>{t('lg.total')}</td><td class="num">{money(tb.total_debit)}</td><td class="num">{money(tb.total_credit)}</td></tr>
					</tbody>
				</table>
			</div>
		{:else if gl}
			<div class="head">
				<div>
					<h2><span class="code">{gl.account.code}</span>{accountName(gl.account)}</h2>
					<p class="small muted">{date(gl.from)} – {date(gl.to)}</p>
				</div>
				<div class="figure">
					<span class="small muted">{t('lg.closing')}</span>
					<span class="big"><Amount value={gl.closing} /></span>
				</div>
			</div>
			<div class="table-wrap">
				<table class="table">
					<thead>
						<tr><th>{t('lg.date')}</th><th>{t('lg.memo')}</th>{#if glFcy}<th class="num">{t('mny.gl_fcy')}</th>{/if}<th class="num">{t('lg.debit')}</th><th class="num">{t('lg.credit')}</th><th class="num">{t('lg.balance')}</th></tr>
					</thead>
					<tbody>
						<tr class="sub"><td></td><td>{t('lg.opening')}</td>{#if glFcy}<td></td>{/if}<td></td><td></td><td class="num">{money(gl.opening)}</td></tr>
						{#each gl.lines as l, i (i)}
							<tr>
								<td class="nowrap">{date(l.date)}</td>
								<td><span class="badge">{tc('lg.src', l.source)}</span> {l.reference} <span class="muted small">{l.memo}</span></td>
								{#if glFcy}<td class="num nowrap muted">{fcy(l)}</td>{/if}
								<td class="num">{Number(l.debit) ? money(l.debit) : ''}</td>
								<td class="num">{Number(l.credit) ? money(l.credit) : ''}</td>
								<td class="num">{money(l.balance)}</td>
							</tr>
						{:else}
							<tr><td colspan={glFcy ? 6 : 5} class="muted">{t('lg.no_postings')}</td></tr>
						{/each}
					</tbody>
				</table>
			</div>
		{:else if fx}
			<div class="head">
				<div>
					<h2>{t('lg.view.fx')}</h2>
					<p class="small muted">{date(fx.from)} – {date(fx.to)} · {t('mny.fx_gain_note')}</p>
				</div>
				<div class="figure">
					<span class="small muted">{t('mny.fx_total')}</span>
					<span class="big" class:neg={Number(fx.total) < 0}><Amount value={fx.total} /></span>
				</div>
			</div>
			<div class="table-wrap">
				<table class="table">
					<thead><tr><th>{t('lg.date')}</th><th>{t('lg.source')}</th><th class="num">{t('mny.gl_fcy')}</th><th class="num">{t('lg.amount')}</th></tr></thead>
					<tbody>
						{#each fx.currencies as c (c.currency)}
							<tr class="group"><th colspan="4">{c.currency} · {t('mny.fx_realised')} {money(c.realised)} · {t('mny.fx_unrealised')} {money(c.unrealised)}</th></tr>
							{#each c.items as i, n (n)}
								<tr>
									<td class="nowrap">{date(i.date)}</td>
									<td><span class="badge">{t(`mny.fx_kind.${i.kind}`)}</span> <span class="muted small">{i.reference}</span></td>
									<td class="num nowrap muted">{Number(i.amount) ? money(i.amount, c.currency) : ''}</td>
									<td class="num">{money(i.gain)}</td>
								</tr>
							{/each}
						{:else}
							<tr><td colspan="4" class="muted">{t('mny.fx_empty')}</td></tr>
						{/each}
					</tbody>
				</table>
			</div>
		{:else if !error}
			<div class="skeleton" style="height: 280px"></div>
		{/if}
	</section>
</div>

<style>
	.wrap {
		flex-wrap: wrap;
	}
	.filters {
		display: grid;
		gap: var(--s2);
		grid-template-columns: repeat(auto-fit, minmax(160px, 1fr));
		max-width: 860px;
	}
	.head {
		display: flex;
		flex-wrap: wrap;
		align-items: flex-end;
		justify-content: space-between;
		gap: var(--s2);
		padding: var(--s3) var(--s3) var(--s2);
	}
	.figure {
		display: flex;
		flex-direction: column;
		align-items: flex-end;
	}
	.big {
		font-size: clamp(1.6rem, 1.2rem + 1.4vw, 2.4rem);
	}
	.neg {
		color: var(--danger);
	}
	.code {
		display: inline-block;
		min-width: 3.4em;
		color: var(--muted);
		font-variant-numeric: tabular-nums;
		font-size: 0.86em;
	}
	.group th {
		padding-block-start: var(--s3);
		font-size: 0.86rem;
		color: var(--text);
		font-weight: 600;
	}
	.sub td {
		color: var(--muted);
		font-weight: 500;
	}
	.key td {
		font-weight: 600;
	}
	.total td {
		font-size: 1.05rem;
		border-block-start: 2px solid var(--border-strong);
	}
	.nowrap {
		white-space: nowrap;
	}
	.pad {
		padding: 0 var(--s3) var(--s3);
	}
	.dim {
		opacity: 0.6;
		transition: opacity 0.2s;
	}
</style>
