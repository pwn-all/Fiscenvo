<script lang="ts">
	import { untrack } from 'svelte';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { get, post } from '#lib/api.ts';
	import { app, canWrite, errorText, fieldErrors, toast } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { dateIsRight } from '#lib/datecheck.ts';
	import { sumAmounts } from '#lib/calc.ts';
	import { date, money, num, today } from '#lib/format.ts';
	import { formatDuration, type ProjectDetail, type TimeEntry } from '#lib/projects.ts';
	import ProjectForm from '#lib/components/ProjectForm.svelte';
	import ProjectTimer from '#lib/components/ProjectTimer.svelte';
	import TimeEntryForm from '#lib/components/TimeEntryForm.svelte';
	import Field from '#lib/components/Field.svelte';
	import FxRate from '#lib/components/FxRate.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import LinkedFiles from '#lib/components/LinkedFiles.svelte';
	import CustomValues from '#lib/components/CustomValues.svelte';

	const cid = $derived(page.params.cid!);
	const id = $derived(page.params.id!);
	let p = $state<ProjectDetail | null>(null);
	let error = $state('');
	let editing = $state(false);
	let logging = $state(false);
	let entry = $state<TimeEntry | null>(null);
	let entryOpen = $state(false);
	let billing = $state(false);

	async function load() {
		try {
			p = await get<ProjectDetail>(`/api/companies/${cid}/projects/${id}`);
		} catch (e) {
			error = errorText(e);
		}
	}
	$effect(() => {
		void [cid, id];
		untrack(() => {
			p = null;
			load();
		});
	});

	const hourly = $derived(p?.billing === 'project_rate' || p?.billing === 'member_rate');
	const unbilled = $derived((p?.entries ?? []).filter((e) => e.billable && !e.invoice_id && !e.running_since));
	// Supplier credit notes lower the project's cost but are not re-billed.
	const openExpenses = $derived((p?.expenses ?? []).filter((e) => !e.invoice_id && !e.credit_note));
	const canBill = $derived(canWrite() && !!p?.customer_id && p.billing !== 'non_billable');
	const mine = (e: TimeEntry) => e.user_id === app.me?.user.id;
	const editable = (e: TimeEntry) => !e.invoice_id && !e.running_since && (mine(e) || canWrite());

	function saved(d: ProjectDetail) {
		editing = false;
		p = d;
		toast(t('pj.saved'));
	}

	// Invoice dialog state.
	let pickTime = $state<Record<string, boolean>>({});
	let pickExp = $state<Record<string, boolean>>({});
	let fixedAmount = $state('');
	let rate = $state('');
	let issueDate = $state(today());
	let billErrors = $state<Record<string, string>>({});
	let billError = $state('');
	let busy = $state(false);

	function openBilling() {
		pickTime = Object.fromEntries(unbilled.map((e) => [e.id, true]));
		pickExp = Object.fromEntries(openExpenses.map((e) => [e.id, false]));
		fixedAmount = p?.billing === 'fixed_fee' ? (p.figures.fee_remaining ?? '') : '';
		billErrors = {};
		billError = '';
		billing = true;
	}

	async function createInvoice(e: SubmitEvent) {
		e.preventDefault();
		if (!(await dateIsRight(issueDate))) return;
		busy = true;
		billError = '';
		try {
			const r = await post<{ invoice_id: string }>(`/api/companies/${cid}/projects/${id}/invoice`, {
				entry_ids: Object.keys(pickTime).filter((k) => pickTime[k]),
				entry_versions: Object.fromEntries(unbilled.filter((e) => pickTime[e.id]).map((e) => [e.id, e.updated_at])),
				expense_ids: Object.keys(pickExp).filter((k) => pickExp[k]),
				fixed_amount: Number(fixedAmount) <= 0 ? null : fixedAmount.trim(),
				exchange_rate: p?.currency !== 'AED' ? rate.trim() || null : null,
				issue_date: issueDate
			});
			goto(`/c/${cid}/invoices/${r.invoice_id}`);
		} catch (err) {
			billError = errorText(err);
			billErrors = fieldErrors(err);
			if (billErrors.entry_ids === 'missing_rate') billError = t('pj.missing_rate');
		} finally {
			busy = false;
		}
	}

	const nothingToBill = $derived(!unbilled.length && !openExpenses.length && p?.billing !== 'fixed_fee');
	const pct = (v: string | null) => Math.min(100, Number(v ?? 0));
</script>

