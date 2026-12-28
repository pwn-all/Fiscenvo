<script lang="ts">
	// Budgets: planned P&L by account and month, against the actual figures from the books (docs/BUDGETS.md).
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { get, post, put, del, downloadBlob } from '#lib/api.ts';
	import { changedMeanwhile, present } from '#lib/changed.ts';
	import { canWrite, errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money, monthLabel, today } from '#lib/format.ts';
	import { decimalInput, spreadAnnual, sumAmounts } from '#lib/calc.ts';
	import { accountName, toCsv, type Account, type Basis, type PlGroup } from '#lib/ledger.ts';
	import type { Budget, BudgetReport, BudgetTotalKey, BudgetView, Variance } from '#lib/reporting.ts';
	import type { TaxSettings } from '#lib/types.ts';
	import Field from '#lib/components/Field.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import Amount from '#lib/components/Amount.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import { dimensionsOf, type Dimension } from '#lib/dimensions.ts';

	let { cid, accounts, basis: defaultBasis }: { cid: string; accounts: Account[]; basis: Basis } = $props();

	let budgets = $state<Budget[] | null>(null);
	let selected = $state(page.url.searchParams.get('budget') ?? '');
	let view = $state<BudgetView>('ytd');
	let month = $state('');
	let basis = $state<Basis>(untrack(() => defaultBasis));
	let report = $state<BudgetReport | null>(null);
	let error = $state('');
	let yearEnd = $state(12);

	const budget = $derived(budgets?.find((b) => b.id === selected) ?? null);
	const plAccounts = $derived(accounts.filter((a) => a.type === 'income' || a.type === 'expense'));

	/** YYYY-MM of month `i` of a year starting on `start`. */
	function ym(start: string, i: number): string {
		const m = Number(start.slice(5, 7)) - 1 + i;
		return `${Number(start.slice(0, 4)) + Math.floor(m / 12)}-${String((m % 12) + 1).padStart(2, '0')}`;
	}
	const monthName = (start: string, i: number) => `${monthLabel(ym(start, i))} ${ym(start, i).slice(0, 4)}`;
	function yearStart(d: string, end: number): string {
		const first = (end % 12) + 1;
		const y = Number(d.slice(0, 4)) - (Number(d.slice(5, 7)) >= first ? 0 : 1);
		return `${y}-${String(first).padStart(2, '0')}-01`;
	}

	async function loadList() {
		try {
			const [list, tax] = await Promise.all([get<Budget[]>(`/api/companies/${cid}/budgets`), get<TaxSettings>(`/api/companies/${cid}/tax-settings`).catch(() => null)]);
			if (tax) yearEnd = tax.ct_year_end_month;
			budgets = list;
			if (!list.some((b) => b.id === selected)) {
				const current = yearStart(today(), yearEnd);
				selected = (list.find((b) => b.is_default && b.start === current) ?? list.find((b) => b.is_default) ?? list[0])?.id ?? '';
			}
		} catch (e) {
			error = errorText(e);
		}
	}
	$effect(() => {
		cid;
		untrack(loadList);
	});

	const reportPath = $derived(selected ? `/api/companies/${cid}/budgets/${selected}/report?view=${view}&basis=${basis}${month ? `&month=${month}` : ''}` : '');
	$effect(() => {
		const p = reportPath;
		if (p) untrack(() => loadReport(p));
	});
	async function loadReport(p: string) {
		try {
			const r = await get<BudgetReport>(p);
			if (p !== reportPath) return;
			report = r;
			if (!month) month = String(r.month);
		} catch (e) {
			error = errorText(e);
		}
	}

	// --- New budget --------------------------------------------------------------------------
	let creating = $state(false);
	let draft = $state({ name: '', start: '', mode: 'actuals' as 'actuals' | 'empty', percent: '0', is_default: true, value_id: '' });
	// A budget of one tracking dimension value (B115): its actuals are that value's share of the books.
	let dims = $state<Dimension[]>([]);
	$effect(() => {
		dimensionsOf(cid).then((d) => (dims = d));
	});
	const valueChoices = $derived(dims.flatMap((d) => d.values.filter((v) => !v.archived).map((v) => ({ value: v.id, label: `${d.name} · ${v.name}` }))));
	const valueName = (id: string | null | undefined) => dims.flatMap((d) => d.values.map((v) => ({ id: v.id, label: `${d.name} · ${v.name}` }))).find((v) => v.id === id)?.label;
	let createErrs = $state<Record<string, string>>({});
	function openCreate() {
		const start = yearStart(today(), yearEnd);
		draft = { name: `${t('lg.tab.budgets')} ${start.slice(0, 4)}`, start, mode: 'actuals', percent: '0', is_default: true, value_id: '' };
		createErrs = {};
		creating = true;
	}
	const yearChoices = $derived.by(() => {
		const current = yearStart(today(), yearEnd);
		return [-1, 0, 1].map((n) => {
			const start = `${Number(current.slice(0, 4)) + n}${current.slice(4)}`;
			return { value: start, label: date(start) };
		});
	});
	let busy = $state(false);
	async function create(e: SubmitEvent) {
		e.preventDefault();
		createErrs = {};
		if (busy) return;
		busy = true;
		try {
			const b = await post<Budget>(`/api/companies/${cid}/budgets`, {
				name: draft.name,
				start: draft.start,
				is_default: draft.is_default,
				from_actuals_percent: draft.mode === 'actuals' ? draft.percent || '0' : undefined,
				value_id: draft.value_id || undefined
			});
			creating = false;
			month = '';
			selected = b.id;
			await loadList();
			toast(t('bud.saved'));
			if (draft.mode === 'empty') openEditor();
		} catch (err) {
			createErrs = fieldErrors(err);
			toastError(err);
		} finally {
			busy = false;
		}
	}

	// --- Editor -----------------------------------------------------------------------------
	let editing = $state(false);
	let lines = $state<Record<string, string[]>>({});
	let name = $state('');
	let version: string | undefined;
	let editErrs = $state<Record<string, string>>({});
	let adding = $state('');
	let focus = $state<{ code: string; i: number } | null>(null);
	const codes = $derived(Object.keys(lines).sort());
	const addable = $derived(plAccounts.filter((a) => !(a.code in lines)));

	function openEditor() {
		if (!budget) return;
		lines = Object.fromEntries(Object.entries(budget.lines).map(([k, v]) => [k, v.map(String)]));
		name = budget.name;
		version = budget.updated_at;
		editErrs = {};
		adding = addable[0]?.code ?? '';
		editing = true;
	}
	function addAccount() {
		if (!adding) return;
		lines[adding] = Array(12).fill('0');
		adding = addable.find((a) => a.code !== adding)?.code ?? '';
	}
	function fillRight() {
		if (!focus || !lines[focus.code]) return;
		const v = lines[focus.code][focus.i];
		for (let i = focus.i + 1; i < 12; i++) lines[focus.code][i] = v;
	}
	function spread(code: string, input: HTMLInputElement) {
		const amounts = spreadAnnual(input.value);
		if (amounts) lines[code] = amounts;
		else toast(t('v.invalid_decimal'), 'err');
		input.value = sumAmounts(lines[code]);
	}
	async function saveEditor() {
		if (!budget) return;
		editErrs = {};
		if (busy) return;
		busy = true;
		try {
			const months = Object.fromEntries(Object.entries(lines).map(([code, values]) => [code, values.map(decimalInput)]));
			await put(`/api/companies/${cid}/budgets/${budget.id}`, { name, start: budget.start, is_default: budget.is_default, lines: months, value_id: budget.value_id, updated_at: version });
			editing = false;
			toast(t('bud.saved'));
			await loadList();
			report = null;
			await loadReport(reportPath);
		} catch (err) {
			const { id } = budget;
			if (await changedMeanwhile(err, async () => (await loadList(), present(budgets, id), openEditor()))) return;
			editErrs = fieldErrors(err);
			toastError(err);
		} finally {
			busy = false;
		}
	}

	async function makeDefault() {
		if (!budget) return;
		try {
			await put(`/api/companies/${cid}/budgets/${budget.id}`, { name: budget.name, start: budget.start, is_default: true, lines: budget.lines, value_id: budget.value_id, updated_at: budget.updated_at });
			await loadList();
		} catch (err) {
			if (await changedMeanwhile(err, loadList)) return;
			toastError(err);
		}
	}
	async function remove() {
		if (!budget || !(await ask({ title: t('bud.delete_confirm'), body: budget.name, confirm: t('common.delete'), danger: true }))) return;
		try {
			await del(`/api/companies/${cid}/budgets/${budget.id}`);
			toast(t('bud.deleted'));
			selected = '';
			report = null;
			await loadList();
		} catch (err) {
			toastError(err);
		}
	}

	// --- Report -----------------------------------------------------------------------------
	const groups: { group: PlGroup; key: BudgetTotalKey }[] = [
		{ group: 'revenue', key: 'revenue' },
		{ group: 'cost_of_sales', key: 'cost_of_sales' },
		{ group: 'operating_expenses', key: 'operating_expenses' },
		{ group: 'other_income', key: 'other_income' },
		{ group: 'tax', key: 'tax' }
	];
	const tiles: { key: BudgetTotalKey; income: boolean }[] = [
		{ key: 'revenue', income: true },
		{ key: 'operating_expenses', income: false },
		{ key: 'net_profit', income: true }
	];
	const pct = (v: Variance) => (Number(v.budget) ? Math.round((Number(v.actual) / Number(v.budget)) * 100) : null);
	const signed = (v: string) => (Number(v) > 0 ? '+' : '') + money(v);

	// Net profit by month: actual bars with the budget as a tick, on one zero baseline (percentages of the plot).
	const chart = $derived.by(() => {
		if (!report) return null;
		const values = report.monthly.flatMap((m) => [Number(m.net_profit.actual), Number(m.net_profit.budget)]);
		const max = Math.max(1, ...values.map(Math.abs));
		const zero = values.some((v) => v < 0) ? 50 : 0;
		return { zero, at: (v: number) => zero + (v / max) * (100 - zero) * (zero ? 0.98 : 0.96) };
	});

	function exportCsv() {
		if (!report) return;
		const rows: (string | number)[][] = [[t('lg.code'), t('bud.account'), t('bud.budget'), t('bud.actual'), t('bud.variance'), '%']];
		for (const l of report.lines) rows.push([l.code, accountName(l), l.budget, l.actual, l.variance, l.variance_pct ?? '']);
		const n = report.totals.net_profit;
		rows.push([], ['', t('bud.t.net_profit'), n.budget, n.actual, n.variance, n.variance_pct ?? '']);
		downloadBlob(toCsv(rows), `budget-${report.budget.name}-${report.from}-${report.to}.csv`);
	}
