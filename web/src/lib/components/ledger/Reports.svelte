<script lang="ts">
	// Financial reports from the ledger: P&L, balance sheet, trial balance, general ledger (drill-down), exchange
	// differences, and aged receivables and payables tied to 1100 and 2000 with the documents behind each figure.
	import { untrack } from 'svelte';
	import { get, getBlob, downloadBlob } from '#lib/api.ts';
	import { errorText } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money, today } from '#lib/format.ts';
	import { accountName, toCsv, type Account, type BalanceSheet, type Basis, type FxReport, type GeneralLedger, type PlGroup, type ProfitAndLoss, type TrialBalance } from '#lib/ledger.ts';
	import Field from '#lib/components/Field.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import Amount from '#lib/components/Amount.svelte';
	import type { Aging } from '#lib/receivables.ts';
	import { dimensionsOf, type Dimension } from '#lib/dimensions.ts';
	import DimensionReport from '#lib/components/ledger/DimensionReport.svelte';

	let { cid, accounts, basis: defaultBasis }: { cid: string; accounts: Account[]; basis: Basis } = $props();

	type View = 'pl' | 'bs' | 'tb' | 'gl' | 'fx' | 'ar' | 'ap';
	let view = $state<View>('pl');
	const now = today();
	let from = $state(`${now.slice(0, 4)}-01-01`);
	let to = $state(now);
	let basis = $state<Basis>(untrack(() => defaultBasis));
	let account = $state('1010');
	let by = $state<'due' | 'date'>('due');
	let buckets = $state('30,60,90');
	// The ageing cell whose documents are listed (drill-down).
	let cell = $state<{ party_id: string | null; party: string; currency: string; bucket: number } | null>(null);
	// The report and the view it was loaded for, so a view switch never renders another view's data.
	let result = $state<{ view: View; value: ProfitAndLoss | BalanceSheet | TrialBalance | GeneralLedger | FxReport | Aging } | null>(null);
	const data = $derived(result?.view === view ? result.value : null);
	let error = $state('');
	let loading = $state(false);
	// Tracking dimensions (B115): the report of one value (or of the unassigned part), or a column per value.
	let dims = $state<Dimension[]>([]);
	$effect(() => {
		dimensionsOf(cid).then((d) => (dims = d));
	});
	let dimension = $state('');
	let dimValue = $state('columns');
	const dimView = $derived(!!dimension && (view === 'pl' || view === 'bs' || view === 'tb' || view === 'gl'));
	const columns = $derived(dimView && dimValue === 'columns' && view !== 'gl');
	const dimQuery = $derived(dimView && dimValue !== 'columns' ? `&dimension=${dimension}&value=${dimValue}` : '');

	const path = $derived(
		{
			pl: `profit-and-loss?from=${from}&to=${to}`,
			bs: `balance-sheet?as_of=${to}`,
			tb: `trial-balance?as_of=${to}`,
			gl: `general-ledger?account=${account}&from=${from}&to=${to}`,
			fx: `fx?from=${from}&to=${to}`,
			ar: `aged-receivables?as_of=${to}&by=${by}&buckets=${buckets.replace(/\s/g, '')}`,
			ap: `aged-payables?as_of=${to}&by=${by}&buckets=${buckets.replace(/\s/g, '')}`
		}[view] + `&basis=${basis}${dimQuery}`
	);

	$effect(() => {
		const p = path;
		const v = view;
		if (!columns) untrack(() => load(p, v));
	});

	async function load(p: string, v: View) {
		const dated = view === 'bs' || view === 'tb' || view === 'ar' || view === 'ap';
		if (!/^\d{4}-\d{2}-\d{2}$/.test(to) || (!dated && !/^\d{4}-\d{2}-\d{2}$/.test(from))) return;
		loading = true;
		error = '';
		try {
			const value = await get<ProfitAndLoss | BalanceSheet | TrialBalance | GeneralLedger | FxReport | Aging>(`/api/companies/${cid}/ledger/reports/${p}`);
			if (p === path) {
				result = { view: v, value }; // a slower, older request must not win
				cell = null;
			}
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
	const aging = $derived(view === 'ar' || view === 'ap' ? (data as Aging | null) : null);
	const labels = $derived(
		aging ? [t('rcv.bucket.current'), ...aging.buckets.map((b, i) => t('rcv.bucket.n', { from: (aging.buckets[i - 1] ?? 0) + 1, to: b })), t('rcv.bucket.over', { n: aging.buckets.at(-1) ?? 0 })] : []
	);
	// A row is a customer or supplier (by id; without one, by name in any case) and a currency, as the server groups them.
	const sameRow = (i: { party_id: string | null; party: string; currency: string }, r: { party_id: string | null; party: string; currency: string }) =>
		i.party_id === r.party_id && i.party.toLowerCase() === r.party.toLowerCase() && i.currency === r.currency;
	const drilled = $derived(aging && cell ? aging.items.filter((i) => sameRow(i, cell!) && i.bucket === cell!.bucket) : []);
	const docHref = (kind: string, id: string) => (view === 'ap' ? `/c/${cid}/expenses?open=${id}` : `/c/${cid}/invoices/${id}`);
	async function agingFile(format: 'pdf' | 'xlsx') {
		try {
			downloadBlob(await getBlob(`/api/companies/${cid}/ledger/reports/${path}&format=${format}`), `${view === 'ap' ? 'aged-payables' : 'aged-receivables'}-${to}.${format}`);
		} catch (e) {
			error = errorText(e);
		}
	}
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
		} else if (aging) {
			rows = [[t('rcv.party'), t('rcv.currency'), ...labels, t('lg.total'), t('rcv.total_aed')], ...aging.rows.map((r) => [r.party, r.currency, ...r.amounts, r.total, r.total_aed])];
			rows.push([t('rcv.total_aed'), 'AED', ...aging.totals, '', aging.total]);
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
			{#each ['pl', 'bs', 'tb', 'gl', 'fx', 'ar', 'ap'] as const as v (v)}
				<button role="tab" aria-selected={view === v} onclick={() => (view = v)}>{t(`lg.view.${v}`)}</button>
			{/each}
		</div>
		<div class="row">
			{#if aging}
				<button class="btn" onclick={() => agingFile('pdf')}><Icon name="download" size={18} />PDF</button>
				<button class="btn" onclick={() => agingFile('xlsx')}>XLSX</button>
			{/if}
			<button class="btn" onclick={exportCsv} disabled={!data || columns}><Icon name="download" size={18} />CSV</button>
		</div>
	</div>

	<div class="filters">
		{#if view === 'gl'}
			<Field id="lg-account" label={t('lg.account')} bind:value={account} options={accounts.map((a) => ({ value: a.code, label: `${a.code} · ${accountName(a)}` }))} />
		{/if}
		{#if view === 'pl' || view === 'gl' || view === 'fx'}<Field id="lg-from" label={t('lg.from')} type="date" bind:value={from} />{/if}
		<Field id="lg-to" label={view === 'pl' || view === 'gl' || view === 'fx' ? t('lg.to') : t('lg.as_of')} type="date" bind:value={to} />
		{#if view === 'ar' || view === 'ap'}
			<Field
				id="lg-by"
				label={t('rcv.age_by')}
				bind:value={by}
				options={[
					{ value: 'due', label: t('rcv.by_due') },
					{ value: 'date', label: t('rcv.by_date') }
				]}
			/>
			<Field id="lg-buckets" label={t('rcv.buckets')} bind:value={buckets} dir="ltr" inputmode="numeric" hint={t('rcv.buckets_hint')} />
		{:else}
		<Field
			id="lg-basis"
			label={t('lg.basis')}
			bind:value={basis}
			options={[
				{ value: 'accrual', label: t('lg.basis.accrual') },
				{ value: 'cash', label: t('lg.basis.cash') }
			]}
		/>
		{/if}
		{#if dims.length && (view === 'pl' || view === 'bs' || view === 'tb' || view === 'gl')}
			<Field id="lg-dim" label={t('dim.filter')} bind:value={dimension} options={[{ value: '', label: t('dim.all') }, ...dims.map((d) => ({ value: d.id, label: d.name }))]} />
			{#if dimension}
				<Field
					id="lg-dim-value"
					label={t('dim.value')}
					bind:value={dimValue}
					options={[
						{ value: 'columns', label: t(view === 'gl' ? 'dim.all' : 'dim.columns') },
						...(dims.find((d) => d.id === dimension)?.values ?? []).map((v) => ({ value: v.id, label: v.name })),
						{ value: 'none', label: t('dim.unassigned') }
					]}
				/>
			{/if}
		{/if}
	</div>

	{#if error}<div class="alert danger" role="alert">{error}</div>{/if}

	{#if columns}
		<DimensionReport {cid} report={view as 'pl' | 'tb' | 'bs'} {dimension} {from} {to} {basis} ondrill={drill} />
	{:else}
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
		{:else if aging}
			<div class="head">
				<div>
					<h2>{t(`lg.view.${view}`)}</h2>
					<p class="small muted">{t('lg.as_of')} {date(aging.as_of)} · {aging.by === 'date' ? t('rcv.by_date') : t('rcv.by_due')}</p>
				</div>
				<div class="figure">
					<span class="small muted">{t('rcv.total_aed')}</span>
					<span class="big"><Amount value={aging.total} /></span>
				</div>
			</div>
			<div class="table-wrap">
				<table class="table">
					<thead>
						<tr><th>{view === 'ap' ? t('rcv.supplier') : t('rcv.customer')}</th><th>{t('rcv.currency')}</th>{#each labels as l (l)}<th class="num">{l}</th>{/each}<th class="num">{t('lg.total')}</th><th class="num">{t('rcv.total_aed')}</th></tr>
					</thead>
					<tbody>
						{#each aging.rows as r (`${r.party_id ?? ''}|${r.party.toLowerCase()}|${r.currency}`)}
							<tr>
								<!-- The party's statement: the customer's tab, the supplier's page. -->
								<td>{#if r.party_id}<a href={view === 'ap' ? `/c/${cid}/suppliers/${r.party_id}` : `/c/${cid}/customers/${r.party_id}?tab=statement`}>{r.party}</a>{:else}{r.party}{/if}</td>
								<td class="muted">{r.currency}</td>
								{#each r.amounts as a, b (b)}
									<td class="num">
										{#if Number(a)}
											<button type="button" class="cellbtn" class:on={!!cell && sameRow(cell, r) && cell.bucket === b} onclick={() => (cell = { party_id: r.party_id, party: r.party, currency: r.currency, bucket: b })}>{money(a, r.currency)}</button>
										{/if}
									</td>
								{/each}
								<td class="num">{money(r.total, r.currency)}</td>
								<td class="num">{money(r.total_aed)}</td>
							</tr>
						{:else}
							<tr><td colspan={labels.length + 4} class="muted">{t('rcv.none_open')}</td></tr>
						{/each}
						<tr class="key total"><td colspan="2">{t('rcv.total_aed')}</td>{#each aging.totals as x, b (b)}<td class="num">{money(x)}</td>{/each}<td></td><td class="num">{money(aging.total)}</td></tr>
					</tbody>
				</table>
			</div>
			{#if cell}
				<div class="drill pad stack tight">
					<div class="row between">
						<h3>{cell.party} · {labels[cell.bucket]}</h3>
						<button type="button" class="btn ghost sm" onclick={() => (cell = null)}>{t('common.close')}</button>
					</div>
					<ul class="list">
						{#each drilled as i (i.doc_id)}
							<li class="list-item">
								<a class="grow" href={docHref(i.kind, i.doc_id)}>{tc('rcv.kind', i.kind)} <span class="mono">{i.number}</span></a>
								<span class="small muted">{date(i.date)}{#if i.due_date} · {t('rcv.due_on', { date: date(i.due_date) })}{/if}</span>
								<span class="num strong">{money(i.open, i.currency)}</span>
							</li>
						{/each}
					</ul>
				</div>
			{/if}
			<div class="pad recon">
				<span>{t('rcv.ledger', { code: aging.reconciliation.account })}: <strong class="num">{money(aging.reconciliation.ledger)}</strong></span>
				<span>{t('rcv.documents')}: <strong class="num">{money(aging.reconciliation.documents)}</strong></span>
				{#if aging.reconciliation.received_not_billed !== null}<span>{t('rcv.received_not_billed')}: <strong class="num">{money(aging.reconciliation.received_not_billed)}</strong></span>{/if}
				{#if Number(aging.reconciliation.revaluation)}<span>{t('rcv.revaluation')}: <strong class="num">{money(aging.reconciliation.revaluation)}</strong></span>{/if}
				<span class="badge {Number(aging.reconciliation.difference) ? 'warn' : 'ok'}">{Number(aging.reconciliation.difference) ? t('rcv.difference', { amount: money(aging.reconciliation.difference) }) : t('rcv.reconciled')}</span>
			</div>
		{:else if !error}
			<div class="skeleton" style="height: 280px"></div>
		{/if}
	</section>
	{/if}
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
	.cellbtn {
		border: 0;
		background: none;
		padding: 2px 4px;
		font: inherit;
		color: var(--accent);
		cursor: pointer;
		border-radius: var(--radius-sm);
	}
	.cellbtn.on,
	.cellbtn:hover {
		background: var(--accent-soft);
	}
	.drill {
		border-block-start: 1px solid var(--border);
		padding-block-start: var(--s2);
	}
	.drill h3 {
		margin: 0;
		font-size: 1rem;
	}
	.drill .list-item {
		gap: var(--s2);
	}
	.drill .mono {
		white-space: nowrap;
	}
	.recon {
		display: flex;
		flex-wrap: wrap;
		gap: var(--s1) var(--s3);
		align-items: center;
		padding-block-start: var(--s2);
		border-block-start: 1px solid var(--border);
	}
</style>
