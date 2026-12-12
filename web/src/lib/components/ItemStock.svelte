<script lang="ts">
	// Stock of one item: figures, movement history, and forms to receive or adjust stock.
	import { onMount } from 'svelte';
	import { downloadBlob, get, getBlob, post } from '#lib/api.ts';
	import { canWrite, errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money, num, today } from '#lib/format.ts';
	import { clean, isDate, isDecimal, length } from '#lib/validators.ts';
	import type { Expense } from '#lib/types.ts';
	import type { ItemDetail } from '#lib/items.ts';
	import { locName, type Locations } from '#lib/inventory.ts';
	import { ADJUSTMENT_EVENTS, RECEIPT_EVENTS } from '#lib/excise.ts';
	import Field from './Field.svelte';
	import Picker from './Picker.svelte';
	import Icon from './Icon.svelte';

	let { cid, item, onchange }: { cid: string; item: ItemDetail; onchange: (i: ItemDetail) => void } = $props();

	type Mode = 'receipt' | 'adjustment' | 'opening' | null;
	let mode = $state<Mode>(null);
	let f = $state({ date: today(), quantity: '', unit_cost: '', expense_id: '', reason: '', location_id: '', excise: '', permit_no: '' });
	let errors = $state<Record<string, string>>({});
	let error = $state('');
	let busy = $state(false);
	let expenses = $state<Expense[]>([]);
	let locs = $state<Locations | null>(null);
	// History filter: one location's movements with that location's balance.
	let at = $state('');

	onMount(() => {
		get<Locations>(`/api/companies/${cid}/stock/locations`).then((l) => (locs = l), () => {});
	});
	const many = $derived((locs?.locations.length ?? 0) > 1);
	const where = (id: string) => (locs ? locName(locs.locations, id, t('stk.main')) : '');
	const shown = $derived(item.movements.filter((m) => !at || m.location_id === at));

	async function exportAs(format: 'csv' | 'xlsx' | 'pdf') {
		const q = new URLSearchParams({ format });
		if (at) q.set('location', at);
		try {
			downloadBlob(await getBlob(`/api/companies/${cid}/items/${item.id}/movements?${q}`), `stock-movements-${today()}.${format}`);
		} catch (e) {
			toastError(e);
		}
	}

	async function open(m: Exclude<Mode, null>) {
		mode = m;
		errors = {};
		error = '';
		f = {
			date: today(),
			quantity: '',
			unit_cost: item.cost ?? item.stock?.average ?? '',
			expense_id: '',
			reason: '',
			location_id: locs?.default_location_id ?? '',
			excise: '',
			permit_no: ''
		};
		if (m === 'receipt' && !expenses.length) {
			try {
				expenses = (await get<Expense[]>(`/api/companies/${cid}/expenses`)).slice(0, 50);
			} catch {
				/* linking a bill is optional */
			}
		}
	}

	function validate() {
		const signed = mode === 'adjustment';
		return clean({
			date: isDate(f.date) ? null : 'invalid_date',
			quantity: !f.quantity.trim() ? 'required' : isDecimal(f.quantity, 4, signed) && Number(f.quantity) !== 0 && (signed || Number(f.quantity) > 0) ? null : 'invalid_decimal',
			unit_cost: signed ? null : !f.unit_cost.trim() ? 'required' : isDecimal(f.unit_cost, 4) ? null : 'invalid_decimal',
			reason: signed ? length(f.reason, 1, 500) : null,
			excise: signed && f.excise && Number(f.quantity) >= 0 ? 'invalid' : null
		});
	}

	async function submit(e: SubmitEvent) {
		e.preventDefault();
		errors = validate();
		if (Object.keys(errors).length) return;
		busy = true;
		error = '';
		try {
			const body = {
				kind: mode,
				date: f.date,
				quantity: f.quantity.trim(),
				unit_cost: mode === 'adjustment' ? undefined : f.unit_cost.trim(),
				expense_id: mode === 'receipt' && f.expense_id ? f.expense_id : undefined,
				reason: f.reason.trim() || undefined,
				location_id: f.location_id || undefined,
				excise: item.excise && mode !== 'opening' ? f.excise || undefined : undefined,
				permit_no: item.excise && f.excise === 'import' ? f.permit_no.trim() || undefined : undefined
			};
			onchange(await post<ItemDetail>(`/api/companies/${cid}/items/${item.id}/movements`, body));
			toast(t('items.recorded'));
			mode = null;
		} catch (err) {
			error = errorText(err);
			errors = fieldErrors(err);
		} finally {
			busy = false;
		}
	}

	// Excise goods: what the movement is for excise (docs/EXCISE.md "Taxable events").
	const exciseOpts = $derived(
		mode === 'receipt'
			? [{ value: '', label: t('ex.ev.purchase'), hint: t('ex.evh.purchase') }, ...RECEIPT_EVENTS.map((e) => ({ value: e, label: tc('ex.ev', e), hint: tc('ex.evh', e) }))]
			: [{ value: '', label: t('ex.ev.other'), hint: t('ex.evh.other') }, ...ADJUSTMENT_EVENTS.map((e) => ({ value: e, label: tc('ex.ev', e), hint: tc('ex.evh', e) }))]
	);

	const docLink = (m: ItemDetail['movements'][number]) =>
		m.kind === 'sale' || m.kind === 'return'
			? `/c/${cid}/invoices/${m.source_id}`
			: m.kind === 'delivery'
				? `/c/${cid}/deliveries/${m.source_id}`
			: m.kind === 'transfer'
				? `/c/${cid}/inventory?tab=transfers&open=${m.source_id}`
				: null;
