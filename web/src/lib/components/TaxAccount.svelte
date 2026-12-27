<script lang="ts">
	// The FTA account (docs/TAX-FILING.md "FTA account"): what each filed return and disclosure owes, payments and
	// penalties, credits with their offset and refund deadlines, and refunds. Owners and admins record entries.
	import { onMount } from 'svelte';
	import { del, get, post } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { errorText, fieldErrors, isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { decimalInput } from '#lib/calc.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { dateIsRight } from '#lib/datecheck.ts';
	import { date, money } from '#lib/format.ts';
	import { uaeToday } from '#lib/dates.ts';
	import type { TaxAccount, TaxKind } from '#lib/types.ts';
	import Field from './Field.svelte';
	import Modal from './Modal.svelte';
	import Icon from './Icon.svelte';

	let { cid }: { cid: string } = $props();
	const url = $derived(`/api/companies/${cid}/tax-account`);
	let acc = $state<TaxAccount | null>(null);
	let open = $state(false);
	let busy = $state(false);
	let errors = $state<Record<string, string>>({});
	let failed = $state('');
	const ENTRIES = ['payment', 'penalty', 'opening', 'offset', 'refund_requested', 'refund_decided', 'refund_paid'];
	const KINDS: TaxKind[] = ['vat', 'excise', 'ct'];
	let form = $state({ entry: 'payment', kind: 'vat' as TaxKind, target: '', refund_id: '', on_date: uaeToday(), amount: '', reference: '', origin_end: '', arose_on: '', authority_decision: false });

	onMount(load);
	async function load() {
		failed = '';
		acc = await get<TaxAccount>(url).catch((e) => {
			failed = errorText(e);
			return acc;
		});
	}

	const kindLabel = (k: string) => (k === 'vat' ? t('tx.vat_return') : k === 'excise' ? t('tx.excise_return') : t('tx.ct_return'));
	const period = (start: string | null, end: string) => (start ? t('tx.period', { from: date(start), to: date(end) }) : t('fa.origin') + ' ' + date(end));
	// What a payment or a penalty can be for: the returns and disclosures of the tax chosen. Disclosures of one period
	// are told apart by their FTA reference, when their tax is due and what is left of it, else by the random end of
	// their identifier (its start is a timestamp disclosures made within a minute share).
	const targets = $derived.by(() => {
		const list = (acc?.obligations ?? [])
			.filter((o) => o.kind === form.kind)
			.map((o) => ({
				value: o.disclosure_id ? `d:${o.disclosure_id}` : `p:${o.period_start}`,
				label: o.disclosure_id
					? `${t('fa.disclosure')}${o.reference ? ` ${o.reference}` : ''} · ${period(o.period_start, o.period_end)} · ${t('fa.due')} ${date(o.due)} · ${money(o.outstanding)}`
					: period(o.period_start, o.period_end)
			}));
		return list.map((x) => (list.some((y) => y !== x && y.label === x.label) ? { ...x, label: `${x.label} · ${x.value.slice(-8)}` } : x));
	});
	const refunds = $derived((acc?.refunds ?? []).filter((r) => r.kind === form.kind).map((r) => ({ value: r.id, label: `${date(r.submitted_on)} · ${money(r.amount)}${r.reference ? ' · ' + r.reference : ''}` })));

	function start(entry = 'payment', kind: TaxKind = 'vat', target = '') {
		form = { entry, kind, target, refund_id: '', on_date: uaeToday(), amount: '', reference: '', origin_end: '', arose_on: '', authority_decision: false };
		errors = {};
		open = true;
	}

	async function record() {
		if (!(await dateIsRight(form.on_date))) return;
		busy = true;
		errors = {};
		const f = form;
		const body: Record<string, unknown> = { entry: f.entry, kind: f.kind, on_date: f.on_date, amount: decimalInput(f.amount.trim() || '0').trim(), reference: f.reference.trim() || undefined };
		if (f.entry === 'payment' || f.entry === 'penalty') {
			if (f.target.startsWith('d:')) body.disclosure_id = f.target.slice(2);
			else body.period_start = f.target.slice(2) || undefined;
		}
		if (f.entry === 'opening') {
			body.origin_end = f.origin_end || undefined;
			body.arose_on = f.arose_on || undefined;
			body.authority_decision = f.authority_decision;
		}
		if (f.entry === 'refund_decided' || f.entry === 'refund_paid') body.refund_id = f.refund_id || undefined;
		try {
			acc = await post<TaxAccount>(`${url}/entries`, body);
			open = false;
			toast(t('fa.recorded'));
		} catch (e) {
			errors = fieldErrors(e);
			if (!Object.keys(errors).length) toastError(e);
		} finally {
			busy = false;
		}
	}

	async function remove(id: string) {
		if (!(await ask({ title: t('ftaa.remove'), danger: true }))) return;
		try {
			acc = await del<TaxAccount>(`${url}/entries/${id}`);
			toast(t('fa.removed'));
		} catch (e) {
			toastError(e);
		}
	}
	const tone = { paid: 'ok', unpaid: 'warn', overdue: 'danger', available: 'ok', expiring: 'warn', lapsed: 'danger', used: '' } as const;
</script>

{#if !acc && failed}
	<div class="alert danger row between wrap" role="alert">{failed}<button class="btn sm" onclick={load}>{t('common.retry')}</button></div>
{:else if !acc}
	<div class="skeleton" style="height: 240px"></div>
{:else}
	<section class="card stack">
		<div class="row between wrap">
			<div class="stack tight grow">
				<h2>{t('fa.title')}</h2>
				<p class="small muted">{t('ftaa.hint')}</p>
			</div>
			{#if isAdmin()}<button class="btn primary" onclick={() => start()}><Icon name="plus" size={18} />{t('fa.record')}</button>{/if}
		</div>
		<div class="totals">
			{#each KINDS as k (k)}
				{@const refundable = acc.refundable?.[k] ?? acc.available[k]}
				{#if Number(acc.outstanding[k]) || Number(refundable) || acc.obligations.some((o) => o.kind === k)}
					<div class="total">
						<span class="small muted">{kindLabel(k)}</span>
						<span class="strong">{t('fa.outstanding')}: {money(acc.outstanding[k])}</span>
						<span class="small">{t('fa.available')}: {money(acc.available[k])}</span>
						{#if Number(refundable) !== Number(acc.available[k])}
							<span class="small">{t('fa.refundable')}: {money(refundable)}</span>
						{/if}
					</div>
				{/if}
			{/each}
		</div>
	</section>

	<section class="card flush">
		<div class="card-title pad"><h2>{t('fa.returns')}</h2></div>
		{#if acc.obligations.length}
			<div class="table-wrap">
				<table class="table">
					<thead>
						<tr>
							<th>{t('fa.period')}</th>
							<th>{t('fa.due')}</th>
							<th class="num">{t('fa.assessed')}</th>
							<th class="num">{t('fa.paid')}</th>
							<th class="num">{t('fa.offset')}</th>
							<th class="num">{t('fa.outstanding')}</th>
							<th class="num" title={t('fa.estimate_hint')}>{t('fa.estimate')}</th>
							<th></th>
						</tr>
					</thead>
					<tbody>
						{#each [...acc.obligations].reverse() as o (o.id)}
							<tr>
								<td>
									<span class="cell-line">{kindLabel(o.kind)}{o.disclosure_id ? ` · ${t('fa.disclosure')}` : ''}</span>
									{#if o.disclosure_id}
										<a class="small" href="/c/{cid}/tax/disclosures/{o.disclosure_id}">{period(o.period_start, o.period_end)}</a>
									{:else if o.period_start}
										<a class="small" href="/c/{cid}/tax/{o.kind}/{o.period_start}">{period(o.period_start, o.period_end)}</a>
									{/if}
								</td>
								<td class="nowrap">{date(o.due)}</td>
								<td class="num nowrap">{money(o.assessed)}</td>
								<td class="num nowrap">{money(o.paid)}</td>
								<td class="num nowrap">{money(o.offset)}</td>
								<td class="num nowrap strong">{money(o.outstanding)}{#if Number(o.penalties)}<span class="small muted block">{t('fa.penalties')}: {money(o.penalties)}</span>{/if}</td>
								<td class="num nowrap">{o.penalty_estimate !== null ? money(o.penalty_estimate) : Number(o.assessed) > 0 ? t('fa.estimate_none') : '—'}</td>
								<td><span class="badge {tone[o.state]}">{tc('fa.state', o.state)}</span></td>
							</tr>
						{/each}
					</tbody>
				</table>
			</div>
		{:else}
			<p class="muted pad-b">{t('fa.none')}</p>
		{/if}
	</section>

	<section class="card flush">
		<div class="card-title pad"><h2>{t('fa.credits')}</h2></div>
		{#if acc.lots.length}
			<div class="table-wrap">
				<table class="table">
					<thead>
						<tr>
							<th>{t('fa.origin')}</th>
							<th class="num">{t('fa.amount')}</th>
							<th class="num">{t('fa.used')}</th>
							<th class="num">{t('fa.refunded')}</th>
							<th class="num">{t('fa.remaining')}</th>
							<th>{t('fa.expires')}</th>
							<th></th>
						</tr>
					</thead>
					<tbody>
						{#each acc.lots as l (l.id)}
							<tr>
								<td><span class="cell-line">{kindLabel(l.kind)}</span><span class="cell-line small muted">{tc('fa.src', l.source)} · {date(l.origin_end)}</span></td>
								<td class="num nowrap">{money(l.amount)}</td>
								<td class="num nowrap">{money(l.offset)}</td>
								<td class="num nowrap">{money(l.refunded)}</td>
								<td class="num nowrap strong">{money(l.state === 'lapsed' ? l.lapsed : l.remaining)}</td>
								<td class="nowrap">
									{date(l.expires_on)}
									{#if l.refund_by && l.expires_on !== l.refund_by}
										<span class="cell-line small">{t('fa.refund_by', { date: date(l.refund_by) })}</span>
									{/if}
								</td>
								<td><span class="badge {tone[l.state]}">{tc('fa.lot', l.state)}</span></td>
							</tr>
						{/each}
					</tbody>
				</table>
			</div>
		{:else}
			<p class="muted pad-b">{t('fa.credits_none')}</p>
		{/if}
	</section>

	<section class="card flush">
		<div class="card-title pad"><h2>{t('fa.refunds')}</h2></div>
		{#if acc.refunds.length}
			<ul class="list">
				{#each acc.refunds as r (r.id)}
					<li class="list-item row between wrap">
						<span class="stack tight">
							<span class="strong">{kindLabel(r.kind)} · {money(r.amount)}</span>
							<span class="small muted">
								{t('fa.submitted')} {date(r.submitted_on)}{r.reference ? ` · ${r.reference}` : ''}
								{#if r.decided_on}{' · '}{t('fa.decided')} {date(r.decided_on)} ({t('fa.approved')} {money(r.approved ?? '0')}){/if}
								{#if r.paid_on}{' · '}{t('fa.paid')} {date(r.paid_on)}{/if}
							</span>
						</span>
						<span class="badge {r.status === 'paid' ? 'ok' : ''}">{tc('fa.rst', r.status)}</span>
					</li>
				{/each}
			</ul>
		{:else}
			<p class="muted pad-b">{t('fa.refunds_none')}</p>
		{/if}
	</section>

	{#if acc.entries.length}
		<section class="card flush">
			<div class="card-title pad"><h2>{t('fa.entries')}</h2></div>
			<ul class="list">
				{#each [...acc.entries].reverse() as e (e.id)}
					<li class="list-item row between wrap">
						<span class="stack tight grow">
							<span>{tc('fa.e', e.entry)} · {money(e.amount)}</span>
							<span class="small muted">{date(e.on_date)} · {kindLabel(e.kind)}{e.period_start ? ` · ${date(e.period_start)}` : ''}{e.reference ? ` · ${e.reference}` : ''}</span>
						</span>
						{#if isAdmin() && e.entry !== 'assessed' && !e.bank_tx_id}
							<button class="btn ghost sm" onclick={() => remove(e.id)}>{t('ftaa.remove')}</button>
						{/if}
					</li>
				{/each}
			</ul>
		</section>
	{/if}
{/if}

<Modal bind:open title={t('fa.record_title')}>
	<div class="stack">
		<Field id="fa-entry" label={t('fa.entry')} bind:value={form.entry} options={ENTRIES.map((e) => ({ value: e, label: tc('fa.e', e) }))} error={errors.entry} />
		<!-- What it is for belongs to the tax chosen: a VAT period or refund is never sent with Corporate Tax. -->
		<Field id="fa-kind" label={t('fa.kind')} bind:value={form.kind} options={KINDS.map((k) => ({ value: k, label: kindLabel(k) }))} error={errors.kind} oninput={() => ((form.target = ''), (form.refund_id = ''))} />
		{#if form.entry === 'payment' || form.entry === 'penalty'}
			<Field id="fa-for" field={form.target.startsWith('d:') ? 'disclosure_id' : 'period_start'} label={t('fa.for')} bind:value={form.target} options={[{ value: '', label: '—' }, ...targets]} error={errors.period_start ?? errors.disclosure_id} />
		{/if}
		{#if form.entry === 'refund_decided' || form.entry === 'refund_paid'}
			<Field id="fa-refund" label={t('fa.refund')} bind:value={form.refund_id} options={[{ value: '', label: '—' }, ...refunds]} error={errors.refund_id} />
		{/if}
		{#if form.entry === 'opening'}
			<Field id="fa-origin" label={t('fa.origin_end')} type="date" bind:value={form.origin_end} error={errors.origin_end} />
			<Field id="fa-arose" label={t('fa.arose_on')} type="date" bind:value={form.arose_on} error={errors.arose_on} />
			<label class="row"><input type="checkbox" bind:checked={form.authority_decision} />{t('fa.authority_decision')}</label>
			<p class="small muted">{t('fa.origin_hint')}</p>
		{/if}
		<div class="grid c2">
			<Field id="fa-date" label={t('fa.date')} type="date" bind:value={form.on_date} error={errors.on_date} />
			<Field id="fa-amount" label={t('fa.amount')} bind:value={form.amount} inputmode="decimal" error={errors.amount} />
		</div>
		<Field id="fa-ref" label={t('fa.reference')} bind:value={form.reference} optional maxlength={60} dir="ltr" error={errors.reference} />
		{#if form.entry === 'payment'}<p class="small muted">{t('fa.bank_line_hint')}</p>{/if}
		<div class="row end">
			<button class="btn" onclick={() => (open = false)}>{t('common.cancel')}</button>
			<button class="btn primary" onclick={record} disabled={busy}>{busy ? t('common.loading') : t('fa.record')}</button>
		</div>
	</div>
</Modal>

<style>
	.cell-line {
		display: block;
	}
	.nowrap {
		white-space: nowrap;
	}
	.totals {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(180px, 1fr));
		gap: var(--s2);
	}
	.total {
		display: flex;
		flex-direction: column;
		gap: 2px;
		padding: var(--s2);
		border-radius: var(--radius);
		background: var(--surface-2);
	}
	.pad {
		padding: var(--s2) var(--s2) 0;
		margin-block-end: var(--s1);
	}
	.pad-b {
		padding: 0 var(--s2) var(--s2);
	}
	.wrap {
		flex-wrap: wrap;
		gap: var(--s2);
	}
	@media (min-width: 640px) {
		.pad {
			padding: var(--s3) var(--s3) 0;
		}
		.pad-b {
			padding: 0 var(--s3) var(--s3);
		}
	}
</style>