</script>

<div class="stack">
	{#if error}<div class="alert danger" role="alert">{error}</div>{/if}
	{#if !budgets}
		<div class="skeleton" style="height: 280px"></div>
	{:else if !budgets.length}
		<section class="card empty stack">
			<Icon name="chart" size={32} />
			<h2>{t('bud.none_title')}</h2>
			<p class="muted">{t('bud.none_body')}</p>
			{#if canWrite()}<div><button class="btn primary" onclick={openCreate}><Icon name="plus" size={18} />{t('bud.new')}</button></div>{/if}
		</section>
	{:else}
		<div class="row between wrap">
			<div class="row wrap">
				<Field id="bud-select" label={t('lg.tab.budgets')} bind:value={selected} oninput={() => (month = '')} options={budgets.map((b) => ({ value: b.id, label: `${b.name} · ${date(b.start)}${b.value_id ? ` · ${valueName(b.value_id) ?? ''}` : ''}${b.is_default ? ` · ${t('bud.default')}` : ''}` }))} />
			</div>
			<div class="row wrap">
				{#if canWrite() && budget}
					<button class="btn" onclick={openEditor}><Icon name="edit" size={18} />{t('bud.edit')}</button>
					{#if !budget.is_default}<button class="btn ghost" onclick={makeDefault}>{t('bud.set_default')}</button>{/if}
					<button class="btn ghost icon" aria-label={t('common.delete')} onclick={remove}><Icon name="trash" size={18} /></button>
					<button class="btn primary" onclick={openCreate}><Icon name="plus" size={18} />{t('bud.new')}</button>
				{/if}
				<button class="btn" onclick={exportCsv} disabled={!report}><Icon name="download" size={18} />CSV</button>
			</div>
		</div>

		{#if budget}
			<div class="filters">
				<Field id="bud-view" label={t('bud.view')} bind:value={view} options={(['month', 'quarter', 'ytd', 'year'] as const).map((v) => ({ value: v, label: t(`bud.view.${v}`) }))} />
				{#if view !== 'year'}
					<Field id="bud-month" label={t('bud.month')} bind:value={month} options={Array.from({ length: 12 }, (_, i) => ({ value: String(i + 1), label: monthName(budget.start, i) }))} />
				{/if}
				<Field
					id="bud-basis"
					label={t('lg.basis')}
					bind:value={basis}
					options={[
						{ value: 'accrual', label: t('lg.basis.accrual') },
						{ value: 'cash', label: t('lg.basis.cash') }
					]}
				/>
			</div>
		{/if}

		{#if report && report.budget.id === selected}
			<div class="tiles">
				{#each tiles as tile (tile.key)}
					{@const v = report.totals[tile.key]}
					{@const p = pct(v)}
					<section class="card tile">
						<span class="small muted">{t(`bud.t.${tile.key}`)}</span>
						<span class="big"><Amount value={v.actual} /></span>
						<div class="meter" role="img" aria-label={p === null ? t('bud.no_budget_amount') : t('bud.of_budget', { pct: p })}>
							<span class:cost={!tile.income} class:over={v.adverse} style="inline-size: {Math.min(100, Math.max(0, p ?? 0))}%"></span>
						</div>
						<span class="small">
							{p === null ? t('bud.no_budget_amount') : t('bud.of_budget', { pct: p })} · {t('bud.budget')} {money(v.budget)}
							{#if v.adverse}<span class="badge warn">{t('bud.adverse')}</span>{/if}
						</span>
					</section>
				{/each}
			</div>

			<section class="card flush">
				<div class="head">
					<div>
						<h2>{report.budget.name}</h2>
						<p class="small muted">{date(report.from)} – {date(report.to)} · {t('bud.basis_note', { basis: t(`lg.basis.${report.basis}`) })}</p>
					</div>
				</div>
				<div class="table-wrap">
					<table class="table">
						<thead><tr><th>{t('bud.account')}</th><th class="num">{t('bud.budget')}</th><th class="num">{t('bud.actual')}</th><th class="num">{t('bud.variance')}</th><th class="num">%</th></tr></thead>
						<tbody>
							{#if !report.lines.length}<tr><td colspan="5" class="muted">{t('bud.no_rows')}</td></tr>{/if}
							{#each groups as g (g.group)}
								{@const rows = report.lines.filter((l) => l.group === g.group)}
								{#if rows.length}
									<tr class="group"><th colspan="5">{t(`lg.pl.${g.group}`)}</th></tr>
									{#each rows as l (l.code)}
										<tr>
											<td><span class="code">{l.code}</span>{accountName(l)}</td>
											<td class="num">{money(l.budget)}</td>
											<td class="num">{money(l.actual)}</td>
											<td class="num" class:adverse={l.adverse}>{signed(l.variance)}</td>
											<td class="num" class:adverse={l.adverse}>{l.variance_pct === null ? '–' : `${l.variance_pct}%`}</td>
										</tr>
									{/each}
									{@render total(g.key, 'sub')}
								{/if}
								{#if g.group === 'cost_of_sales'}{@render total('gross_profit', 'key')}{/if}
								{#if g.group === 'other_income'}{@render total('profit_before_tax', 'key')}{/if}
							{/each}
							{@render total('net_profit', 'key total')}
						</tbody>
					</table>
				</div>
			</section>

			{#if chart}
				<section class="card stack">
					<div class="row between wrap">
						<h2>{t('bud.by_month')}</h2>
						<div class="legend small">
							<span><i class="sw sw-bar"></i>{t('bud.actual')}</span>
							<span><i class="sw sw-tick"></i>{t('bud.budget')}</span>
						</div>
					</div>
					<div class="bars" role="img" aria-label={t('bud.by_month')}>
						{#each report.monthly as m, i (m.month)}
							{@const a = chart.at(Number(m.net_profit.actual))}
							<div class="col" title="{monthName(report.budget.start, i)}: {t('bud.actual')} {money(m.net_profit.actual)} · {t('bud.budget')} {money(m.net_profit.budget)}">
								<div class="plot">
									<span class="zero" style="inset-block-end: {chart.zero}%"></span>
									<span class="bar" class:neg={a < chart.zero} style="inset-block-end: {Math.min(a, chart.zero)}%; block-size: max(2px, {Math.abs(a - chart.zero)}%)"></span>
									<span class="tick" style="inset-block-end: {chart.at(Number(m.net_profit.budget))}%"></span>
								</div>
								<span class="lbl">{monthLabel(m.month)}</span>
							</div>
						{/each}
					</div>
				</section>
			{/if}
		{:else if !error}
			<div class="skeleton" style="height: 280px"></div>
		{/if}
	{/if}
</div>

{#snippet total(key: BudgetTotalKey, cls: string)}
	{@const v = report!.totals[key]}
	<tr class={cls}>
		<td>{cls === 'sub' ? `${t('lg.total')} ${tc('lg.pl', key).toLowerCase()}` : t(`bud.t.${key}`)}</td>
		<td class="num">{money(v.budget)}</td>
		<td class="num">{money(v.actual)}</td>
		<td class="num" class:adverse={v.adverse}>{signed(v.variance)}</td>
		<td class="num" class:adverse={v.adverse}>{v.variance_pct === null ? '–' : `${v.variance_pct}%`}</td>
	</tr>
{/snippet}

<Modal bind:open={creating} title={t('bud.new')}>
	<form class="stack" onsubmit={create} novalidate>
		<Field id="bud-name" label={t('bud.name')} bind:value={draft.name} error={createErrs.name} />
		<Field id="bud-start" label={t('bud.year')} bind:value={draft.start} options={yearChoices} error={createErrs.start} />
		{#if valueChoices.length}
			<Field id="bud-value" label={t('dim.budget_for')} bind:value={draft.value_id} options={[{ value: '', label: t('dim.all') }, ...valueChoices]} error={createErrs.value_id} />
		{/if}
		<Field
			id="bud-mode"
			label={t('bud.start_from')}
			bind:value={draft.mode}
			options={[
				{ value: 'actuals', label: t('bud.from_actuals') },
				{ value: 'empty', label: t('bud.from_empty') }
			]}
		/>
		{#if draft.mode === 'actuals'}
			<Field id="bud-percent" label={t('bud.percent')} hint={t('bud.percent_hint')} bind:value={draft.percent} inputmode="decimal" dir="ltr" error={createErrs.from_actuals_percent} />
		{/if}
		<label class="check"><input type="checkbox" bind:checked={draft.is_default} /><span>{t('bud.make_default')}</span></label>
		<div class="row end">
			<button type="button" class="btn ghost" onclick={() => (creating = false)}>{t('common.cancel')}</button>
			<button class="btn primary" type="submit" disabled={busy}>{t('common.create')}</button>
		</div>
	</form>
</Modal>

<Modal bind:open={editing} title={t('bud.edit_title')} wide>
	{#if budget}
		<div class="stack">
			<Field id="bud-edit-name" label={t('bud.name')} bind:value={name} error={editErrs.name} />
			<div class="row wrap">
				<button type="button" class="btn sm" disabled={!focus} onclick={fillRight}><Icon name="arrow" size={16} />{t('bud.fill_right')}</button>
				<span class="small muted">{t('bud.spread')}</span>
			</div>
			<div class="table-wrap grid-wrap">
				<table class="table sheet">
					<thead>
						<tr>
							<th class="acct">{t('bud.account')}</th>
							{#each Array(12) as _, i (i)}<th class="num" title={monthName(budget.start, i)}>{monthLabel(ym(budget.start, i))}</th>{/each}
							<th class="num">{t('bud.year_total')}</th>
							<th></th>
						</tr>
					</thead>
					<tbody>
						{#each codes as code (code)}
							{@const a = plAccounts.find((x) => x.code === code)}
							<tr>
								<th scope="row" class="acct"><span class="code">{code}</span>{a ? accountName(a) : code}{#if editErrs[`lines.${code}`]}<span class="err">{tc('v', editErrs[`lines.${code}`])}</span>{/if}</th>
								{#each lines[code] as _, i (i)}
									<td><input class="cell" aria-label="{a ? accountName(a) : code} {monthName(budget.start, i)}" inputmode="decimal" dir="ltr" bind:value={lines[code][i]} aria-invalid={!!editErrs[`lines.${code}.${i}`]} onfocus={() => (focus = { code, i })} /></td>
								{/each}
								<td><input class="cell total-cell" aria-label="{t('bud.spread_prompt', { account: a ? accountName(a) : code })}" inputmode="decimal" dir="ltr" value={sumAmounts(lines[code])} onchange={(e) => spread(code, e.currentTarget)} /></td>
								<td><button type="button" class="btn ghost icon sm" aria-label={t('bud.remove_account')} onclick={() => delete lines[code]}><Icon name="x" size={16} /></button></td>
							</tr>
						{:else}
							<tr><td colspan="15" class="muted">{t('bud.no_lines')}</td></tr>
						{/each}
					</tbody>
				</table>
			</div>
			{#if addable.length}
				<div class="row wrap add">
					<Field id="bud-add" label={t('bud.add_account')} bind:value={adding} options={addable.map((a) => ({ value: a.code, label: `${a.code} · ${accountName(a)}` }))} />
					<button type="button" class="btn" onclick={addAccount}><Icon name="plus" size={16} />{t('bud.add_account')}</button>
				</div>
			{/if}
			<div class="row end">
				<button type="button" class="btn ghost" onclick={() => (editing = false)}>{t('common.cancel')}</button>
				<button type="button" class="btn primary" disabled={busy} onclick={saveEditor}>{t('common.save')}</button>
			</div>
		</div>
	{/if}
</Modal>

<style>
	.wrap {
		flex-wrap: wrap;
	}
	.empty {
		align-items: flex-start;
	}
	.filters {
		display: grid;
		gap: var(--s2);
		grid-template-columns: repeat(auto-fit, minmax(160px, 1fr));
		max-width: 720px;
	}
	.tiles {
		display: grid;
		gap: var(--s2);
		grid-template-columns: repeat(auto-fit, minmax(220px, 1fr));
	}
	.tile {
		display: flex;
		flex-direction: column;
		gap: 8px;
	}
	.big {
		font-size: clamp(1.4rem, 1.1rem + 1vw, 2rem);
	}
	.meter {
		block-size: 8px;
		border-radius: 999px;
		background: var(--surface-2);
		overflow: hidden;
	}
	.meter span {
		display: block;
		block-size: 100%;
		border-radius: 999px;
		background: var(--series-revenue);
		transition: inline-size 0.5s ease;
	}
	.meter span.cost {
		background: var(--series-expenses);
	}
	.meter span.over {
		background: var(--warn);
	}
	.head {
		padding: var(--s3) var(--s3) var(--s2);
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
	.adverse {
		color: var(--warn);
	}
	.legend {
		display: flex;
		gap: var(--s2);
		color: var(--muted);
	}
	.legend span {
		display: inline-flex;
		align-items: center;
		gap: 6px;
	}
	.sw {
		display: inline-block;
		inline-size: 12px;
	}
	.sw-bar {
		block-size: 12px;
		border-radius: 3px;
		background: var(--series-revenue);
	}
	.sw-tick {
		block-size: 2px;
		background: var(--text);
	}
	.bars {
		display: grid;
		grid-template-columns: repeat(12, minmax(0, 1fr));
		gap: 4px;
	}
	.col {
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: 6px;
		border-radius: 8px;
		transition: background 0.2s;
	}
	.col:hover {
		background: var(--surface-2);
	}
	.plot {
		position: relative;
		inline-size: 100%;
		block-size: 150px;
	}
	.plot span {
		position: absolute;
		inset-inline: 0;
		margin-inline: auto;
	}
	@media (max-width: 639px) {
		.col:nth-child(even) .lbl {
			visibility: hidden;
		}
	}
	.zero {
		block-size: 1px;
		background: var(--border-strong);
	}
	.bar {
		inline-size: min(18px, 60%);
		border-radius: 4px;
		background: var(--series-revenue);
	}
	.bar.neg {
		background: var(--series-expenses);
	}
	.tick {
		inline-size: min(30px, 90%);
		block-size: 2px;
		border-radius: 2px;
		background: var(--text);
	}
	.lbl {
		color: var(--muted);
		font-size: 0.75rem;
	}
	/* Twelve full month names (Arabic has no short ones) do not fit side by side on a phone. */
	@media (max-width: 640px) {
		.lbl {
			writing-mode: vertical-rl;
		}
	}
	.grid-wrap {
		max-block-size: 60vh;
	}
	.sheet {
		table-layout: auto;
		inline-size: max-content;
	}
	.sheet th,
	.sheet td {
		padding: 4px;
	}
	.sheet .acct {
		position: sticky;
		inset-inline-start: 0;
		z-index: 1;
		background: var(--surface);
		min-inline-size: 180px;
		text-align: start;
		font-weight: 500;
	}
	@media (max-width: 600px) {
		.sheet .acct {
			min-inline-size: 112px;
			max-inline-size: 112px;
			white-space: normal;
			overflow-wrap: anywhere;
		}
	}
	.cell {
		inline-size: 104px;
		font-size: 0.9rem;
		padding: 6px 8px;
		text-align: end;
		font-variant-numeric: tabular-nums;
	}
	.total-cell {
		font-weight: 600;
	}
	.err {
		display: block;
		color: var(--danger);
		font-size: 0.8rem;
	}
	.add {
		align-items: flex-end;
	}
</style>
