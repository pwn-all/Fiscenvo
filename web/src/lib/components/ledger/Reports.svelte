<script lang="ts">
	// Financial reports from the ledger: profit or loss, the classified balance sheet, cash flows, changes in equity and
	// the trial balance as statements (by month, quarter or year, or beside earlier periods with the change; an amount
	// opens its general ledger), exchange differences, and aged receivables and payables tied to 1100 and 2000 with the
	// documents behind each figure. Statements and the general ledger download as PDF, XLSX or CSV.
	import { untrack } from 'svelte';
	import { equalDecimals } from '#lib/calc.ts';
	import { get, getBlob, downloadBlob } from '#lib/api.ts';
	import { errorText } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money, today } from '#lib/format.ts';
	import { accountName, toCsv, type Account, type Basis, type FxReport, type GeneralLedger, type Statement as Stmt, type StatementColumn, type StatementKind } from '#lib/ledger.ts';
	import Field from '#lib/components/Field.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import Amount from '#lib/components/Amount.svelte';
	import Statement from './Statement.svelte';
	import type { Aging } from '#lib/receivables.ts';
	import { dimensionsOf, type Dimension } from '#lib/dimensions.ts';
	import DimensionReport from '#lib/components/ledger/DimensionReport.svelte';

	// `yearStart`: of the financial year today is in, as the server has it.
	let { cid, accounts, basis: defaultBasis, yearStart }: { cid: string; accounts: Account[]; basis: Basis; yearStart: string } = $props();

	type View = 'pl' | 'bs' | 'cf' | 'eq' | 'tb' | 'gl' | 'fx' | 'ar' | 'ap';
	const VIEWS: View[] = ['pl', 'bs', 'cf', 'eq', 'tb', 'gl', 'fx', 'ar', 'ap'];
	const KINDS: Partial<Record<View, StatementKind>> = { pl: 'profit_and_loss', bs: 'balance_sheet', cf: 'cash_flow', eq: 'changes_in_equity', tb: 'trial_balance' };
	// Columns: one period, by month, quarter or year, or beside the earlier periods (B113).
	type Mode = 'one' | 'month' | 'quarter' | 'year' | 'previous_period' | 'previous_year';
	const MODES: Mode[] = ['one', 'month', 'quarter', 'year', 'previous_period', 'previous_year'];
	let view = $state<View>('pl');
	const now = today();
	let from = $state(untrack(() => yearStart));
	let to = $state(now);
	let glFrom = $state(untrack(() => yearStart)); // empty: from the start of `glTo`'s financial year, which the answer names
	let glTo = $state(now);
	let basis = $state<Basis>(untrack(() => defaultBasis));
	let mode = $state<Mode>('one');
	let count = $state('1');
	let account = $state('1010');
	let by = $state<'due' | 'date'>('due');
	let buckets = $state('30,60,90');
	// The ageing cell whose documents are listed (drill-down).
	let cell = $state<{ party_id: string | null; party: string; currency: string; bucket: number } | null>(null);
	// The report and the view it was loaded for, so a view switch never renders another view's data.
	let result = $state<{ view: View; value: Stmt | GeneralLedger | FxReport | Aging } | null>(null);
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

	const kind = $derived(KINDS[view]);
	// A trial balance and the changes in equity cover one period; a balance sheet needs a start only for columns.
	const shaped = $derived(view === 'pl' || view === 'bs' || view === 'cf');
	const shape = $derived(!shaped || mode === 'one' ? '' : mode.startsWith('previous') ? `&compare=${mode}&count=${count}` : `&columns=${mode}`);
	const ranged = $derived(view === 'pl' || view === 'cf' || view === 'eq' || view === 'gl' || view === 'fx' || (view === 'bs' && shape !== '' && mode !== 'previous_year'));
	const path = $derived(
		(kind
			? `statement?kind=${kind}${ranged ? `&from=${from}` : ''}&to=${to}${shape}`
			: {
					gl: `general-ledger?account=${account}${glFrom ? `&from=${glFrom}` : ''}&to=${glTo}`,
					fx: `fx?from=${from}&to=${to}`,
					ar: `aged-receivables?as_of=${to}&by=${by}&buckets=${buckets.replace(/\s/g, '')}`,
					ap: `aged-payables?as_of=${to}&by=${by}&buckets=${buckets.replace(/\s/g, '')}`
				}[view as 'gl' | 'fx' | 'ar' | 'ap']) + `&basis=${basis}${dimQuery}`
	);

	let shown = ''; // the address of the ledger just shown, once its start is filled in: not asked again
	$effect(() => {
		const p = path;
		const v = view;
		const known = p === shown;
		shown = '';
		if (!columns && !known) untrack(() => load(p, v));
	});

	let seq = 0;
	async function load(p: string, v: View) {
		const n = ++seq;
		const day = /^\d{4}-\d{2}-\d{2}$/;
		const [f, end] = v === 'gl' ? [glFrom, glTo] : [from, to];
		if (!day.test(end) || ((ranged || (v === 'gl' && f)) && !day.test(f)) || (mode.startsWith('previous') && shaped && !/^\d{1,2}$/.test(count))) {
			loading = false;
			return;
		}
		loading = true;
		error = '';
		try {
			const value = await get<Stmt | GeneralLedger | FxReport | Aging>(`/api/companies/${cid}/ledger/reports/${p}`);
			if (n === seq) {
				result = { view: v, value }; // a slower, older request must not win, even one for the same report
				cell = null;
				if (v === 'gl' && !f) {
					glFrom = (value as GeneralLedger).from;
					shown = path;
				}
			}
		} catch (e) {
			if (n === seq) error = errorText(e);
		} finally {
			if (n === seq) loading = false;
		}
	}

	// An account's amount in a statement: its general ledger for that column's dates (a balance from the year's start).
	function drill(code: string, c: StatementColumn, value = dimValue) {
		dimValue = value;
		account = code;
		glTo = c.to ?? to;
		glFrom = c.from ?? '';
		view = 'gl';
	}
	function show(v: View) {
		if (v === 'gl' && view !== 'gl') [glFrom, glTo] = [from, to];
		view = v;
	}

	const stmt = $derived(kind ? (data as Stmt | null) : null);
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
	// The general ledger shows amounts in another currency beside AED when the account has any (FTA Audit File
	// guide, Appendix 1).
	const glFcy = $derived(!!gl?.lines.some((l) => l.fcy));
	const fcy = (l: GeneralLedger['lines'][number]) => (l.fcy ? money(l.fcy.amount, l.fcy.currency) : '');
	// The figure a statement leads with, and whether it balances in every column.
	const amountOf = (key: string, kindOf = 'total') => stmt?.rows.find((r) => r.key === key && r.kind === kindOf)?.amounts ?? [];
	// The figure of the whole range: its total column when there is one, else the first (the current period).
	const lead = $derived.by(() => {
		if (!stmt) return null;
		const at = Math.max(0, stmt.columns.findIndex((c) => c.key === 'total'));
		const row = { profit_and_loss: amountOf('net_profit'), cash_flow: amountOf('net_change'), changes_in_equity: amountOf('closing'), balance_sheet: [], trial_balance: [] }[stmt.kind];
		return row[at] ?? null;
	});
	const periods = $derived(stmt ? stmt.columns.filter((c) => c.key === 'period').length : 0);
	const balanced = $derived.by(() => {
		if (stmt?.kind === 'balance_sheet') {
			const [a, b] = [amountOf('total_assets'), amountOf('total_equity_and_liabilities')];
			return periods > 0 && a.length >= periods && a.slice(0, periods).every((x, i) => equalDecimals(x, b[i]));
		}
		if (stmt?.kind === 'trial_balance') {
			const total = amountOf('total');
			return equalDecimals(total[0], total[1]);
		}
		return null;
	});

	async function file(format: 'pdf' | 'xlsx' | 'csv') {
		try {
			const name = kind ? `${kind.replaceAll('_', '-')}-${to}` : view === 'gl' ? `general-ledger-${account}-${glTo}` : `${view === 'ap' ? 'aged-payables' : 'aged-receivables'}-${to}`;
			downloadBlob(await getBlob(`/api/companies/${cid}/ledger/reports/${path}&format=${format}`), `${name}.${format}`);
		} catch (e) {
			error = errorText(e);
		}
	}

	// Exchange differences and the ageing as CSV here; statements and the general ledger come from the server.
	function exportCsv() {
		if (!data) return;
		let rows: (string | number)[][] = [];
		if (aging) {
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
		<div class="tabs views" role="tablist">
			{#each VIEWS as v (v)}
				<button role="tab" aria-selected={view === v} onclick={() => show(v)}>{t(`lg.view.${v}`)}</button>
			{/each}
		</div>
		<div class="row">
			{#if kind || view === 'gl' || aging}
				<!-- A column per dimension value has no download: the statement files are of the whole company. -->
				<button class="btn" onclick={() => file('pdf')} disabled={!data || columns}><Icon name="download" size={18} />PDF</button>
				<button class="btn" onclick={() => file('xlsx')} disabled={!data || columns}>XLSX</button>
			{/if}
			<button class="btn" onclick={() => (kind || view === 'gl' ? file('csv') : exportCsv())} disabled={!data || columns}><Icon name="download" size={18} />CSV</button>
		</div>
	</div>

	<div class="filters">
		{#if view === 'gl'}
			<Field id="lg-account" label={t('lg.account')} bind:value={account} options={accounts.map((a) => ({ value: a.code, label: `${a.code} · ${accountName(a)}` }))} />
			<Field id="lg-from" label={t('lg.from')} type="date" bind:value={glFrom} />
			<Field id="lg-to" label={t('lg.to')} type="date" bind:value={glTo} />
		{:else}
			{#if ranged}<Field id="lg-from" label={t('lg.from')} type="date" bind:value={from} />{/if}
			<Field id="lg-to" label={ranged ? t('lg.to') : t('lg.as_of')} type="date" bind:value={to} />
		{/if}
		{#if shaped}
			<Field id="lg-mode" label={t('st.columns')} bind:value={mode} options={MODES.map((m) => ({ value: m, label: tc('st.mode', m) }))} />
			{#if mode === 'previous_period' || mode === 'previous_year'}
				<Field id="lg-count" label={t('st.count')} bind:value={count} options={Array.from({ length: 12 }, (_, i) => ({ value: String(i + 1), label: String(i + 1) }))} />
			{/if}
		{/if}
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
			<Field id="lg-dim" label={t('dim.filter')} bind:value={dimension} oninput={() => (dimValue = 'columns')} options={[{ value: '', label: t('dim.all') }, ...dims.map((d) => ({ value: d.id, label: d.name }))]} />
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
		<DimensionReport {cid} report={view as 'pl' | 'tb' | 'bs'} {dimension} {from} {to} {basis} ondrill={(code, value) => drill(code, { key: 'period', from: view === 'pl' ? from : null, to }, value)} />
	{:else}
	<section class="card flush" class:dim={loading} aria-busy={loading}>
		{#if stmt}
			<div class="head">
				<div>
					<h2>{t(`lg.view.${view}`)}</h2>
					<p class="small muted">
						{[
							stmt.kind === 'balance_sheet' || stmt.kind === 'trial_balance' ? `${t('lg.as_of')} ${date(to)}` : `${date(from)} – ${date(to)}`,
							t(`lg.basis.${stmt.basis}`),
							...(stmt.kind === 'profit_and_loss' ? [tc('st.layout', stmt.layout)] : [])
						].join(' · ')}
					</p>
				</div>
				{#if balanced !== null}
					<span class="badge {balanced ? 'ok' : 'danger'}">{balanced ? t('lg.bs.balanced') : t('lg.bs.unbalanced')}</span>
				{:else if lead !== null}
					<div class="figure">
						<span class="small muted">{tc('st.lead', stmt.kind)}</span>
						<span class="big" class:neg={Number(lead) < 0}><Amount value={lead} /></span>
					</div>
				{/if}
			</div>
			<Statement s={stmt} ondrill={drill} />
			{#if stmt.income}<p class="small muted pad">{t('lg.pl.income_bases', { accrual: money(stmt.income.accrual), cash: money(stmt.income.cash) })}</p>{/if}
			{#if stmt.kind === 'cash_flow'}<p class="small muted pad">{t('st.cf_note')}</p>{/if}
			{#if stmt.kind === 'balance_sheet' || stmt.kind === 'profit_and_loss'}<p class="small muted pad">{t('st.classify_note')}</p>{/if}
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
								<span class="small muted">{date(i.date)}{#if i.due_date}{' · '}{t('rcv.due_on', { date: date(i.due_date) })}{/if}</span>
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
			{#if aging.reconciliation.unbilled.length}
				<details class="pad">
					<summary>{t('rcv.unbilled', { n: aging.reconciliation.unbilled.length })}</summary>
					<ul class="list">
						{#each aging.reconciliation.unbilled as u, i (i)}
							<li class="list-item">
								<span class="grow stack tight">
									<span>{u.description}</span>
									<span class="small muted">{[u.party, u.reference, date(u.date), t('rcv.unbilled_days', { n: u.days })].filter(Boolean).join(' · ')}</span>
								</span>
								<span class="num strong">{money(u.aed)}</span>
							</li>
						{/each}
					</ul>
				</details>
			{/if}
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
		max-width: 1080px;
	}
	/* Nine views: on a wide screen every one shows, on two rows when they must. */
	@media (min-width: 900px) {
		.views {
			flex-wrap: wrap;
			border-radius: 26px;
		}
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
