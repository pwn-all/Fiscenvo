<script lang="ts">
	// Stock of one item: figures, batches and bins, movement history, and forms to receive, adjust or put away stock.
	import { decimalInput } from '#lib/calc.ts';
	import { onMount, tick } from 'svelte';
	import { ApiError, del, downloadBlob, get, getBlob, post } from '#lib/api.ts';
	import { canWrite, errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { dateIsRight } from '#lib/datecheck.ts';
	import { date, dateTime, money, num, today } from '#lib/format.ts';
	import { clean, isDate, isDecimal, length } from '#lib/validators.ts';
	import { expiryState, leavesShort, type ItemDetail, type LotLine, type Movement } from '#lib/items.ts';
	import { locName, type LandedExpense, type Locations, type StockOptions, type Valuation } from '#lib/inventory.ts';
	import { ADJUSTMENT_EVENTS, RECEIPT_EVENTS } from '#lib/excise.ts';
	import Field from './Field.svelte';
	import Picker from './Picker.svelte';
	import Icon from './Icon.svelte';
	import LotsEditor from './LotsEditor.svelte';
	import LotTrace from './LotTrace.svelte';
	import ExpiryBadge from './ExpiryBadge.svelte';

	/** `writing`: one of the forms here is open. */
	let { cid, item, onchange, writing = $bindable(false) }: { cid: string; item: ItemDetail; onchange: (i: ItemDetail) => void; writing?: boolean } = $props();

	type Mode = 'value' | 'receipt' | 'adjustment' | 'opening' | 'move' | null;
	let duty = $state('');
	let file = $state('');
	let files = $state<{ id: string; name: string; version_id: string }[]>([]);
	let mode = $state<Mode>(null);
	let f = $state({ date: today(), quantity: '', unit_cost: '', expense_id: '', reason: '', location_id: '', excise: '', permit_no: '', lots: [] as LotLine[], to_bin: '', in_journal: false });
	/** The user said whether the opening journal has the stock: a suggestion that comes later changes nothing. */
	let answered = false;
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
	// The entry being taken back, and why; `fixing`: the form holds the right one, which replaces it.
	let back = $state<Movement | null>(null);
	let why = $state('');
	let fixing = $state(false);
	// The receipt a purchase is being linked to.
	let linking = $state<Movement | null>(null);
	let bill = $state('');
	const kinds = ['opening', 'receipt', 'adjustment', 'value'];
	const isMove = (m: Movement) => m.kind === 'move' && Number(m.quantity) < 0; // its two rows are one entry
	const entry = (m: Movement) => (kinds.includes(m.kind) || isMove(m) ? item.entries?.[m.source_id] : undefined);
	const gone = $derived((item.taken_back ?? []).filter((m) => !at || m.location_id === at));
	const opened = $derived(item.movements.some((m) => m.kind === 'opening'));
	const canOpen = $derived(!item.movements.length || (!opened && !!item.taken_back?.some((m) => m.kind === 'opening')));
	const short = $derived(!!back && !fixing && leavesShort(item.movements, item.movements.findIndex((m) => m.source_id === back!.source_id && m.kind === back!.kind)));
	const expenseOpts = $derived([{ value: '', label: t('common.none') }, ...expenses.map((x) => ({ value: x.id, label: [x.supplier_name, x.document_number, date(x.date), money(x.available)].filter(Boolean).join(' · ') }))]);

	$effect(() => {
		writing = !!(mode || back || linking);
	});

	function closeForms() {
		mode = back = linking = null;
		fixing = false;
		errors = {};
		error = '';
	}
	function startBack(m: Movement) {
		closeForms();
		back = m;
		why = '';
		show('mv-why');
	}
	/** Purchases a receipt can be linked to: those with cost left, and the one that pays it now. */
	async function loadExpenses(current = '') {
		const all = (await get<{ expenses: LandedExpense[] }>(`/api/companies/${cid}/stock/landed-costs/expenses`)).expenses;
		expenses = all.filter((x) => Number(x.available) > 0 || x.id === current);
	}
	/** The forms are above the history: a button far down it leads there. */
	const show = (id: string) => void tick().then(() => document.getElementById(id)?.focus());
	async function startLink(m: Movement) {
		closeForms();
		bill = '';
		try {
			await loadExpenses();
			linking = m;
			show('mv-link');
		} catch (e) {
			toastError(e);
		}
	}
	const path = $derived(`/api/companies/${cid}/items/${item.id}/movements`);
	/** Sends a change of an entry and shows the item as it is then. */
	async function change(send: () => Promise<ItemDetail>, done: string) {
		busy = true;
		error = '';
		try {
			onchange(await send());
			toast(done);
			closeForms();
		} catch (err) {
			error = err instanceof ApiError && err.error === 'period_locked' && back ? t('items.back_locked') : errorText(err);
			errors = fieldErrors(err);
		} finally {
			busy = false;
		}
	}
	function takeBack(e: SubmitEvent) {
		e.preventDefault();
		errors = clean({ reason: length(why, 1, 500) });
		if (Object.keys(errors).length) return;
		void change(() => del<ItemDetail>(`${path}/${back!.source_id}`, { reason: why.trim() }), t('items.back_done'));
	}
	function link(e: SubmitEvent) {
		e.preventDefault();
		errors = clean({ expense_id: bill ? null : 'required' });
		if (bill) void change(() => post<ItemDetail>(`${path}/${linking!.source_id}/bill`, { expense_id: bill }), t('items.recorded'));
	}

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

	/** `was`: the form starts with the figures of that entry, and what is saved takes its place in one step. */
	async function open(m: Exclude<Mode, null>, was: Movement | null = null) {
		closeForms();
		mode = m;
		[back, fixing] = [was, !!was];
		const old = was ? entry(was) : undefined;
		duty = old?.supplier_excise_declaration?.per_unit ?? '';
		file = old?.supplier_excise_declaration?.file ?? '';
		if ((m === 'receipt' || m === 'opening') && item.excise) get<{ id: string; name: string; version_id: string }[]>(`/api/companies/${cid}/files?all=true`).then((r) => files = r, () => { });
		f = {
			date: was?.date ?? today(),
			quantity: (m === 'value' ? was?.value : was?.quantity) ?? '',
			unit_cost: was?.unit_cost ?? item.cost ?? item.stock?.average ?? '',
			expense_id: old?.bill ?? '',
			reason: was?.reference ?? '',
			location_id: was?.location_id ?? locs?.default_location_id ?? '',
			excise: old?.excise ?? '',
			permit_no: old?.permit_no ?? '',
			lots: (was?.lots ?? []).map((l) => ({ ...l })),
			to_bin: '',
			in_journal: old?.in_journal ?? false
		};
		answered = false;
		// The books hold more stock than the items: the opening journal brought it, so a new opening stock is in it.
		if (m === 'opening' && !was)
			get<Valuation>(`/api/companies/${cid}/stock/valuation`).then(
				(v) => mode === 'opening' && !fixing && !answered && v.ledger != null && (f.in_journal = Number(v.ledger) > Number(v.total_value)),
				() => {}
			);
		if (was) show('mv-why');
		// Put-away happens inside a location with bins.
		if (m === 'move' && !locs?.locations.find((l) => l.id === f.location_id)?.bins?.length) f.location_id = locs?.locations.find((l) => l.bins?.length)?.id ?? '';
		if (m === 'move' && !tracked) f.lots = [{ lot: null, bin: null, quantity: '' }]; // put-away always names the bin it comes from
		if (m === 'receipt') {
			try {
				await loadExpenses(old?.bill ?? '');
			} catch {
				/* linking a bill is optional */
			}
		}
	}

	function validate() {
		const signed = mode === 'adjustment' || mode === 'value';
		const moving = mode === 'move';
		return clean({
			why: fixing ? length(why, 1, 500) : null,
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
			to_bin: mode === 'move' ? f.to_bin : undefined,
			in_journal: mode === 'opening' && f.in_journal ? true : undefined,
			dims: fixing ? entry(back!)?.dims : undefined
		};
		const old = fixing ? back!.source_id : null;
		await change(
			() => (old ? del<ItemDetail>(`${path}/${old}`, { reason: why.trim(), replacement: body }) : post<ItemDetail>(path, body)),
			t(old ? 'items.back_fixed' : 'items.recorded')
		);
	}

	// Excise goods: what the movement is for excise (docs/EXCISE.md "Taxable events").
	const exciseOpts = $derived(
		mode === 'receipt'
			? [{ value: '', label: t('ex.ev.purchase'), hint: t('ex.evh.purchase') }, ...RECEIPT_EVENTS.map((e) => ({ value: e, label: tc('ex.ev', e), hint: tc('ex.evh', e) }))]
			: [{ value: '', label: t('ex.ev.other'), hint: t('ex.evh.other') }, ...ADJUSTMENT_EVENTS.map((e) => ({ value: e, label: tc('ex.ev', e), hint: tc('ex.evh', e) }))]
	);

	const entryLink = (d: { kind: string; id: string }) =>
		d.kind === 'purchase_order' ? `/c/${cid}/purchase-orders/${d.id}` : `/c/${cid}/inventory?tab=counts`;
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
			{#if canOpen}
				<button type="button" class="btn sm ghost" class:primary={mode === 'opening'} onclick={() => open('opening')}>{t('items.opening')}</button>
			{/if}
		</div>
	{/if}

	{#if back && !fixing}
		<form class="card inset stack" onsubmit={takeBack} novalidate>
			<div class="stack tiny">
				<h3 class="h3">{t('items.back_title')}</h3>
				<span>{date(back.date)} · {t(`items.mv.${back.kind}`)}{#if back.kind !== 'value'}{' · '}<span dir="ltr">{num(back.quantity)}</span>{/if} · {money(back.value)}</span>
			</div>
			<p class="small muted">{t('items.back_body')}</p>
			{#if short}<div class="alert warn" role="status">{t('items.back_short')}</div>{/if}
			{#if error}<div class="alert danger" role="alert">{error}</div>{/if}
			<Field id="mv-why" field="reason" label={t('items.back_reason')} bind:value={why} maxlength={500} error={errors.reason} />
			<div class="row end">
				<button type="button" class="btn ghost" onclick={closeForms}>{t('common.cancel')}</button>
				{#if kinds.includes(back.kind)}<button type="button" class="btn" onclick={() => open(back!.kind as Exclude<Mode, null>, back)} disabled={busy}>{t('items.back_correct')}</button>{/if}
				<button type="submit" class="btn danger" disabled={busy}>{busy ? t('common.loading') : t('items.back')}</button>
			</div>
		</form>
	{/if}

	{#if linking}
		<form class="card inset stack" onsubmit={link} novalidate>
			<div class="stack tiny">
				<h3 class="h3">{t('items.link_title')}</h3>
				<span>{date(linking.date)} · {t('items.mv.receipt')} · <span dir="ltr">{num(linking.quantity)}</span> · {money(linking.value)}</span>
			</div>
			{#if error}<div class="alert danger" role="alert">{error}</div>{/if}
			<Field id="mv-link" field="expense_id" label={t('items.expense')} bind:value={bill} hint={t('items.link_hint')} options={expenseOpts} error={errors.expense_id} />
			<div class="row end">
				<button type="button" class="btn ghost" onclick={closeForms}>{t('common.cancel')}</button>
				<button type="submit" class="btn primary" disabled={busy}>{busy ? t('common.loading') : t('common.save')}</button>
			</div>
		</form>
	{/if}

	{#if mode}
		<form class="card inset stack" onsubmit={submit} novalidate>
			{#if fixing && back}
				<div class="stack tiny">
					<h3 class="h3">{t('items.back_correct')}</h3>
					<span class="small muted">{t('items.back_correct_hint', { date: date(back.date) })}</span>
				</div>
				<Field id="mv-why" field="why" label={t('items.back_reason')} bind:value={why} maxlength={500} error={errors.why} />
			{/if}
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
					options={expenseOpts}
					error={errors.expense_id}
				/>
			{/if}
			{#if mode === 'opening'}
				<label class="check"><input id="mv-in-journal" type="checkbox" bind:checked={f.in_journal} onchange={() => (answered = true)} aria-describedby="mv-in-journal-hint" />{t('stk.in_journal')}</label>
				<p id="mv-in-journal-hint" class="small muted">{t('stk.in_journal_hint')}</p>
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
				<button type="button" class="btn" onclick={closeForms}>{t('common.cancel')}</button>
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
						{#if canWrite()}<th></th>{/if}
					</tr>
				</thead>
				<tbody>
					{#each shown as m, i (m.source_id + m.location_id + i)}
						{@const own = entry(m)}
						{@const link = own?.document ? entryLink(own.document) : docLink(m)}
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
							{#if canWrite()}
								<td class="acts">
									{#if own && !own.document}
										<button type="button" class="linkish small" onclick={() => startBack(m)}>{t('items.back')}</button>
										{#if m.kind === 'receipt' && !own.bill && own.excise !== 'production'}
											<button type="button" class="linkish small" onclick={() => startLink(m)}>{t('items.link')}</button>
										{/if}
									{/if}
								</td>
							{/if}
						</tr>
					{/each}
				</tbody>
			</table>
		</div>
	{:else}
		<p class="muted small">{t('items.no_movements')}</p>
	{/if}

	{#if gone.length}
		<section class="stack tight">
			<h3 class="h3">{t('items.back_list')}</h3>
			<ul class="stack tight gone">
				{#each gone as m (m.source_id)}
					<li class="stack tiny">
						<span class="struck">{date(m.date)} · {t(`items.mv.${m.kind}`)}{#if m.kind !== 'value'}{' · '}<span dir="ltr">{num(m.quantity)}</span> × {money(m.unit_cost)}{/if} · {money(m.value)}</span>
						<span class="small muted">{t('items.back_by', { date: dateTime(m.taken_back.at), name: m.taken_back.by, reason: m.taken_back.reason })}</span>
					</li>
				{/each}
			</ul>
		</section>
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
	.acts {
		text-align: end;
		white-space: nowrap;
	}
	.acts .linkish + .linkish {
		margin-inline-start: var(--s2);
	}
	.gone {
		list-style: none;
		margin: 0;
		padding: 0;
	}
	.struck {
		text-decoration: line-through;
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
