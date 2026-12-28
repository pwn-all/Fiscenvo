<script lang="ts">
	// Group consolidation across the user's companies (docs/CONSOLIDATION.md). The groups and the
	// reports are the user's own: every company is opened with this user's membership key.
	import { untrack } from 'svelte';
	import { ApiError, get, post, put, del, downloadBlob } from '#lib/api.ts';
	import { app, errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money, monthLabel, today } from '#lib/format.ts';
	import { accountName, toCsv, type Basis } from '#lib/ledger.ts';
	import type { Group, GroupReport } from '#lib/reporting.ts';
	import { firstDayOutside } from '#lib/ct.ts';
	import { uaeToday } from '#lib/dates.ts';
	import Field from '#lib/components/Field.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import GroupTax from '#lib/components/GroupTax.svelte';

	type Kind = 'pl' | 'bs' | 'tb';
	let groups = $state<Group[] | null>(null);
	let selected = $state('');
	let kind = $state<Kind>('pl');
	const now = today();
	let from = $state(`${now.slice(0, 4)}-01-01`);
	let to = $state(now);
	let basis = $state<Basis>('accrual');
	let report = $state<GroupReport | null>(null);
	let loading = $state(false);
	let error = $state('');

	const eligible = $derived(app.me?.companies.filter((c) => !['viewer', 'cashier', 'employee'].includes(c.role) && c.has_key) ?? []);
	const group = $derived(groups?.find((g) => g.id === selected) ?? null);

	async function loadGroups() {
		try {
			groups = await get<Group[]>('/api/groups');
			if (!groups.some((g) => g.id === selected)) selected = groups[0]?.id ?? '';
		} catch (e) {
			error = errorText(e);
		}
	}
	$effect(() => {
		untrack(loadGroups);
	});

	// A group's report starts with its own financial year.
	$effect(() => {
		if (group) from = group.year_start;
	});
	const path = $derived(selected ? `/api/groups/${selected}/report?kind=${kind}&to=${to}&basis=${basis}${kind === 'pl' ? `&from=${from}` : ''}` : '');
	$effect(() => {
		const p = path;
		if (p) untrack(() => load(p));
	});
	// The latest request wins: an older answer, even to the same filters asked again, never overwrites a newer one.
	let seq = 0;
	async function load(p: string) {
		const n = ++seq;
		if (!/^\d{4}-\d{2}-\d{2}$/.test(to) || (kind === 'pl' && !/^\d{4}-\d{2}-\d{2}$/.test(from))) {
			loading = false;
			return;
		}
		loading = true;
		error = '';
		try {
			const r = await get<GroupReport>(p);
			if (n === seq) report = r;
		} catch (e) {
			if (n === seq) error = errorText(e);
		} finally {
			if (n === seq) loading = false;
		}
	}
	const data = $derived(report && report.kind === kind && report.group.id === selected ? report : null);

	// --- Create and edit ----------------------------------------------------------------------
	let editing = $state(false);
	let draft = $state({ id: '', name: '', companies: [] as string[], year_end_month: '12', revision: '', left_on: {} as Record<string, string> });
	/** The Tax Group's members ticked off: each is asked for its first day outside it. */
	const taxGroup = $derived(groups?.find((g) => g.id === draft.id)?.tax_group ?? null);
	const wasMember = (id: string) => !!taxGroup && !!groups?.find((g) => g.id === draft.id)?.companies.includes(id);
	let errs = $state<Record<string, string>>({});
	function openEditor(g: Group | null) {
		draft = g
			? { id: g.id, name: g.name, companies: [...g.companies], year_end_month: String(g.year_end_month), revision: g.revision, left_on: {} }
			: { id: '', name: '', companies: eligible.map((c) => c.id), year_end_month: '12', revision: '', left_on: {} };
		errs = {};
		editing = true;
	}
	function toggle(id: string, on: boolean) {
		draft.companies = on ? [...draft.companies, id] : draft.companies.filter((c) => c !== id);
		if (on) delete draft.left_on[id];
		else if (taxGroup && wasMember(id) && id !== taxGroup.parent) draft.left_on[id] = firstDayOutside(taxGroup, id, uaeToday());
	}
	let busy = $state(false);
	async function save(e: SubmitEvent) {
		e.preventDefault();
		errs = {};
		// The version edited: a group changed meanwhile (a Tax Group return marked filed) is not overwritten (`409 group_changed`).
		const body = { name: draft.name, companies: draft.companies, year_end_month: Number(draft.year_end_month), revision: draft.revision || undefined, left_on: draft.left_on };
		if (busy) return;
		busy = true;
		try {
			const g = draft.id ? await put<Group>(`/api/groups/${draft.id}`, body) : await post<Group>('/api/groups', body);
			editing = false;
			toast(t('grp.saved'));
			selected = g.id;
			report = null;
			await loadGroups();
			if (path) await load(path);
		} catch (err) {
			errs = fieldErrors(err);
			toastError(err);
			if (err instanceof ApiError && err.error === 'group_changed') {
				editing = false;
				await loadGroups();
			}
		} finally {
			busy = false;
		}
	}
	async function remove() {
		if (!group || !(await ask({ title: t('grp.delete_confirm'), body: group.name, confirm: t('common.delete'), danger: true }))) return;
		try {
			await del(`/api/groups/${group.id}`);
			toast(t('grp.deleted'));
			selected = '';
			report = null;
			await loadGroups();
		} catch (err) {
			toastError(err);
		}
	}
	const companyError = $derived(Object.entries(errs).find(([k]) => k.startsWith('companies'))?.[1]);

	// --- Labels -------------------------------------------------------------------------------
	function sectionTitle(key: string): string {
		if (key === 'accounts') return t('grp.accounts');
		if (['assets', 'liabilities', 'equity'].includes(key)) return tc('lg.bs', key);
		return tc('lg.pl', key);
	}
	function totalTitle(key: string): string {
		return { total_assets: t('grp.total_assets'), liabilities_and_equity: t('lg.bs.liabilities_equity'), balance: t('grp.balance_total') }[key] ?? tc('lg.pl', key);
	}
	function lineName(l: { code: string; name: string }): string {
		return { prior_years: t('lg.bs.prior_years'), current_year: t('lg.bs.current_year'), IC: t('grp.differences') }[l.code] ?? accountName(l);
	}
	const showCode = (code: string) => /^\d/.test(code);
	/** Each result line follows the section it closes. */
	const AFTER: Record<string, string> = { gross_profit: 'cost_of_sales', profit_before_tax: 'other_income', net_profit: 'tax', total_assets: 'assets', liabilities_and_equity: 'equity', balance: 'accounts' };
	const name = (i: number) => data?.columns[i]?.name ?? '';

	function exportCsv() {
		if (!data) return;
		const head = [t('lg.code'), t('lg.account'), ...data.columns.map((c) => c.name), t('grp.elimination'), t('grp.total')];
		const rows: (string | number)[][] = [head];
		for (const s of data.sections) {
			rows.push([], ['', sectionTitle(s.key)]);
			for (const l of s.lines) rows.push([showCode(l.code) ? l.code : '', lineName(l), ...l.amounts, l.elimination, l.total]);
			rows.push(['', t('lg.total'), ...s.subtotal.amounts, s.subtotal.elimination, s.subtotal.total]);
		}
		rows.push([]);
		for (const x of data.totals) rows.push(['', totalTitle(x.key), ...x.amounts, x.elimination, x.total]);
		downloadBlob(toCsv(rows), `group-${data.group.name}-${kind}-${data.to}.csv`);
	}
