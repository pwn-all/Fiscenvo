<script lang="ts">
	// The cash-flow forecast (docs/REPORTS.md "Cash-flow forecast"): today's cash and bank, then week by week (or month
	// by month) what open invoices and bills, recurring documents, payroll, tax, loans, cheques and what-if items bring in
	// and take out; the first period below zero or the low-balance alert. Nothing here is booked.
	import { page } from '$app/state';
	import { del, downloadBlob, get, getBlob, post, put } from '#lib/api.ts';
	import { canWrite, errorText, fieldErrors, isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money, today } from '#lib/format.ts';
	import { decimalInput } from '#lib/calc.ts';
	import Field from '#lib/components/Field.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import PayrollLeftOut from '#lib/components/PayrollLeftOut.svelte';
	import Icon from '#lib/components/Icon.svelte';

	type Flow = { date: string; amount: string; source: string; label: string; id?: string };
	type Period = { start: string; end: string; opening: string; inflows: string; outflows: string; closing: string };
	type Forecast = {
		as_of: string;
		opening: string;
		periods: Period[];
		flows: Flow[];
		scenarios: string[];
		low_balance?: string | null;
		shortfall: string | null;
		low: string | null;
		lowest: string | null;
	};
	type Item = { id: string; date: string; amount?: string; description: string; scenario?: string; document_id?: string };

	const cid = $derived(page.params.cid!);
	const base = $derived(`/api/companies/${cid}/ledger`);
	let by = $state<'weeks' | 'months'>('weeks');
	let delay = $state(false);
	let scenario = $state('');
	let f = $state<Forecast | null>(null);
	let items = $state<Item[]>([]);
	let error = $state('');
	let busy = $state('');
	let open = $state<string | null>(null);
	const query = (format?: string) =>
		new URLSearchParams({ ...(by === 'months' ? { months: '6' } : { weeks: '13' }), ...(delay ? { delay: 'true' } : {}), ...(scenario ? { scenario } : {}), ...(format ? { format } : {}) });

	let seq = 0; // the horizon or scenario chosen last wins, whichever answer comes last
	async function load() {
		const n = ++seq;
		try {
			const got = await Promise.all([get<Forecast>(`${base}/reports/cash-forecast?${query()}`), get<Item[]>(`${base}/forecast-items`)]);
			if (n !== seq) return;
			[f, items] = got;
			error = '';
		} catch (e) {
			if (n === seq) error = errorText(e);
		}
	}
	$effect(() => {
		query().toString();
		load();
	});

	async function exportAs(format: 'csv' | 'xlsx' | 'pdf') {
		busy = format;
		try {
			downloadBlob(await getBlob(`${base}/reports/cash-forecast?${query(format)}`), `cash-forecast-${today()}.${format}`);
		} catch (e) {
			toastError(e);
		} finally {
			busy = '';
		}
	}

	// What-if items and moved dates.
	let editing = $state<{ id?: string; date: string; amount: string; description: string; scenario: string; document_id?: string } | null>(null);
	let errors = $state<Record<string, string>>({});
	function addItem() {
		errors = {};
		editing = { date: today(), amount: '', description: '', scenario: scenario };
	}
	function moveFlow(fl: Flow) {
		errors = {};
		editing = { date: fl.date, amount: '', description: fl.label, scenario: '', document_id: fl.id };
	}
	async function saveItem(e: SubmitEvent) {
		e.preventDefault();
		if (!editing) return;
		busy = 'item';
		const body = {
			date: editing.date,
			description: editing.description.trim(),
			amount: editing.document_id ? undefined : decimalInput(editing.amount).trim() || undefined,
			scenario: editing.scenario.trim() || undefined,
			document_id: editing.document_id
		};
		try {
			if (editing.id) await put(`${base}/forecast-items/${editing.id}`, body);
			else await post(`${base}/forecast-items`, body);
			editing = null;
			toast(t('fc.saved'));
			await load();
		} catch (err) {
			errors = fieldErrors(err);
			if (!Object.keys(errors).length) toastError(err);
		} finally {
			busy = '';
		}
	}
	async function removeItem(id: string) {
		try {
			await del(`${base}/forecast-items/${id}`);
			await load();
		} catch (e) {
			toastError(e);
		}
	}

	// The low-balance alert (an owner's or admin's setting).
	let floor = $state('');
	let floorOpen = $state(false);
	async function saveFloor(e: SubmitEvent) {
		e.preventDefault();
		try {
			await put(`${base}/forecast-settings`, { low_balance: decimalInput(floor).trim() || undefined });
			floorOpen = false;
			await load();
		} catch (err) {
			toastError(err);
		}
	}

	const max = $derived(f ? Math.max(1, ...f.periods.map((p) => Math.abs(Number(p.closing)))) : 1);
	// The first period also holds what is overdue (dated today by the server).
	const flowsOf = (p: Period) => (f?.flows ?? []).filter((x) => (x.date >= p.start || p === f!.periods[0]) && x.date <= p.end);
	const label = (p: Period) => (by === 'months' ? new Date(p.start + 'T12:00:00Z').toLocaleDateString(undefined, { month: 'short', year: 'numeric', timeZone: 'UTC' }) : date(p.start));
