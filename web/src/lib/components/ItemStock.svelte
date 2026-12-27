<script lang="ts">
	// Stock of one item: figures, batches and bins, movement history, and forms to receive, adjust or put away stock.
	import { decimalInput } from '#lib/calc.ts';
	import { onMount } from 'svelte';
	import { downloadBlob, get, getBlob, post } from '#lib/api.ts';
	import { canWrite, errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { dateIsRight } from '#lib/datecheck.ts';
	import { date, money, num, today } from '#lib/format.ts';
	import { clean, isDate, isDecimal, length } from '#lib/validators.ts';
	import { expiryState, type ItemDetail, type LotLine, type Movement } from '#lib/items.ts';
	import { locName, type LandedExpense, type Locations, type StockOptions } from '#lib/inventory.ts';
	import { ADJUSTMENT_EVENTS, RECEIPT_EVENTS } from '#lib/excise.ts';
	import Field from './Field.svelte';
	import Picker from './Picker.svelte';
	import Icon from './Icon.svelte';
	import LotsEditor from './LotsEditor.svelte';
	import LotTrace from './LotTrace.svelte';
	import ExpiryBadge from './ExpiryBadge.svelte';

	let { cid, item, onchange }: { cid: string; item: ItemDetail; onchange: (i: ItemDetail) => void } = $props();

	type Mode = 'value' | 'receipt' | 'adjustment' | 'opening' | 'move' | null;
	let duty = $state('');
	let file = $state('');
	let files = $state<{ id: string; name: string; version_id: string }[]>([]);
	let mode = $state<Mode>(null);
	let f = $state({ date: today(), quantity: '', unit_cost: '', expense_id: '', reason: '', location_id: '', excise: '', permit_no: '', lots: [] as LotLine[], to_bin: '' });
	let errors = $state<Record<string, string>>({});
	let error = $state('');
	let busy = $state(false);
	// Purchases with cost no receipt or landed cost has taken yet: the ones a receipt can be linked to.
	let expenses = $state<LandedExpense[]>([]);
	let locs = $state<Locations | null>(null);
	// History filter: one location's movements with that location's balance.
	let at = $state('');
	let days = $state(30);
	// The batch or serial whose history is open.
	let trace = $state<string | null>(null);

	onMount(() => {
		get<Locations>(`/api/companies/${cid}/stock/locations`).then((l) => (locs = l), () => {});
		get<StockOptions>(`/api/companies/${cid}/stock/options`).then((o) => (days = o.expiry_warning_days), () => {});
	});
	const many = $derived((locs?.locations.length ?? 0) > 1);
	const where = (id: string) => (locs ? locName(locs.locations, id, t('stk.main')) : '');
	const shown = $derived(item.movements.filter((m) => !at || m.location_id === at));
	const tracking = $derived(item.tracking ?? 'none');
	const tracked = $derived(tracking !== 'none');
	const lots = $derived(item.stock?.lots ?? []);
	const anyBins = $derived(!!locs?.locations.some((l) => l.bins?.length));
	// Where this movement happens: the chosen location, else this member's default.
	const place = $derived(f.location_id || locs?.default_location_id || '');
	const bins = $derived(locs?.locations.find((l) => l.id === place)?.bins ?? []);
	const outbound = $derived(mode === 'move' || (mode === 'adjustment' && Number(f.quantity) < 0));
	// Duty-paid stock: a purchase without an excise event, or opening stock, with the duty paid and its evidence.
	const declared = $derived(!!item.excise && ((mode === 'receipt' && !f.excise) || mode === 'opening'));
	const showLots = $derived(!!mode && mode !== 'value' && (tracked || bins.length > 0));
	const binOpts = $derived(bins.map((b) => ({ value: b, label: b })));
	const lotText = (l: LotLine) => [l.lot, l.bin].filter(Boolean).join(' · ') + (Number(l.quantity) !== 1 || !l.lot ? ` × ${num(l.quantity)}` : '');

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
		duty = file = '';
		if ((m === 'receipt' || m === 'opening') && item.excise) get<{ id: string; name: string; version_id: string }[]>(`/api/companies/${cid}/files?all=true`).then((r) => files = r, () => { });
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
			permit_no: '',
			lots: [],
			to_bin: ''
		};
		// Put-away happens inside a location with bins.
		if (m === 'move' && !locs?.locations.find((l) => l.id === f.location_id)?.bins?.length) f.location_id = locs?.locations.find((l) => l.bins?.length)?.id ?? '';
		if (m === 'move' && !tracked) f.lots = [{ lot: null, bin: null, quantity: '' }]; // put-away always names the bin it comes from
		if (m === 'receipt') {
			try {
				expenses = (await get<{ expenses: LandedExpense[] }>(`/api/companies/${cid}/stock/landed-costs/expenses`)).expenses.filter((x) => Number(x.available) > 0);
			} catch {
				/* linking a bill is optional */
			}
		}
	}

	function validate() {
		const signed = mode === 'adjustment' || mode === 'value';
		const moving = mode === 'move';
		return clean({
			file: declared && duty && !file ? 'required' : null,
			duty: declared && (duty || file) && !isDecimal(duty, 4) ? 'invalid_decimal' : null,
			to_bin: moving && !f.to_bin ? 'required' : null,
			date: isDate(f.date) ? null : 'invalid_date',
			quantity: !f.quantity.trim() ? 'required' : isDecimal(f.quantity, 4, signed) && Number(f.quantity) !== 0 && (signed || Number(f.quantity) > 0) ? null : 'invalid_decimal',
			unit_cost: signed || moving ? null : !f.unit_cost.trim() ? 'required' : isDecimal(f.unit_cost, 4) ? null : 'invalid_decimal',
			reason: signed ? length(f.reason, 1, 500) : null,
			excise: signed && f.excise && Number(f.quantity) >= 0 ? 'invalid' : null
		});
	}

	async function submit(e: SubmitEvent) {
		e.preventDefault();
		errors = validate();
		if (Object.keys(errors).length) return;
		if (!(await dateIsRight(f.date))) return;
		busy = true;
		error = '';
		try {
			const body = {
				kind: mode,
				date: f.date,
				quantity: mode === 'value' ? '0' : f.quantity.trim(),
				value: mode === 'value' ? decimalInput(f.quantity) : undefined,
				supplier_excise_declaration: declared && (duty || file) ? { per_unit: decimalInput(duty), file, version_id: files.find((f) => f.id === file)?.version_id } : undefined,
				unit_cost: mode === 'value' || mode === 'adjustment' || mode === 'move' ? undefined : f.unit_cost.trim(),
				expense_id: mode === 'receipt' && f.excise !== 'production' && f.expense_id ? f.expense_id : undefined,
				reason: f.reason.trim() || undefined,
				location_id: f.location_id || undefined,
				excise: item.excise && mode !== 'opening' && mode !== 'move' ? f.excise || undefined : undefined,
				permit_no: item.excise && f.excise === 'import' ? f.permit_no.trim() || undefined : undefined,
				lots: showLots && f.lots.length ? f.lots.map((l) => ({ ...l, lot: l.lot?.trim() || null, quantity: l.quantity.trim() })) : undefined,
				to_bin: mode === 'move' ? f.to_bin : undefined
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

	const docLink = (m: Movement) =>
		m.kind === 'sale' || m.kind === 'return'
			? `/c/${cid}/invoices/${m.source_id}`
			: m.kind === 'delivery'
				? `/c/${cid}/deliveries/${m.source_id}`
			: m.kind === 'transfer'
				? `/c/${cid}/inventory?tab=transfers&open=${m.source_id}`
				: m.kind === 'assembly'
					? `/c/${cid}/inventory?tab=assemblies&open=${m.source_id}`
					: m.kind === 'landed'
						? `/c/${cid}/inventory?tab=landed&open=${m.source_id}`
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
		{#if item.stock.low}<div class="alert warn" role="status"><Icon name="alert" size={16} /> {t('items.low')}{#if !item.reorder?.length}{' · '}{t('items.reorder_level')}: {num(item.reorder_level ?? '0')}{/if}</div>{/if}
	{/if}

	{#if canWrite()}
		<div class="row">
			<button type="button" class="btn sm" class:primary={mode === 'receipt'} onclick={() => open('receipt')}><Icon name="plus" size={16} />{t('items.receive')}</button>
			<button type="button" class="btn sm" class:primary={mode === 'adjustment'} onclick={() => open('adjustment')}>{t('items.adjust')}</button>
			<button type="button" class="btn sm" class:primary={mode === 'value'} onclick={() => open('value')}>{t('items.mv.value')}</button>
			{#if anyBins && Number(item.stock?.on_hand ?? 0) > 0}
				<button type="button" class="btn sm" class:primary={mode === 'move'} onclick={() => open('move')}>{t('lot.move')}</button>
			{/if}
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
					id="mv-qty" field={mode === 'value' ? 'value' : 'quantity'}
					label={mode === 'value' ? t('fa.value') : t('items.quantity')}
					bind:value={f.quantity}
					inputmode="decimal"
					dir="ltr"
					hint={mode === 'value' ? t('fa.valueHint') : mode === 'adjustment' ? t('items.quantity_signed_hint') : undefined}
					error={errors.quantity || errors.value}
				/>
				{#if mode !== 'value' && mode !== 'adjustment' && mode !== 'move'}
					<Field id="mv-cost" label={t('items.unit_cost')} bind:value={f.unit_cost} inputmode="decimal" dir="ltr" error={errors.unit_cost} />
				{/if}
				{#if many}
					<Field
						id="mv-loc"
						label={t('stk.location')}
						bind:value={f.location_id}
						options={locs!.locations.filter((l) => !l.archived && (mode !== 'move' || l.bins?.length)).map((l) => ({ value: l.id, label: l.name || t('stk.main') }))}
						error={errors.location_id}
					/>
				{/if}
				{#if mode === 'move'}
					<Picker id="mv-to-bin" label={t('lot.to_bin')} bind:value={f.to_bin} options={binOpts} placeholder={t('common.select')} error={errors.to_bin} />
				{/if}
			</div>
			{#if showLots}
				<LotsEditor
					{cid}
					id="mv-lots"
					item_id={item.id}
					tracking={mode === 'move' && !tracked ? 'none' : tracking}
					direction={outbound ? 'out' : 'in'}
					{bins}
					quantity={f.quantity}
					bind:value={f.lots}
					location_id={place}
					date={f.date}
					{errors}
				/>
			{/if}
			{#if mode === 'receipt' && f.excise !== 'production' && expenses.length}
				<Field
					id="mv-expense"
					label={t('items.expense')}
					bind:value={f.expense_id}
					optional
					hint={t('items.expense_hint')}
					options={[{ value: '', label: t('common.none') }, ...expenses.map((x) => ({ value: x.id, label: [x.supplier_name, x.document_number, date(x.date), money(x.available)].filter(Boolean).join(' · ') }))]}
					error={errors.expense_id}
				/>
			{/if}
			{#if mode === 'adjustment' || mode === 'value'}
				<Field id="mv-reason" label={t('items.reason')} bind:value={f.reason} maxlength={500} error={errors.reason} />
			{/if}
			{#if item.excise && mode !== 'value' && mode !== 'move'}
				<div class="grid c2">
					{#if declared}
					<Field id="mv-duty" label={t('fa.duty')} bind:value={duty} optional inputmode="decimal" dir="ltr" error={errors.duty || errors['supplier_excise_declaration.per_unit']} />
					<Field id="mv-file" label={t('fa.file')} bind:value={file} optional options={[{value:'', label:t('common.none')}, ...files.map(x=>({value:x.id,label:x.name}))]} hint={t('fa.evidence')} error={errors.file || errors['supplier_excise_declaration.file']} />
					{/if}
					{#if mode !== 'opening'}
					<Picker id="mv-excise" label={t('ex.event')} bind:value={f.excise} options={exciseOpts} error={errors.excise} />
					{/if}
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

	{#if trace !== null}
		<section class="card inset stack">
			<div class="row between">
				<h3 class="h3">{t('lot.trace')}</h3>
				<button type="button" class="btn sm ghost" onclick={() => (trace = null)}>{t('common.back')}</button>
			</div>
			<LotTrace {cid} item_id={item.id} lot={trace} locations={locs?.locations ?? []} {days} />
		</section>
	{:else if lots.length}
		<div class="table-wrap">
			<table class="table">
				<thead>
					<tr>
						{#if many}<th>{t('stk.location')}</th>{/if}
						{#if anyBins}<th>{t('lot.bin')}</th>{/if}
						{#if tracked}<th>{t(tracking === 'serial' ? 'lot.serial' : 'lot.batch')}</th>{/if}
						{#if tracking === 'batch'}<th>{t('lot.expiry')}</th>{/if}
						<th class="num">{t('items.col_qty')}</th>
					</tr>
				</thead>
				<tbody>
					{#each lots as l, i (i)}
						<tr>
							{#if many}<td class="nw">{where(l.location_id)}</td>{/if}
							{#if anyBins}<td class="nw"><span dir="ltr">{l.bin ?? '—'}</span></td>{/if}
							{#if tracked}
								<td class="nw">
									{#if l.lot}<button type="button" class="linkish mono" dir="ltr" title={t('lot.trace')} onclick={() => (trace = l.lot)}>{l.lot}</button>{:else}—{/if}
								</td>
							{/if}
							{#if tracking === 'batch'}<td>{#if l.expiry}<ExpiryBadge expiry={l.expiry} status={expiryState(l.expiry, today(), days)} />{:else}—{/if}</td>{/if}
							<td class="num">{num(l.quantity)}</td>
						</tr>
					{/each}
				</tbody>
			</table>
		</div>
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
									{#if m.lots?.length}<span class="small muted mono" dir="ltr">{m.lots.map(lotText).join(', ')}</span>{/if}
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
	.inset :global(select),
	.inset :global([role='combobox']) {
		background: var(--surface-3);
	}
	.nw {
		white-space: nowrap;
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
	.h3 {
		font-size: 1rem;
		margin: 0;
	}
	.linkish {
		border: 0;
		padding: 0;
		background: none;
		color: var(--accent);
		font: inherit;
		cursor: pointer;
	}
	@media (max-width: 639px) {
		.figures {
			grid-template-columns: 1fr;
		}
	}
</style>