</script>

<div class="stack loose">
	{#if item.stock}
		<div class="figures">
			<div class="fig"><span class="small muted">{t('items.on_hand')}</span><span class="big" class:low={item.stock.low}>{num(item.stock.on_hand)}</span><span class="small muted">{tc('unit', item.unit_code)}</span></div>
			{#if Number(item.stock.reserved ?? 0) > 0}
				<div class="fig"><span class="small muted">{t('so.reserved')}</span><span class="big">{num(item.stock.reserved ?? '0')}</span><span class="small muted">{t('so.on_orders')}</span></div>
				<div class="fig"><span class="small muted">{t('so.available')}</span><span class="big" class:low={Number(item.stock.available) < 0}>{num(item.stock.available ?? '0')}</span><span class="small muted">{tc('unit', item.unit_code)}</span></div>
			{/if}
			<div class="fig"><span class="small muted">{t('items.average')}</span><span class="big">{money(item.stock.average)}</span></div>
			<div class="fig"><span class="small muted">{t('items.stock_value')}</span><span class="big">{money(item.stock.value)}</span></div>
		</div>
		{#if many}
			<div class="row places" aria-label={t('stk.by_location')}>
				{#each locs!.locations.filter((l) => item.stock!.locations[l.id] && Number(item.stock!.locations[l.id]) !== 0) as l (l.id)}
					<span class="chip">{where(l.id)} · <strong>{num(item.stock.locations[l.id]!)}</strong></span>
				{/each}
				{#if Number(item.stock.in_transit) !== 0}<span class="chip">{t('stk.in_transit')} · <strong>{num(item.stock.in_transit)}</strong></span>{/if}
			</div>
		{/if}
		{#if item.stock.low}<div class="alert warn" role="status"><Icon name="alert" size={16} /> {t('items.low')}{#if !item.reorder?.length} · {t('items.reorder_level')}: {num(item.reorder_level ?? '0')}{/if}</div>{/if}
	{/if}

	{#if canWrite()}
		<div class="row">
			<button type="button" class="btn sm" class:primary={mode === 'receipt'} onclick={() => open('receipt')}><Icon name="plus" size={16} />{t('items.receive')}</button>
			<button type="button" class="btn sm" class:primary={mode === 'adjustment'} onclick={() => open('adjustment')}>{t('items.adjust')}</button>
			{#if !item.movements.length}
				<button type="button" class="btn sm ghost" class:primary={mode === 'opening'} onclick={() => open('opening')}>{t('items.opening')}</button>
			{/if}
		</div>
	{/if}

	{#if mode}
		<form class="card inset stack" onsubmit={submit} novalidate>
			{#if error}<div class="alert danger" role="alert">{error}</div>{/if}
			<div class="grid c3">
				<Field id="mv-date" label={t('items.date')} type="date" bind:value={f.date} error={errors.date} />
				<Field
					id="mv-qty"
					label={t('items.quantity')}
					bind:value={f.quantity}
					inputmode="decimal"
					dir="ltr"
					hint={mode === 'adjustment' ? t('items.quantity_signed_hint') : undefined}
					error={errors.quantity}
				/>
				{#if mode !== 'adjustment'}
					<Field id="mv-cost" label={t('items.unit_cost')} bind:value={f.unit_cost} inputmode="decimal" dir="ltr" error={errors.unit_cost} />
				{/if}
				{#if many}
					<Field
						id="mv-loc"
						label={t('stk.location')}
						bind:value={f.location_id}
						options={locs!.locations.filter((l) => !l.archived).map((l) => ({ value: l.id, label: l.name || t('stk.main') }))}
						error={errors.location_id}
					/>
				{/if}
			</div>
			{#if mode === 'receipt' && expenses.length}
				<Field
					id="mv-expense"
					label={t('items.expense')}
					bind:value={f.expense_id}
					optional
					hint={t('items.expense_hint')}
					options={[{ value: '', label: t('common.none') }, ...expenses.map((x) => ({ value: x.id, label: `${x.supplier_name} · ${date(x.date)} · ${money(x.totals.total_aed)}` }))]}
					error={errors.expense_id}
				/>
			{/if}
			{#if mode === 'adjustment'}
				<Field id="mv-reason" label={t('items.reason')} bind:value={f.reason} maxlength={500} error={errors.reason} />
			{/if}
			{#if item.excise && mode !== 'opening'}
				<div class="grid c2">
					<Picker id="mv-excise" label={t('ex.event')} bind:value={f.excise} options={exciseOpts} error={errors.excise} />
					{#if f.excise === 'import'}
						<Field id="mv-permit" label={t('ex.permit_no')} bind:value={f.permit_no} optional maxlength={20} dir="ltr" error={errors.permit_no} />
					{/if}
				</div>
			{/if}
			<div class="row end">
				<button type="button" class="btn" onclick={() => (mode = null)}>{t('common.cancel')}</button>
				<button type="submit" class="btn primary" disabled={busy}>{busy ? t('common.loading') : t('common.save')}</button>
			</div>
		</form>
	{/if}

	{#if item.movements.length}
		<div class="row between history">
			{#if many}
				<select aria-label={t('stk.history_location')} bind:value={at}>
					<option value="">{t('stk.all_locations')}</option>
					{#each locs!.locations as l (l.id)}<option value={l.id}>{where(l.id)}</option>{/each}
				</select>
			{:else}<span></span>{/if}
			<div class="row">
				{#each ['csv', 'xlsx', 'pdf'] as const as fmt (fmt)}
					<button type="button" class="btn sm ghost" onclick={() => exportAs(fmt)}><Icon name="download" size={16} />{fmt.toUpperCase()}</button>
				{/each}
			</div>
		</div>
		<div class="table-wrap">
			<table class="table">
				<thead>
					<tr>
						<th>{t('items.col_date')}</th>
						<th>{t('items.col_kind')}</th>
						<th class="num">{t('items.col_qty')}</th>
						<th class="num">{t('items.col_cost')}</th>
						<th class="num">{t('items.col_value')}</th>
						<th class="num">{t('items.col_on_hand')}</th>
					</tr>
				</thead>
				<tbody>
					{#each shown as m, i (m.source_id + m.location_id + i)}
						{@const link = docLink(m)}
						<tr>
							<td>{date(m.date)}</td>
							<td>
								<span class="stack tiny">
									<span>{t(`items.mv.${m.kind}`)}</span>
									{#if link}<a class="small mono" href={link}>{m.reference || t('items.view_invoice')}</a>{:else if m.reference}<span class="small muted">{m.reference}</span>{/if}
									{#if many && !at}<span class="small muted">{where(m.location_id)}</span>{/if}
								</span>
							</td>
							<td class="num" dir="ltr">{Number(m.quantity) > 0 ? '+' : ''}{num(m.quantity)}</td>
							<td class="num">{money(m.unit_cost)}</td>
							<td class="num">{money(m.value)}</td>
							<td class="num">{num(at ? m.location_on_hand : m.on_hand)}</td>
						</tr>
					{/each}
				</tbody>
			</table>
		</div>
	{:else}
		<p class="muted small">{t('items.no_movements')}</p>
	{/if}
</div>

<style>
	.figures {
		display: grid;
		grid-template-columns: repeat(3, minmax(0, 1fr));
		gap: var(--s1);
	}
	.fig {
		display: flex;
		flex-direction: column;
		gap: 2px;
		padding: var(--s2);
		border-radius: var(--radius);
		background: var(--surface-2);
		min-width: 0;
	}
	.big {
		font-size: clamp(1.05rem, 3.6vw, 1.45rem);
		letter-spacing: -0.02em;
		overflow-wrap: anywhere;
	}
	.big.low {
		color: var(--warn);
	}
	.inset {
		background: var(--surface-2);
		box-shadow: none;
	}
	.inset :global(input),
	.inset :global(select) {
		background: var(--surface-3);
	}
	.stack.tiny {
		gap: 2px;
	}
	.places {
		gap: 6px;
	}
	.chip {
		display: inline-flex;
		gap: 4px;
		padding: 4px 12px;
		border-radius: 999px;
		background: var(--surface-2);
		font-size: 0.85rem;
	}
	.history select {
		width: auto;
	}
	@media (max-width: 639px) {
		.figures {
			grid-template-columns: 1fr;
		}
	}
</style>