</script>

<svelte:head><title>{t('fc.title')} · {t('app.name')}</title></svelte:head>

<div class="page stack">
	<div class="page-head">
		<div class="stack tight">
			<a href="/c/{cid}/accounting" class="small"><span class="back-arrow">←</span> {t('lg.title')}</a>
			<h1>{t('fc.title')}</h1>
			<p class="muted small">{t('fc.intro')}</p>
		</div>
		<div class="row exports">
			{#each ['csv', 'xlsx', 'pdf'] as const as x (x)}
				<button type="button" class="btn sm" disabled={!!busy} onclick={() => exportAs(x)}><Icon name="download" size={16} />{x.toUpperCase()}</button>
			{/each}
		</div>
	</div>

	<PayrollLeftOut />

	<div class="row wrap controls">
		<div class="tabs seg" role="tablist" aria-label={t('fc.horizon')}>
			<button role="tab" aria-selected={by === 'weeks'} onclick={() => (by = 'weeks')}>{t('fc.weeks')}</button>
			<button role="tab" aria-selected={by === 'months'} onclick={() => (by = 'months')}>{t('fc.months')}</button>
		</div>
		<label class="check"><input type="checkbox" bind:checked={delay} /><span>{t('fc.delay')}</span></label>
		{#if f?.scenarios.length}
			<label class="row tight">
				<span class="small">{t('fc.scenario')}</span>
				<select bind:value={scenario}>
					<option value="">{t('fc.base')}</option>
					{#each f.scenarios as s (s)}<option value={s}>{s}</option>{/each}
				</select>
			</label>
		{/if}
	</div>

	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !f}
		<div class="stack">{#each [1, 2, 3] as i (i)}<div class="skeleton" style="height: 40px"></div>{/each}</div>
	{:else}
		<section class="tiles">
			<div class="card tile"><span class="small muted">{t('fc.opening')}</span><span class="num strong">{money(f.opening)}</span></div>
			<div class="card tile"><span class="small muted">{t('fc.lowest')}</span><span class="num strong" class:neg={Number(f.lowest) < 0}>{money(f.lowest ?? '0')}</span></div>
			<div class="card tile">
				<span class="small muted">{t('fc.alert')}</span>
				<span class="row tight">
					<span class="num strong">{f.low_balance ? money(f.low_balance) : '—'}</span>
					{#if isAdmin()}<button class="btn sm ghost" onclick={() => ((floor = f?.low_balance ?? ''), (floorOpen = true))}>{t('common.edit')}</button>{/if}
				</span>
			</div>
		</section>
		{#if f.shortfall}
			<div class="alert danger" role="alert">{t('fc.shortfall', { date: date(f.shortfall) })}</div>
		{:else if f.low}
			<div class="alert warn" role="status">{t('fc.low', { date: date(f.low) })}</div>
		{/if}

		<section class="card flush">
			<div class="table-wrap">
				<table class="table">
					<thead><tr><th>{t(by === 'months' ? 'fc.month' : 'fc.week')}</th><th class="num io">{t('fc.in')}</th><th class="num io">{t('fc.out')}</th><th class="num">{t('fc.closing')}</th><th class="bar-col" aria-hidden="true"></th></tr></thead>
					<tbody>
						{#each f.periods as p (p.start)}
							<tr class:alert-row={Number(p.closing) < 0}>
								<td><button class="link" onclick={() => (open = open === p.start ? null : p.start)} aria-expanded={open === p.start}>{label(p)}</button></td>
								<td class="num io">{money(p.inflows)}</td>
								<td class="num io">{money(Number(p.outflows) ? `-${p.outflows}` : '0')}</td>
								<td class="num strong" class:neg={Number(p.closing) < 0}>{money(p.closing)}</td>
								<td class="bar-col"><span class="bar" class:neg={Number(p.closing) < 0} style="inline-size: {Math.round((Math.abs(Number(p.closing)) / max) * 100)}%"></span></td>
							</tr>
							{#if open === p.start}
								<tr class="flows-row">
									<td colspan="5">
										{#if !flowsOf(p).length}<p class="small muted">{t('fc.no_flows')}</p>{/if}
										<ul class="flows">
											{#each flowsOf(p) as fl, i (i)}
												<li class="row between wrap">
													<span class="stack tight"><span>{fl.label}</span><span class="small muted">{date(fl.date)} · {tc('fc.src', fl.source)}</span></span>
													<span class="row">
														<span class="num" class:neg={Number(fl.amount) < 0}>{money(fl.amount)}</span>
														{#if canWrite() && fl.id && (fl.source === 'receivable' || fl.source === 'payable')}
															<button class="btn sm ghost" onclick={() => moveFlow(fl)}>{t('fc.move')}</button>
														{/if}
													</span>
												</li>
											{/each}
										</ul>
									</td>
								</tr>
							{/if}
						{/each}
					</tbody>
				</table>
			</div>
		</section>

		<section class="card stack tight">
			<div class="row between wrap">
				<h2>{t('fc.items')}</h2>
				{#if canWrite()}<button class="btn sm" onclick={addItem}><Icon name="plus" size={16} />{t('fc.add')}</button>{/if}
			</div>
			<p class="small muted">{t('fc.items_hint')}</p>
			{#if items.length}
				<ul class="flows">
					{#each items as it (it.id)}
						<li class="row between wrap">
							<span class="stack tight">
								<span>{it.description}</span>
								<span class="small muted">{date(it.date)}{#if it.document_id}{` · ${t('fc.moved')}`}{/if}{#if it.scenario}{' · '}<span class="badge">{it.scenario}</span>{/if}</span>
							</span>
							<span class="row">
								{#if it.amount}<span class="num" class:neg={Number(it.amount) < 0}>{money(it.amount)}</span>{/if}
								{#if canWrite()}<button class="btn sm ghost" onclick={() => removeItem(it.id)} aria-label={t('common.delete')}><Icon name="trash" size={16} /></button>{/if}
							</span>
						</li>
					{/each}
				</ul>
			{/if}
		</section>
	{/if}
</div>

<Modal open={!!editing} onclose={() => (editing = null)} title={editing?.document_id ? t('fc.move_title') : t('fc.add')}>
	{#if editing}
		<form class="stack" onsubmit={saveItem} novalidate>
			{#if editing.document_id}<p class="small muted">{t('fc.move_hint', { label: editing.description })}</p>{/if}
			<Field id="cf-date" label={editing.document_id ? t('fc.expected_on') : t('fc.date')} type="date" bind:value={editing.date} error={errors.date} />
			{#if !editing.document_id}
				<Field id="cf-amount" label={t('fc.amount')} bind:value={editing.amount} inputmode="decimal" dir="ltr" hint={t('fc.amount_hint')} error={errors.amount} />
				<Field id="cf-desc" label={t('fc.description')} bind:value={editing.description} maxlength={200} error={errors.description} />
				<Field id="cf-scenario" label={t('fc.scenario')} bind:value={editing.scenario} optional maxlength={60} hint={t('fc.scenario_hint')} error={errors.scenario} />
			{/if}
			<div class="row end">
				<button type="button" class="btn ghost" onclick={() => (editing = null)}>{t('common.cancel')}</button>
				<button class="btn primary" disabled={!!busy}>{busy === 'item' ? t('common.loading') : t('common.save')}</button>
			</div>
		</form>
	{/if}
</Modal>

<Modal bind:open={floorOpen} title={t('fc.alert')}>
	<form class="stack" onsubmit={saveFloor} novalidate>
		<p class="small muted">{t('fc.alert_hint')}</p>
		<Field id="cf-floor" label={t('fc.alert_amount')} bind:value={floor} inputmode="decimal" dir="ltr" optional />
		<div class="row end">
			<button type="button" class="btn ghost" onclick={() => (floorOpen = false)}>{t('common.cancel')}</button>
			<button class="btn primary">{t('common.save')}</button>
		</div>
	</form>
</Modal>

<style>
	.exports {
		gap: 6px;
	}
	.controls {
		align-items: center;
		gap: var(--s2);
	}
	.controls .tabs {
		margin: 0;
	}
	.tiles {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(170px, 1fr));
		gap: var(--s1);
	}
	.tile {
		display: flex;
		flex-direction: column;
		gap: 4px;
	}
	.neg {
		color: var(--danger, #dc2626);
	}
	.bar-col {
		inline-size: 28%;
	}
	.bar {
		display: block;
		block-size: 8px;
		border-radius: 4px;
		background: var(--accent, #0e7c66);
		opacity: 0.7;
	}
	.bar.neg {
		background: var(--danger, #dc2626);
	}
	.link {
		background: none;
		border: 0;
		padding: 0;
		color: var(--accent, #0e7c66);
		cursor: pointer;
		font: inherit;
	}
	.flows {
		list-style: none;
		margin: 0;
		padding: 0;
		display: grid;
		gap: 8px;
	}
	.flows-row td {
		background: var(--surface-2, #fafafa);
	}
	.end {
		justify-content: flex-end;
	}
	/* A phone shows each period's closing balance; its money in and out is one tap away (the period's flows). */
	@media (max-width: 600px) {
		.bar-col,
		.io {
			display: none;
		}
	}
</style>