<svelte:head><title>{p?.name ?? t('pj.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<a class="small back" href="/c/{cid}/projects"><Icon name="chevron" size={16} />{t('pj.back')}</a>
	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !p}
		<div class="stack">{#each [1, 2, 3] as i (i)}<div class="skeleton" style="height: 120px"></div>{/each}</div>
	{:else}
		<div class="page-head">
			<div class="stack tight">
				<h1>{p.name}</h1>
				<p class="muted small">
					{p.customer_name ?? t('pj.customer_none')} · {tc('pj.billing', p.billing)}{#if p.hourly_rate && hourly}{' · '}{money(p.hourly_rate, p.currency)}/h{/if}{#if p.code}{' · '}<span class="mono">{p.code}</span>{/if}
					{#if p.status !== 'active'}<span class="badge">{tc('pj.status', p.status)}</span>{/if}
					{#if p.rd}<span class="badge info" title={t('rd.approved_project')}>{t('rd.badge')} · <bdi>{p.rd.council_ref}</bdi></span>{/if}
				</p>
			</div>
			<div class="row">
				{#if p.status === 'active'}<button class="btn" onclick={() => (logging = true)}><Icon name="plus" size={18} />{t('pj.log_time')}</button>{/if}
				{#if canWrite()}<button class="btn" onclick={() => (editing = true)}><Icon name="edit" size={18} />{t('common.edit')}</button>{/if}
				{#if canBill}<button class="btn primary" onclick={openBilling}><Icon name="file" size={18} />{t('pj.invoice')}</button>{/if}
			</div>
		</div>

		{#if p.status === 'active'}<ProjectTimer {cid} projects={[{ id: p.id, name: p.name }]} projectId={p.id} onchange={load} />{/if}

		<div class="grid kpis">
			<div class="card kpi">
				<span class="muted small">{t('pj.revenue')}</span><span class="value">{money(p.figures.revenue)}</span>
				<span class="small muted">{Number(p.figures.draft) ? t('pj.on_drafts', { amount: money(p.figures.draft) }) : t('pj.revenue_hint')}</span>
			</div>
			<div class="card kpi">
				<span class="muted small">{t('pj.unbilled_work')}</span><span class="value">{money(p.figures.unbilled_time, p.currency)}</span>
				<span class="small muted">{t('pj.h', { n: num(p.figures.unbilled_hours, 2) })}{#if Number(p.figures.unbilled_expenses)}{' · '}{t('pj.expenses')} {money(p.figures.unbilled_expenses)}{/if}</span>
			</div>
			<div class="card kpi">
				<span class="muted small">{t('pj.costs')}</span><span class="value">{p.figures.stock_cost === null ? '—' : money(sumAmounts([p.figures.expenses, p.figures.time_cost, p.figures.stock_cost]))}</span>
				<span class="small muted">{t('pj.expenses')} {money(p.figures.expenses)} · {t('pj.time_cost')} {money(p.figures.time_cost)}{#if p.figures.stock_cost === null || Number(p.figures.stock_cost)}{' · '}{t('pj.stock_cost')} {p.figures.stock_cost === null ? '—' : money(p.figures.stock_cost)}{/if}</span>
			</div>
			<div class="card kpi">
				<span class="muted small">{t('pj.margin')}</span><span class="value" class:neg={Number(p.figures.margin) < 0}>{p.figures.margin === null ? '—' : money(p.figures.margin)}</span>
				<span class="small muted">{p.figures.margin === null ? t('pj.stock_hidden') : p.figures.margin_percent !== null ? `${num(p.figures.margin_percent, 1)}%` : '—'}</span>
			</div>
		</div>

		<section class="card stack budget">
			<h2>{t('pj.budget')}</h2>
			{#if !p.budget_hours && !p.budget_amount && !p.fixed_fee}<p class="small muted">{t('pj.no_budget')} · {t('pj.hours')}: {num(p.figures.hours, 2)}</p>{/if}
			{#if p.budget_hours}
				<div class="stack tiny">
					<span class="row between small"><span>{t('pj.hours')}</span><span>{t('pj.used_of', { used: num(p.figures.hours, 2), budget: t('pj.h', { n: num(p.budget_hours, 2) }) })}</span></span>
					<span class="bar" class:over={Number(p.figures.hours_used_percent) > 100}><span style="width: {pct(p.figures.hours_used_percent)}%"></span></span>
				</div>
			{/if}
			{#if p.budget_amount}
				<div class="stack tiny">
					<span class="row between small"><span>{t('pj.budget_amount')}</span><span>{t('pj.used_of', { used: p.figures.used_amount === null ? '—' : money(p.figures.used_amount), budget: money(p.budget_amount) })}</span></span>
					<span class="bar" class:over={Number(p.figures.amount_used_percent) > 100}><span style="width: {pct(p.figures.amount_used_percent)}%"></span></span>
					{#if p.currency !== 'AED'}
						<span class="small muted">{p.fx ? t('fx.used_at', { rate: p.fx.rate, source: t('fx.from', { source: p.fx.short, date: date(p.fx.rate_date) }) }) : t('fx.no_rate', { currency: p.currency })}</span>
					{/if}
				</div>
			{/if}
			{#if p.fixed_fee}<p class="small">{t('pj.fee_remaining', { amount: p.figures.fee_remaining === null ? '—' : money(p.figures.fee_remaining, p.currency) })}</p>{/if}
		</section>

		{#key p.updated_at}<CustomValues {cid} object="project" id={p.id} values={p.custom_fields} />{/key}

		<section class="card flush">
			<div class="card-title pad"><h2>{t('pj.entries')}</h2><span class="muted small">{t('pj.h', { n: num(p.figures.hours, 2) })}</span></div>
			{#if !p.entries.length}
				<p class="empty">{t('pj.no_entries')}</p>
			{:else}
				<ul class="list">
					{#each p.entries as e (e.id)}
						<li>
							<button type="button" class="list-item row-btn" disabled={!editable(e)} onclick={() => ((entry = e), (entryOpen = true))}>
								<span class="when small muted">{date(e.date)}</span>
								<span class="grow stack tiny">
									<span class="strong ellipsis" dir="auto">{[e.task, e.description].filter(Boolean).join(' · ') || p.name}</span>
									<span class="small muted">{e.user_name ?? ''}</span>
								</span>
								{#if e.running_since}<span class="badge accent">{t('pj.running')}</span>
								{:else if e.invoice_id}<span class="badge ok">{t('pj.billed')}</span>
								{:else if e.billable}<span class="badge info">{t('pj.unbilled')}</span>
								{:else if hourly}<span class="badge">{t('pj.not_billable')}</span>{/if}
								<span class="stack tiny end">
									<span class="num strong">{formatDuration(e.minutes)}</span>
									{#if e.billable && e.rate}<span class="small muted num">{money(e.value, p.currency)}</span>{/if}
								</span>
							</button>
						</li>
					{/each}
				</ul>
			{/if}
		</section>

		<div class="grid c2">
			<section class="card flush">
				<div class="card-title pad"><h2>{t('pj.project_expenses')}</h2><span class="muted small">{money(p.figures.expenses)}</span></div>
				{#if !p.expenses.length}
					<p class="small muted pad">{t('pj.no_expenses')}</p>
				{:else}
					<ul class="list">
						{#each p.expenses as x (x.id + (x.invoice_id ?? ''))}
							<li>
								<a class="list-item row-btn" href="/c/{cid}/expenses?open={x.id}">
									<span class="grow stack tiny"><span class="strong ellipsis" dir="auto">{x.supplier_name}</span><span class="small muted ellipsis" dir="auto">{date(x.date)} · {x.description}</span></span>
									{#if x.invoice_id}<span class="badge ok">{t('pj.billed')}</span>{/if}
									<span class="num">{money(x.net_aed)}</span>
								</a>
							</li>
						{/each}
					</ul>
				{/if}
			</section>
			<section class="card flush">
				<div class="card-title pad"><h2>{t('pj.invoices')}</h2></div>
				{#if !p.invoices.length}
					<p class="small muted pad">—</p>
				{:else}
					<ul class="list">
						{#each p.invoices as i (i.id)}
							<li>
								<a class="list-item row-btn" href="/c/{cid}/invoices/{i.id}">
									<span class="grow stack tiny"><span class="strong">{i.number ?? tc('status', i.status)}</span><span class="small muted">{date(i.issue_date)}</span></span>
									{#if i.status === 'draft'}<span class="badge">{tc('status', 'draft')}</span>{/if}
									<span class="num">{money(i.total, i.currency)}</span>
								</a>
							</li>
						{/each}
					</ul>
				{/if}
			</section>
		</div>
		<div class="files"><LinkedFiles {cid} kind="project" id={p.id} /></div>
	{/if}
</div>

{#if p}
	<Modal bind:open={editing} title={t('pj.edit')} wide>
		{#if editing}<ProjectForm {cid} project={p} members={p.team} onsaved={saved} oncancel={() => (editing = false)} />{/if}
	</Modal>
	<Modal bind:open={logging} title={t('pj.log_time')}>
		{#if logging}<TimeEntryForm {cid} projects={[{ id: p.id, name: p.name }]} projectId={p.id} {hourly} onsaved={() => ((logging = false), load())} />{/if}
	</Modal>
	<Modal bind:open={entryOpen} title={t('pj.edit_entry')}>
		{#if entryOpen && entry}<TimeEntryForm {cid} projects={[{ id: p.id, name: p.name }]} {entry} {hourly} onsaved={() => ((entryOpen = false), load())} />{/if}
	</Modal>
	<Modal bind:open={billing} title={t('pj.invoice')} wide>
		<form class="stack" onsubmit={createInvoice} novalidate>
			<p class="small muted">{t('pj.invoice_hint')}</p>
			{#if billError}<div class="alert danger" role="alert">{billError}</div>{/if}
			{#if nothingToBill}<p class="muted">{t('pj.nothing_to_bill')}</p>{/if}
			{#if unbilled.length && hourly}
				<fieldset class="stack tight">
					<legend class="label">{t('pj.invoice_time')}</legend>
					{#each unbilled as e (e.id)}
						<label class="check pick">
							<input type="checkbox" bind:checked={pickTime[e.id]} />
							<span class="grow">{date(e.date)} · {[e.task, e.description].filter(Boolean).join(' · ') || p.name}{e.user_name ? ` · ${e.user_name}` : ''}</span>
							<span class="num">{formatDuration(e.minutes)} · {e.rate == null ? t('pj.no_rate') : money(e.value, p.currency)}</span>
						</label>
					{/each}
				</fieldset>
			{/if}
			{#if openExpenses.length}
				<fieldset class="stack tight">
					<legend class="label">{t('pj.invoice_expenses')}</legend>
					{#each openExpenses as x (x.id)}
						<label class="check pick">
							<input type="checkbox" bind:checked={pickExp[x.id]} />
							<span class="grow">{date(x.date)} · {x.supplier_name} · {x.description}</span>
							<span class="num">{money(x.net_aed)}</span>
						</label>
					{/each}
				</fieldset>
			{/if}
			<div class="grid c2">
				{#if p.billing === 'fixed_fee'}<Field id="bill-fixed" label={t('pj.fixed_amount')} bind:value={fixedAmount} inputmode="decimal" dir="ltr" error={billErrors.fixed_amount} />{/if}
				{#if p.currency !== 'AED'}<FxRate {cid} id="bill-fx" label={t('ed.exchange_rate')} currency={p.currency} date={issueDate} bind:value={rate} error={billErrors.exchange_rate} />{/if}
				<Field id="bill-date" label={t('ed.issue_date')} type="date" bind:value={issueDate} error={billErrors.issue_date} />
			</div>
			<div class="row end">
				<button type="button" class="btn ghost" onclick={() => (billing = false)}>{t('common.cancel')}</button>
				<button class="btn primary" type="submit" disabled={busy || nothingToBill}>{t('pj.create_draft')}</button>
			</div>
		</form>
	</Modal>
{/if}

<style>
	.files {
		margin-block-start: var(--s2);
	}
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
	:global([dir='rtl']) .back :global(svg) {
		transform: none;
	}
	.page-head p .badge {
		margin-inline-start: 6px;
	}
	.kpis {
		margin-block-end: var(--s2);
	}
	.value.neg {
		color: var(--danger);
	}
	.budget,
	.card.flush {
		margin-block-end: var(--s2);
	}
	.pad {
		padding: var(--s2) var(--s2) 0;
	}
	p.pad {
		padding-block-end: var(--s2);
	}
	@media (min-width: 640px) {
		.pad {
			padding: var(--s3) 28px 0;
		}
		p.pad {
			padding-block-end: var(--s3);
		}
	}
	.bar {
		display: block;
		height: 10px;
		border-radius: 999px;
		background: var(--surface-2);
		overflow: hidden;
	}
	.bar > span {
		display: block;
		height: 100%;
		border-radius: 999px;
		background: var(--accent);
		transition: width 0.6s var(--ease);
	}
	.bar.over > span {
		background: var(--warn);
	}
	.stack.tiny {
		gap: 2px;
	}
	.row-btn {
		width: 100%;
		border: 0;
		background: none;
		font: inherit;
		color: inherit;
		text-align: start;
		text-decoration: none;
		cursor: pointer;
	}
	.row-btn:disabled {
		cursor: default;
		opacity: 1;
	}
	.row-btn:not(:disabled):hover {
		background: var(--surface-2);
		text-decoration: none;
	}
	.when {
		width: 88px;
		flex: none;
	}
	.ellipsis {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.end {
		align-items: flex-end;
		text-align: end;
		white-space: nowrap;
	}
	.pick {
		gap: var(--s1);
		align-items: center;
	}
	@media (max-width: 639px) {
		.when {
			display: none;
		}
	}
</style>
