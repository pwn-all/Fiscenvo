<script lang="ts">
	import { loadFields } from '#lib/custom.ts';
	// Custom report builder and viewer (docs/REPORTS.md): data, filters, grouping and totals, sorting and a
	// chart, with a live preview the server computes. Viewers see the saved result only.
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { goto } from '$app/navigation';
	import { del, downloadBlob, get, getBlob, post, put } from '#lib/api.ts';
	import { changedMeanwhile } from '#lib/changed.ts';
	import { canWrite, errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { guardUnsaved } from '#lib/unsaved.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date } from '#lib/format.ts';
	import { accountName, type Account } from '#lib/ledger.ts';
	import type { Customer } from '#lib/types.ts';
	import {
		aggKey,
		cellText,
		columnLabel,
		emptyFilters,
		FILTERS,
		fieldLabel,
		rememberCustom,
		rememberDimensions,
		outputKeys,
		starter,
		valueLabel,
		type Agg,
		type FilterName,
		type Output,
		type ReportDef,
		type SavedReport,
		type Sources
	} from '#lib/reports.ts';
	import Field from '#lib/components/Field.svelte';
	import Picker from '#lib/components/Picker.svelte';
	import Stepper from '#lib/components/Stepper.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import ReportChart from '#lib/components/ReportChart.svelte';

	const cid = $derived(page.params.cid!);
	const id = $derived(page.params.id!);
	const editable = $derived(canWrite());
	const STEPS = ['rb.step.data', 'rb.step.filters', 'rb.step.group', 'rb.step.chart'] as const;
	// Which step holds a field the server rejected.
	const stepOf = (key: string) => (key.startsWith('filters') ? 2 : key.startsWith('group_by') || key.startsWith('aggregates') ? 3 : key.startsWith('sort') || key.startsWith('chart') ? 4 : 1);

	let meta = $state<Sources | null>(null);
	let def = $state<ReportDef | null>(null);
	let version: string | undefined; // of the definition read
	let saved = $state(''); // the definition as last saved, to spot unsaved changes
	let out = $state<Output | null>(null);
	let errs = $state<Record<string, string>>({});
	let error = $state('');
	let step = $state(1);
	let busy = $state('');
	let customers = $state<Customer[]>([]);
	let accounts = $state<Account[]>([]);
	let currencyText = $state('');

	const source = $derived(meta?.sources.find((s) => s.key === def?.source) ?? null);
	const dirty = $derived(!!def && JSON.stringify($state.snapshot(def)) !== saved);
	guardUnsaved(() => editable && dirty);
	const usable = $derived(source?.fields.filter((f) => f.kind !== 'id') ?? []);
	const numeric = $derived(usable.filter((f) => f.kind === 'money' || f.kind === 'amount' || f.kind === 'number'));
	const has = (key: string) => !!source?.fields.some((f) => f.key === key);

	function fromServer(r: SavedReport | ReportDef): ReportDef {
		return {
			name: r.name,
			source: r.source,
			columns: r.columns ?? [],
			filters: { ...emptyFilters(), ...Object.fromEntries(Object.entries(r.filters ?? {}).filter(([, v]) => v !== null)) },
			group_by: r.group_by ?? null,
			aggregates: (r.aggregates ?? []).map((a) => (a.func === 'count' ? { func: 'count' } : { func: a.func, field: a.field })),
			sort: r.sort ?? null,
			chart: r.chart ?? null
		};
	}

	async function load(c: string, rid: string) {
		error = '';
		out = null;
		try {
			const [m, cs, as] = await Promise.all([
				get<Sources>(`/api/companies/${c}/custom-reports/sources`),
				get<Customer[]>(`/api/companies/${c}/customers`).catch(() => [] as Customer[]),
				get<Account[]>(`/api/companies/${c}/ledger/accounts`).catch(() => [] as Account[])
			]);
			[meta, customers, accounts] = [m, cs, as];
			rememberCustom(await loadFields(c).catch(() => []));
			rememberDimensions(m.sources.flatMap((s) => s.fields));
			const stored = rid === 'new' ? null : await get<SavedReport>(`/api/companies/${c}/custom-reports/${rid}`);
			version = stored?.updated_at;
			def = stored ? fromServer(stored) : starter(m.sources[0]!);
			saved = JSON.stringify(def);
			currencyText = def.filters.currency.join(', ');
			step = 1;
			if (!canWrite()) out = await get<Output>(`/api/companies/${c}/custom-reports/${rid}/run`);
		} catch (e) {
			error = errorText(e);
		}
	}
	$effect(() => {
		const [c, r] = [cid, id];
		untrack(() => load(c, r));
	});

	// Live preview: the server runs the unsaved definition, 400 ms after the last change.
	let seq = 0;
	$effect(() => {
		if (!def || !editable) return;
		const body = { ...$state.snapshot(def), name: '' };
		const n = ++seq;
		const timer = setTimeout(() => untrack(() => preview(body, n)), 400);
		return () => clearTimeout(timer);
	});
	async function preview(body: ReportDef, n: number) {
		try {
			const r = await post<Output>(`/api/companies/${cid}/custom-reports/preview`, body);
			if (n === seq) [out, errs] = [r, {}];
		} catch (e) {
			if (n !== seq) return;
			errs = fieldErrors(e);
			if (!Object.keys(errs).length) toastError(e);
		}
	}

	/** Sorting and the chart follow the columns and totals that still exist. */
	function tidy() {
		if (!def) return;
		const keys = outputKeys(def);
		if (def.sort && !keys.includes(def.sort.field)) def.sort = null;
		if (def.chart && (!def.group_by || !def.aggregates.some((a) => aggKey(a) === def!.chart!.column))) def.chart = null;
	}

	function pickSource(key: string) {
		const src = meta?.sources.find((s) => s.key === key);
		if (!src || !def) return;
		def = { ...starter(src), name: def.name };
		currencyText = '';
		errs = {};
	}

	function toggleColumn(key: string) {
		if (!def || !source) return;
		const on = new Set(def.columns);
		if (on.has(key)) on.delete(key);
		else on.add(key);
		def.columns = source.fields.filter((f) => on.has(f.key)).map((f) => f.key);
		tidy();
	}

	function setPeriod(p: string) {
		if (!def) return;
		def.filters.period = p === 'all' ? undefined : p;
		if (p !== 'custom') [def.filters.from, def.filters.to] = [undefined, undefined];
	}

	function toggleValue(name: FilterName, value: string) {
		if (!def) return;
		const list = def.filters[name];
		def.filters[name] = list.includes(value) ? list.filter((v) => v !== value) : [...list, value];
	}

	function setCurrencies() {
		if (!def) return;
		def.filters.currency = [...new Set(currencyText.toUpperCase().split(/[\s,;]+/).filter((c) => /^[A-Z]{3}$/.test(c)))];
	}

	function setGroup(g: string) {
		if (!def) return;
		def.group_by = g || null;
		if (!g) def.aggregates = [];
		else if (!def.aggregates.length) {
			const money = numeric.find((f) => f.kind === 'money');
			def.aggregates = [{ func: 'count' }, ...(money ? [{ func: 'sum', field: money.key } as Agg] : [])];
		}
		tidy();
	}

	function setFunc(a: Agg, func: Agg['func']) {
		a.func = func;
		if (func === 'count') delete a.field;
		else a.field ??= numeric[0]?.key;
		tidy();
	}

	function addTotal() {
		def?.aggregates.push(numeric[0] ? { func: 'sum', field: numeric[0].key } : { func: 'count' });
	}

	function removeTotal(i: number) {
		def?.aggregates.splice(i, 1);
		tidy();
	}

	async function save() {
		if (!def) return;
		busy = 'save';
		try {
			const body = $state.snapshot(def);
			const isNew = id === 'new';
			const url = `/api/companies/${cid}/custom-reports`;
			const r = isNew ? await post<SavedReport>(url, body) : await put<SavedReport>(`${url}/${id}`, { ...body, updated_at: version });
			toast(t('rb.saved'));
			saved = JSON.stringify($state.snapshot(def));
			if (isNew) return goto(`/c/${cid}/reports/${r.id}`, { replaceState: true });
			def = fromServer(r);
			version = r.updated_at;
			saved = JSON.stringify(def);
		} catch (e) {
			if (await changedMeanwhile(e, () => load(cid, id))) return;
			errs = fieldErrors(e);
			const keys = Object.keys(errs).filter((k) => k !== 'name');
			if (keys.length) step = Math.min(...keys.map(stepOf));
			toastError(e);
		} finally {
			busy = '';
		}
	}

	async function remove() {
		if (!(await ask({ title: t('rb.delete_confirm'), confirm: t('common.delete'), danger: true }))) return;
		try {
			await del(`/api/companies/${cid}/custom-reports/${id}`);
			toast(t('rb.deleted'));
			saved = JSON.stringify($state.snapshot(def));
			goto(`/c/${cid}/accounting?tab=custom`);
		} catch (e) {
			toastError(e);
		}
	}

	async function exportAs(format: 'csv' | 'xlsx' | 'pdf') {
		busy = format;
		try {
			const blob = await getBlob(`/api/companies/${cid}/custom-reports/${id}/export?format=${format}`);
			const base = (def?.name ?? 'report').replace(/[^\p{L}\p{N}]+/gu, '-').replace(/^-|-$/g, '') || 'report';
			downloadBlob(blob, `${base}.${format}`);
		} catch (e) {
			toastError(e);
		} finally {
			busy = '';
		}
	}

	const sourceOpts = $derived(
		(meta?.sources ?? []).map((s) => ({ value: s.key, label: tc('rb.src', s.key), hint: tc('rb.src_hint', s.key), badge: s.admin ? t('rb.admin_only') : undefined, tone: 'info' as const, disabled: !s.allowed }))
	);
	const periodOpts = $derived((meta?.periods ?? []).map((p) => ({ value: p, label: tc('rb.period', p) })));
	const groupOpts = $derived([
		{ value: '', label: t('rb.group.none') },
		...(source?.date ? ['month', 'quarter'].map((g) => ({ value: g, label: tc('rb.group', g) })) : []),
		...usable.filter((f) => f.group).map((f) => ({ value: f.key, label: fieldLabel(f.key) }))
	]);
	const aggLabel = (a: Agg) => (a.func === 'count' || !a.field ? t('rb.agg.count') : t(a.func === 'sum' ? 'rb.agg_of.sum' : 'rb.agg_of.avg', { field: fieldLabel(a.field) }));
	const keyLabel = (key: string) => {
		const a = def?.aggregates.find((x) => aggKey(x) === key);
		if (a) return aggLabel(a);
		return key === 'month' || key === 'quarter' ? tc('rb.group', key) : fieldLabel(key);
	};
	const sortOpts = $derived([{ value: '', label: t('rb.sort.default') }, ...[...new Set(def ? outputKeys(def) : [])].map((k) => ({ value: k, label: keyLabel(k) }))]);
	const chartColumn = $derived(out && def?.chart ? out.columns.findIndex((c) => c.key === def!.chart!.column) : -1);
	const points = $derived(
		out && chartColumn > 0
			? out.rows.map((r) => ({ label: cellText(out!.columns[0]!, r[0] ?? null) || '—', value: Number(r[chartColumn] ?? 0), text: cellText(out!.columns[chartColumn]!, r[chartColumn] ?? null) }))
			: []
	);
	const numericCol = (kind: string) => kind === 'money' || kind === 'amount' || kind === 'number';
	const filterValues = (field: string) => source?.fields.find((f) => f.key === field)?.values ?? [];
	const customerName = (cidValue: string) => customers.find((c) => c.id === cidValue)?.name ?? cidValue;
	const account = (code: string) => {
		const a = accounts.find((x) => x.code === code);
		return a ? `${a.code} ${accountName(a)}` : code;
	};
	const FORMATS = ['csv', 'xlsx', 'pdf'] as const;
	/** Customers or accounts not picked yet, for the "add" list. */
	const choices = (name: FilterName) =>
		name === 'customer'
			? customers.filter((c) => !def!.filters.customer.includes(c.id)).map((c) => ({ value: c.id, label: c.name }))
			: accounts.filter((a) => !def!.filters.account.includes(a.code)).map((a) => ({ value: a.code, label: `${a.code} ${accountName(a)}` }));
</script>

<svelte:head><title>{def?.name || t('rb.new')} · {t('app.name')}</title></svelte:head>

<div class="page wide">
	<a class="small back" href="/c/{cid}/accounting?tab=custom"><Icon name="chevron" size={16} />{t('rb.back')}</a>
	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !def || !meta}
		<div class="stack">{#each [1, 2] as i (i)}<div class="skeleton" style="height: 160px"></div>{/each}</div>
	{:else}
		<div class="page-head">
			<div class="stack tight">
				<h1 dir="auto">{def.name || t('rb.new')}</h1>
				<p class="muted small">{tc('rb.src', def.source)}</p>
			</div>
			{#if editable}
				<div class="row wrap">
					{#if id !== 'new'}
						{#each FORMATS as f (f)}
							<button class="btn" onclick={() => exportAs(f)} disabled={dirty || !!busy} title={dirty ? t('rb.save_to_export') : t('rb.export')}>
								<Icon name="download" size={18} />{f.toUpperCase()}
							</button>
						{/each}
						<button class="btn ghost icon" aria-label={t('common.delete')} onclick={remove}><Icon name="trash" size={18} /></button>
					{/if}
					<button class="btn primary" onclick={save} disabled={!!busy || (!dirty && id !== 'new')}>{busy === 'save' ? t('common.loading') : t('common.save')}</button>
				</div>
			{/if}
		</div>

		{#if !editable}
			<p class="alert">{t('rb.read_only')}</p>
		{:else}
			<section class="card stack">
				<Field id="rb-name" label={t('rb.name')} bind:value={def.name} maxlength={100} hint={t('rb.name_hint')} error={errs.name} />
				<Stepper steps={STEPS.map((k, i) => ({ label: t(k), done: i + 1 < step }))} current={step} onpick={(n) => (step = n)} />
				{#if Object.keys(errs).some((k) => k !== 'name')}<div class="alert warn" role="alert">{t('rb.fix')}</div>{/if}

				{#if step === 1}
					<Picker id="rb-source" label={t('rb.source')} value={def.source} options={sourceOpts} error={errs.source} onchange={pickSource} />
					<fieldset class="stack tight">
						<legend class="label">{t('rb.columns')}</legend>
						<p class="hint">{t('rb.columns_hint')}</p>
						<div class="choices">
							{#each usable as f, i (f.key)}
								<label class="check"><input type="checkbox" checked={def.columns.includes(f.key)} onchange={() => toggleColumn(f.key)} /><span>{fieldLabel(f.key)}</span></label>
								{#if errs[`columns.${i}`]}<span class="err">{tc('v', errs[`columns.${i}`])}</span>{/if}
							{/each}
						</div>
						{#if errs.columns}<span class="err" role="alert">{tc('v', errs.columns)}</span>{/if}
					</fieldset>
				{:else if step === 2}
					{#if source?.date}
						<Picker id="rb-period" label={t('rb.period')} value={def.filters.period ?? 'all'} options={periodOpts} hint={t('rb.period_hint')} error={errs['filters.period']} onchange={setPeriod} />
						{#if def.filters.period === 'custom'}
							<div class="grid c2">
								<Field id="rb-from" type="date" label={t('common.from')} bind:value={def.filters.from} error={errs['filters.from']} />
								<Field id="rb-to" type="date" label={t('common.to')} bind:value={def.filters.to} error={errs['filters.to']} />
							</div>
						{/if}
					{:else}
						<p class="muted">{t('rb.no_dates')}</p>
					{/if}
					{#each FILTERS.filter(([, field]) => has(field)) as [name, field] (name)}
						<fieldset class="stack tight">
							{#if name !== 'currency'}<legend class="label">{tc('rb.filter', name)}</legend>{/if}
							{#if name === 'customer' || name === 'account'}
								{#if def.filters[name].length}
									<div class="chips">
										{#each def.filters[name] as v (v)}
											{@const text = name === 'customer' ? customerName(v) : account(v)}
											<button type="button" class="chip on" aria-label={t('rb.remove', { name: text })} onclick={() => toggleValue(name, v)}><span dir="auto">{text}</span><Icon name="x" size={14} /></button>
										{/each}
									</div>
								{/if}
								<select
									aria-label={t(name === 'customer' ? 'rb.add_customer' : 'rb.add_account')}
									value=""
									onchange={(e) => {
										if (e.currentTarget.value) toggleValue(name, e.currentTarget.value);
										e.currentTarget.value = '';
									}}
								>
									<option value="" disabled>{t(name === 'customer' ? 'rb.add_customer' : 'rb.add_account')}</option>
									{#each choices(name) as c (c.value)}<option value={c.value}>{c.label}</option>{/each}
								</select>
							{:else if name === 'currency'}
								<Field id="rb-currency" label={t('rb.filter.currency')} bind:value={currencyText} dir="ltr" placeholder="AED, USD" hint={t('rb.currency_hint')} oninput={setCurrencies} />
							{:else}
								<div class="chips">
									{#each filterValues(field) as v (v)}
										<button type="button" class="chip" class:on={def.filters[name].includes(v)} aria-pressed={def.filters[name].includes(v)} onclick={() => toggleValue(name, v)}>{valueLabel(field, v)}</button>
									{/each}
								</div>
							{/if}
							{#if errs[`filters.${name}`]}<span class="err" role="alert">{tc('v', errs[`filters.${name}`])}</span>{/if}
						</fieldset>
					{/each}
					<p class="hint">{t('rb.filter_any')}</p>
				{:else if step === 3}
					<Picker id="rb-group" label={t('rb.group_by')} value={def.group_by ?? ''} options={groupOpts} error={errs.group_by} onchange={setGroup} />
					{#if def.group_by}
						<fieldset class="stack tight">
							<legend class="label">{t('rb.totals')}</legend>
							{#each def.aggregates as a, i (i)}
								<div class="agg row">
									<div class="field func">
										<label for="rb-func-{i}">{t('rb.agg_func')}</label>
										<select id="rb-func-{i}" value={a.func} onchange={(e) => setFunc(a, e.currentTarget.value as Agg['func'])}>
											{#each ['count', 'sum', 'avg'] as f (f)}<option value={f}>{tc('rb.agg', f)}</option>{/each}
										</select>
									</div>
									<div class="field grow">
										<label for="rb-of-{i}">{t('rb.agg_field')}</label>
										<select id="rb-of-{i}" value={a.func === 'count' ? '' : a.field} disabled={a.func === 'count'} onchange={(e) => ((a.field = e.currentTarget.value), tidy())} aria-invalid={!!errs[`aggregates.${i}`]}>
											{#if a.func === 'count'}<option value="">—</option>{/if}
											{#each numeric as f (f.key)}<option value={f.key}>{fieldLabel(f.key)}</option>{/each}
										</select>
									</div>
									<button type="button" class="btn ghost icon" aria-label={t('rb.remove', { name: aggLabel(a) })} onclick={() => removeTotal(i)}><Icon name="x" size={18} /></button>
								</div>
								{#if errs[`aggregates.${i}`]}<span class="err" role="alert">{tc('v', errs[`aggregates.${i}`])}</span>{/if}
							{/each}
							{#if errs.aggregates}<span class="err" role="alert">{tc('v', errs.aggregates)}</span>{/if}
							{#if def.aggregates.length < 6}<div><button type="button" class="btn sm" onclick={addTotal}><Icon name="plus" size={16} />{t('rb.add_total')}</button></div>{/if}
						</fieldset>
					{/if}
				{:else}
					<div class="grid c2">
						<Picker id="rb-sort" label={t('rb.sort')} value={def.sort?.field ?? ''} options={sortOpts} error={errs['sort.field']} onchange={(v) => (def!.sort = v ? { field: v, desc: def!.sort?.desc ?? true } : null)} />
						{#if def.sort}<label class="check end"><input type="checkbox" bind:checked={def.sort.desc} /><span>{t('rb.sort_desc')}</span></label>{/if}
					</div>
					{#if def.group_by && def.aggregates.length}
						<div class="grid c2">
							<Picker
								id="rb-chart"
								label={t('rb.chart')}
								value={def.chart?.kind ?? ''}
								options={['', 'bar', 'line'].map((k) => ({ value: k, label: tc('rb.chart', k || 'none') }))}
								error={errs['chart.kind'] ?? errs.chart}
								onchange={(v) => (def!.chart = v ? { kind: v as 'bar' | 'line', column: def!.chart?.column ?? aggKey(def!.aggregates.at(-1)!) } : null)}
							/>
							{#if def.chart}
								<Picker
									id="rb-chart-column"
									label={t('rb.chart_column')}
									value={def.chart.column}
									options={[...new Set(def.aggregates.map(aggKey))].map((k) => ({ value: k, label: keyLabel(k) }))}
									error={errs['chart.column']}
									onchange={(v) => (def!.chart!.column = v)}
								/>
							{/if}
						</div>
					{:else}
						<p class="muted">{t('rb.chart_needs_group')}</p>
					{/if}
				{/if}

				<div class="row between actions">
					<span>{#if step > 1}<button type="button" class="btn" onclick={() => step--}>{t('common.back')}</button>{/if}</span>
					{#if step < STEPS.length}<button type="button" class="btn" onclick={() => step++}>{t('common.next')}</button>{/if}
				</div>
			</section>
		{/if}

		<section class="card flush result" aria-busy={!out}>
			<div class="head row between wrap">
				<div class="stack tight">
					<h2>{editable ? t('rb.preview') : t('rb.result')}</h2>
					{#if out}
						<p class="small muted">
							{#if out.from && out.to}{date(out.from)} – {date(out.to)}{' · '}{/if}{t('rb.rows', { n: out.count })}
						</p>
					{/if}
				</div>
			</div>
			{#if !out}
				<div class="skeleton" style="height: 160px; margin: var(--s3)"></div>
			{:else}
				{#if def.chart && points.length}
					<div class="chart">
						<ReportChart {points} kind={def.chart.kind} label={t('rb.chart_label', { column: columnLabel(out.columns[chartColumn]!), group: columnLabel(out.columns[0]!) })} />
					</div>
				{/if}
				{#if out.truncated}<p class="small muted pad">{t('rb.truncated', { n: out.rows.length, count: out.count, max: meta.max_rows })}</p>{/if}
				<div class="table-wrap">
					<table class="table">
						<thead>
							<tr>{#each out.columns as c (c.key)}<th class:num={numericCol(c.kind)} scope="col">{columnLabel(c)}</th>{/each}</tr>
						</thead>
						<tbody>
							{#if !out.rows.length}<tr><td colspan={out.columns.length || 1} class="muted">{t('rb.no_rows')}</td></tr>{/if}
							{#each out.rows as r, i (i)}
								<tr>{#each out.columns as c, j (c.key)}<td class:num={numericCol(c.kind)} dir={numericCol(c.kind) ? 'ltr' : 'auto'}>{cellText(c, r[j] ?? null)}</td>{/each}</tr>
							{/each}
						</tbody>
						{#if out.totals && out.rows.length}
							<tfoot>
								<tr>
									{#each out.columns as c, j (c.key)}
										<th class:num={numericCol(c.kind)} scope={j === 0 ? 'row' : undefined} dir={numericCol(c.kind) ? 'ltr' : 'auto'}>
											{j === 0 && out.totals[0] === 'Total' ? t('rb.total') : cellText(c, out.totals[j] ?? null)}
										</th>
									{/each}
								</tr>
							</tfoot>
						{/if}
					</table>
				</div>
			{/if}
		</section>
	{/if}
</div>

<style>
	.back {
		display: inline-flex;
		align-items: center;
		gap: 4px;
		margin-block-end: var(--s1);
		color: var(--muted);
	}
	.back :global(svg) {
		transform: scaleX(-1);
	}
	.choices {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(190px, 1fr));
		column-gap: var(--s2);
	}
	.chips {
		display: flex;
		flex-wrap: wrap;
		gap: 8px;
	}
	.chip {
		display: inline-flex;
		align-items: center;
		gap: 6px;
		min-height: 36px;
		padding: 6px 14px;
		border: 1px solid var(--border);
		border-radius: 999px;
		background: transparent;
		color: inherit;
		font: inherit;
		font-size: 0.9rem;
		cursor: pointer;
	}
	.chip.on {
		border-color: transparent;
		background: var(--accent-soft, var(--surface-2));
		color: var(--text);
		font-weight: 600;
	}
	.grid.c2 {
		align-items: end;
	}
	.agg {
		align-items: end;
		flex-wrap: nowrap;
		gap: var(--s2);
	}
	.agg .func {
		flex: 0 0 140px;
	}
	.check.end {
		align-self: end;
	}
	.actions {
		padding-block-start: var(--s2);
		border-block-start: 1px solid var(--border);
	}
	.result .head {
		padding: var(--s3) var(--s3) var(--s1);
	}
	.chart {
		padding: var(--s3) var(--s3) var(--s2);
	}
	.pad {
		padding-inline: var(--s3);
	}
	tfoot th {
		color: var(--text);
		font-weight: 600;
		font-size: 0.93rem;
		border-block-start: 1px solid var(--border);
	}
	@media (max-width: 560px) {
		.agg .func {
			flex-basis: 110px;
		}
	}
</style>
