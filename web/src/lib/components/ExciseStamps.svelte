<script lang="ts">
	// Digital tax stamps: the ranges applied to each batch, a search by serial, and (owners and admins) the
	// one-off permission for a draft document to go out without enough stamps recorded.
	import { onMount } from 'svelte';
	import { downloadBlob, get, getBlob, post } from '#lib/api.ts';
	import { latest } from '#lib/latest.ts';
	import { canWrite, fieldErrors, isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { date, dateTime, money, num, today } from '#lib/format.ts';
	import { isDate, isDecimal } from '#lib/validators.ts';
	import type { InvoiceSummary } from '#lib/types.ts';
	import type { Item, ItemDetail } from '#lib/items.ts';
	import type { Transfer } from '#lib/inventory.ts';
	import type { StampOverride, StampRange } from '#lib/excise.ts';
	import Field from './Field.svelte';
	import Picker from './Picker.svelte';
	import Icon from './Icon.svelte';

	let { cid }: { cid: string } = $props();
	const base = $derived(`/api/companies/${cid}/excise/stamps`);

	let ranges = $state<StampRange[]>([]);
	let overrides = $state<StampOverride[]>([]);
	let goods = $state<Item[]>([]);
	let q = $state('');
	let loading = $state(true);
	let busy = $state(false);
	let adding = $state(false);
	let f = $state({ item_id: '', movement_id: '', first: '', last: '', order_ref: '', date: today(), cost: '', notes: '' });
	let errs = $state<Record<string, string>>({});
	let batches = $state<{ value: string; label: string; hint?: string }[]>([]);
	let docs = $state<{ value: string; label: string; hint?: string }[]>([]);
	let o = $state({ source_id: '', reason: '' });
	let oErrs = $state<Record<string, string>>({});

	const last = latest();
	async function load() {
		loading = true;
		try {
			const r = await last(get<{ ranges: StampRange[]; overrides: StampOverride[] }>(`${base}${q.trim() ? `?q=${encodeURIComponent(q.trim())}` : ''}`));
			ranges = r.ranges;
			overrides = r.overrides;
		} catch (e) {
			toastError(e);
		} finally {
			loading = false;
		}
	}

	onMount(async () => {
		load();
		goods = (await get<Item[]>(`/api/companies/${cid}/items`).catch(() => [] as Item[])).filter((i) => i.excise?.stamps);
		if (isAdmin()) {
			const [invoices, transfers] = await Promise.all([
				get<InvoiceSummary[]>(`/api/companies/${cid}/invoices?kind=invoice`).catch(() => [] as InvoiceSummary[]),
				get<Transfer[]>(`/api/companies/${cid}/stock/transfers`).catch(() => [] as Transfer[])
			]);
			docs = [
				...invoices.filter((i) => i.status === 'draft').map((i) => ({ value: i.id, label: i.customer_name || '—', hint: `${date(i.issue_date)} · ${money(i.total)}` })),
				...transfers.filter((x) => x.status === 'draft').map((x) => ({ value: x.id, label: t('ex.transfer', { number: x.number }) }))
			];
		}
	});

	async function pickItem(id: string) {
		f.item_id = id;
		f.movement_id = '';
		batches = [];
		try {
			const d = await get<ItemDetail>(`/api/companies/${cid}/items/${id}`);
			batches = d.movements
				.filter((m) => m.kind === 'receipt' || m.kind === 'opening')
				.map((m) => ({ value: m.source_id, label: `${date(m.date)} · ${num(m.quantity)}`, hint: m.reference || undefined }));
		} catch {
			/* the batch is optional */
		}
	}

	async function record(e: SubmitEvent) {
		e.preventDefault();
		const v: Record<string, string> = {};
		if (!f.item_id) v.item_id = 'required';
		if (!f.first.trim()) v.first = 'required';
		if (!f.last.trim()) v.last = 'required';
		if (!isDate(f.date)) v.date = 'invalid_date';
		if (f.cost.trim() && !isDecimal(f.cost, 2)) v.cost = 'invalid_decimal';
		errs = v;
		if (Object.keys(v).length) return;
		busy = true;
		try {
			await post(base, {
				item_id: f.item_id,
				movement_id: f.movement_id || undefined,
				first: f.first.trim(),
				last: f.last.trim(),
				order_ref: f.order_ref.trim() || undefined,
				date: f.date,
				cost: f.cost.trim() || undefined,
				notes: f.notes.trim() || undefined
			});
			toast(t('ex.stamps_saved'));
			adding = false;
			f = { item_id: '', movement_id: '', first: '', last: '', order_ref: '', date: today(), cost: '', notes: '' };
			await load();
		} catch (err) {
			errs = fieldErrors(err);
			toastError(err);
		} finally {
			busy = false;
		}
	}

	async function allow(e: SubmitEvent) {
		e.preventDefault();
		oErrs = {};
		if (!o.source_id) oErrs.source_id = 'required';
		if (o.reason.trim().length < 5) oErrs.reason = o.reason.trim() ? 'too_short' : 'required';
		if (Object.keys(oErrs).length) return;
		busy = true;
		try {
			await post(`${base}/override`, { source_id: o.source_id, reason: o.reason.trim() });
			toast(t('ex.override_saved'));
			o = { source_id: '', reason: '' };
			await load();
		} catch (err) {
			oErrs = fieldErrors(err);
			toastError(err);
		} finally {
			busy = false;
		}
	}

	async function exportAs(format: 'csv' | 'xlsx' | 'pdf') {
		try {
			downloadBlob(await getBlob(`${base}?format=${format}`), `digital-tax-stamps-${today()}.${format}`);
		} catch (e) {
			toastError(e);
		}
	}

	const docName = (id: string) => docs.find((d) => d.value === id)?.label ?? id.slice(0, 8);
</script>

<section class="card stack">
	<div class="row between">
		<div class="stack tight">
			<div class="row"><Icon name="shield" size={22} /><h2>{t('ex.stamps_title')}</h2></div>
			<p class="small muted">{t('ex.stamps_sub')}</p>
		</div>
		{#if canWrite() && goods.length && !adding}
			<button type="button" class="btn primary" onclick={() => (adding = true)}><Icon name="plus" size={18} />{t('ex.stamps_record')}</button>
		{/if}
	</div>

	{#if !goods.length && !loading}<p class="small muted">{t('ex.stamps_no_items')}</p>{/if}

	{#if adding}
		<form class="card inset stack" onsubmit={record} novalidate>
			<div class="grid c2">
				<Picker id="st-item" label={t('ex.stamps_item')} value={f.item_id} options={goods.map((i) => ({ value: i.id, label: i.name, hint: i.sku ?? undefined }))} onchange={pickItem} error={errs.item_id} />
				<Picker id="st-batch" field="movement_id" label={t('ex.stamps_batch')} bind:value={f.movement_id} options={[{ value: '', label: t('common.none') }, ...batches]} hint={t('ex.stamps_batch_hint')} error={errs.movement_id} />
				<Field id="st-first" label={t('ex.stamps_first')} bind:value={f.first} dir="ltr" maxlength={40} error={errs.first} />
				<Field id="st-last" label={t('ex.stamps_last')} bind:value={f.last} dir="ltr" maxlength={40} error={errs.last} />
				<Field id="st-order" label={t('ex.stamps_order')} bind:value={f.order_ref} optional dir="ltr" maxlength={50} error={errs.order_ref} />
				<Field id="st-date" label={t('ex.stamps_date')} type="date" bind:value={f.date} error={errs.date} />
				<Field id="st-cost" label={t('ex.stamps_cost')} bind:value={f.cost} optional inputmode="decimal" dir="ltr" hint={t('ex.stamps_cost_hint')} error={errs.cost} />
				<Field id="st-notes" label={t('ex.stamps_notes')} bind:value={f.notes} optional maxlength={500} error={errs.notes} />
			</div>
			<div class="row end">
				<button type="button" class="btn" onclick={() => (adding = false)}>{t('common.cancel')}</button>
				<button type="submit" class="btn primary" disabled={busy}>{busy ? t('common.loading') : t('common.save')}</button>
			</div>
		</form>
	{/if}

	<form
		class="row search"
		role="search"
		onsubmit={(e) => {
			e.preventDefault();
			load();
		}}
	>
		<input class="grow" type="search" aria-label={t('ex.stamps_search')} placeholder={t('ex.stamps_search')} bind:value={q} dir="ltr" />
		<button type="submit" class="btn"><Icon name="search" size={18} />{t('common.search')}</button>
		{#each ['csv', 'xlsx', 'pdf'] as const as fmt (fmt)}
			<button type="button" class="btn sm ghost" onclick={() => exportAs(fmt)}><Icon name="download" size={16} />{fmt.toUpperCase()}</button>
		{/each}
	</form>

	{#if loading}
		<div class="skeleton" style="height: 80px"></div>
	{:else if ranges.length}
		<div class="table-wrap">
			<table class="table">
				<thead>
					<tr>
						<th>{t('ex.col_item')}</th>
						<th>{t('ex.col_range')}</th>
						<th class="num">{t('ex.col_qty')}</th>
						<th>{t('ex.col_order')}</th>
						<th>{t('ex.col_date')}</th>
						<th class="num">{t('ex.col_cost')}</th>
					</tr>
				</thead>
				<tbody>
					{#each ranges as r (r.id)}
						<tr>
							<td>{r.item_name}{#if r.notes}<span class="block small muted">{r.notes}</span>{/if}</td>
							<td class="mono" dir="ltr">{r.first} – {r.last}</td>
							<td class="num">{num(r.quantity)}</td>
							<td class="mono" dir="ltr">{r.order_ref ?? '—'}</td>
							<td>{date(r.date)}</td>
							<td class="num">{r.cost ? money(r.cost) : '—'}</td>
						</tr>
					{/each}
				</tbody>
			</table>
		</div>
	{:else}
		<p class="muted small">{t('ex.stamps_none')}</p>
	{/if}
</section>

{#if isAdmin()}
	<section class="card stack">
		<div class="stack tight">
			<h2>{t('ex.override_title')}</h2>
			<p class="small muted">{t('ex.override_sub')}</p>
		</div>
		{#if docs.length}
			<form class="stack" onsubmit={allow} novalidate>
				<Picker id="ov-doc" field="source_id" label={t('ex.override_doc')} bind:value={o.source_id} options={docs} error={oErrs.source_id} />
				<Field id="ov-reason" label={t('ex.override_reason')} type="textarea" rows={2} bind:value={o.reason} maxlength={500} error={oErrs.reason} />
				<div class="row end"><button type="submit" class="btn" disabled={busy}>{t('ex.override_save')}</button></div>
			</form>
		{:else}
			<p class="small muted">{t('ex.override_none')}</p>
		{/if}
		{#if overrides.length}
			<h3 class="h3">{t('ex.overrides')}</h3>
			<ul class="list">
				{#each overrides as x (x.id)}
					<li class="stack tight item">
						<span class="strong">{docName(x.source_id)}</span>
						<span class="small">{x.reason}</span>
						<span class="small muted">{t('ex.override_by', { name: x.by, date: dateTime(x.at) })}</span>
					</li>
				{/each}
			</ul>
		{/if}
	</section>
{/if}

<style>
	.search {
		gap: var(--s1);
		flex-wrap: wrap;
	}
	.search input {
		min-width: 12rem;
		min-height: 40px;
	}
	.block {
		display: block;
	}
	.h3 {
		font-size: 1rem;
		margin: 0;
	}
	.item {
		padding-block: var(--s1);
	}
</style>