</script>

<svelte:head><title>{t('grp.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('grp.title')}</h1>
			<p class="muted small">{t('grp.subtitle')}</p>
		</div>
		{#if eligible.length >= 2}
			<button class="btn primary" onclick={() => openEditor(null)}><Icon name="plus" size={18} />{t('grp.new')}</button>
		{/if}
	</div>

	<div class="stack">
	{#if error}<div class="alert danger" role="alert">{error}</div>{/if}

	{#if !groups}
		<div class="skeleton" style="height: 320px"></div>
	{:else if !groups.length}
		<section class="card stack empty">
			<Icon name="chart" size={32} />
			<h2>{t('grp.none_title')}</h2>
			<p class="muted">{eligible.length >= 2 ? t('grp.none_body') : t('grp.need_two')}</p>
		</section>
	{:else}
		<div class="row between wrap">
			<div class="tabs" role="tablist">
				{#each ['pl', 'bs', 'tb'] as const as v (v)}
					<button role="tab" aria-selected={kind === v} onclick={() => (kind = v)}>{t(`lg.view.${v}`)}</button>
				{/each}
			</div>
			<div class="row wrap">
				{#if group}
					<button class="btn" onclick={() => openEditor(group)}><Icon name="edit" size={18} />{t('grp.edit')}</button>
					<button class="btn ghost icon" aria-label={t('common.delete')} onclick={remove}><Icon name="trash" size={18} /></button>
				{/if}
				<button class="btn" onclick={exportCsv} disabled={!data}><Icon name="download" size={18} />CSV</button>
			</div>
		</div>

		<div class="filters">
			{#if groups.length > 1}
				<Field id="grp-select" label={t('grp.name')} bind:value={selected} options={groups.map((g) => ({ value: g.id, label: g.name }))} />
			{/if}
			{#if kind === 'pl'}<Field id="grp-from" label={t('lg.from')} type="date" bind:value={from} />{/if}
			<Field id="grp-to" label={kind === 'pl' ? t('lg.to') : t('lg.as_of')} type="date" bind:value={to} />
			<Field
				id="grp-basis"
				label={t('lg.basis')}
				bind:value={basis}
				options={[
					{ value: 'accrual', label: t('lg.basis.accrual') },
					{ value: 'cash', label: t('lg.basis.cash') }
				]}
			/>
		</div>

		{#if data}
			{#key data.group.id + data.to}<GroupTax {data} owner={data.columns.every(m => eligible.some(c => c.id === m.id && c.role === "owner"))} />{/key}
			{#if data.no_trn.length}
				<div class="alert warn">{t('grp.no_trn', { names: data.columns.filter((c) => data.no_trn.includes(c.id)).map((c) => c.name).join(', ') })}</div>
			{/if}
			{#if data.mismatches.length}
				<div class="alert warn stack tight">
					<strong>{t('grp.mismatch_title')}</strong>
					{#each data.mismatches as m, i (i)}
						<span>{t('grp.mismatch', { seller: name(m.seller), buyer: name(m.buyer), sales: money(m.sales), purchases: money(m.purchases) })}</span>
					{/each}
				</div>
			{/if}
		{/if}

		<section class="card flush" class:dim={loading} aria-busy={loading}>
			{#if data}
				<div class="head">
					<h2>{data.group.name} · {t(`lg.view.${data.kind}`)}</h2>
					<p class="small muted">
						{data.from ? `${date(data.from)} – ${date(data.to)}` : `${t('lg.as_of')} ${date(data.to)}`} · {t(`lg.basis.${data.basis}`)}{#if data.kind === 'tb'}{' · '}{t('grp.balance')}{/if}
					</p>
				</div>
				<div class="table-wrap">
					<table class="table matrix">
						<thead>
							<tr>
								<th>{t('lg.account')}</th>
								{#each data.columns as c (c.id)}<th class="num">{c.name}</th>{/each}
								<th class="num elim">{t('grp.elimination')}</th>
								<th class="num">{t('grp.total')}</th>
							</tr>
						</thead>
						<tbody>
							{#each data.sections as s (s.key)}
								{#if s.lines.length}
									<tr class="group"><th colspan={data.columns.length + 3}>{sectionTitle(s.key)}</th></tr>
									{#each s.lines as l (l.code)}
										<tr class:diff={l.code === 'IC'}>
											<td>{#if showCode(l.code)}<span class="code">{l.code}</span>{/if}{lineName(l)}</td>
											{#each l.amounts as a, i (i)}<td class="num">{Number(a) ? money(a) : ''}</td>{/each}
											<td class="num elim">{Number(l.elimination) ? money(l.elimination) : ''}</td>
											<td class="num strong">{money(l.total)}</td>
										</tr>
									{/each}
									{#if data.kind !== 'tb'}
										<tr class="sub">
											<td>{t('lg.total')} {sectionTitle(s.key).toLowerCase()}</td>
											{#each s.subtotal.amounts as a, i (i)}<td class="num">{money(a)}</td>{/each}
											<td class="num elim">{Number(s.subtotal.elimination) ? money(s.subtotal.elimination) : ''}</td>
											<td class="num">{money(s.subtotal.total)}</td>
										</tr>
									{/if}
								{/if}
								{#each data.totals.filter((x) => AFTER[x.key] === s.key) as x (x.key)}
									<tr class="key" class:total={x.key === 'net_profit' || x.key === 'liabilities_and_equity' || x.key === 'balance'}>
										<td>{totalTitle(x.key)}</td>
										{#each x.amounts as a, i (i)}<td class="num">{money(a)}</td>{/each}
										<td class="num elim">{Number(x.elimination) ? money(x.elimination) : ''}</td>
										<td class="num">{money(x.total)}</td>
									</tr>
								{/each}
							{/each}

						</tbody>
					</table>
				</div>
				<p class="small muted pad">{t('grp.how')}</p>
			{:else if !error}
				<div class="skeleton" style="height: 280px"></div>
			{/if}
		</section>
	{/if}
	</div>
</div>

<Modal bind:open={editing} title={draft.id ? t('grp.edit') : t('grp.new')}>
	<form class="stack" onsubmit={save} novalidate>
		<Field id="grp-name" label={t('grp.name')} bind:value={draft.name} error={errs.name} />
		<fieldset class="stack tight">
			<legend class="label">{t('grp.companies')}</legend>
			<p class="small muted">{t('grp.companies_hint')}</p>
			{#each eligible as c (c.id)}
				<label class="check"><input type="checkbox" checked={draft.companies.includes(c.id)} onchange={(e) => toggle(c.id, e.currentTarget.checked)} /><span>{c.name}</span></label>
				{#if c.id in draft.left_on}
					<Field id="grp-left-{c.id}" label={t('grp.left_on', { name: c.name })} type="date" bind:value={draft.left_on[c.id]} hint={t('grp.left_on_hint')} error={errs[`left_on.${c.id}`]} />
				{/if}
			{/each}
			{#if companyError}<span class="err" role="alert">{tc('v', companyError)}</span>{/if}
		</fieldset>
		<Field
			id="grp-year-end"
			label={t('grp.year_end')}
			bind:value={draft.year_end_month}
			options={Array.from({ length: 12 }, (_, i) => ({ value: String(i + 1), label: monthLabel(`2026-${String(i + 1).padStart(2, '0')}`) }))}
			error={errs.year_end_month}
		/>
		<div class="row end">
			<button type="button" class="btn ghost" onclick={() => (editing = false)}>{t('common.cancel')}</button>
			<button class="btn primary" type="submit" disabled={busy}>{t('common.save')}</button>
		</div>
	</form>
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
		max-width: 860px;
	}
	.head {
		padding: var(--s3) var(--s3) var(--s2);
	}
	.matrix th,
	.matrix td {
		white-space: nowrap;
	}
	.matrix td:first-child {
		white-space: normal;
		min-inline-size: 200px;
	}
	.elim {
		color: var(--muted);
		background: var(--surface-2);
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
	.diff td {
		color: var(--warn);
	}
	.pad {
		padding: 0 var(--s3) var(--s3);
	}
	.dim {
		opacity: 0.6;
		transition: opacity 0.2s;
	}
	.err {
		color: var(--danger);
		font-size: 0.86rem;
	}
	fieldset {
		border: 0;
		padding: 0;
		margin: 0;
	}
</style>
