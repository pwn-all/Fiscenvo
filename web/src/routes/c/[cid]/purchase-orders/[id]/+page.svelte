<script lang="ts">
	import { untrack } from 'svelte';
	import { fmtCents, lineNet, quantityLeft, sumAmounts } from '#lib/calc.ts';
	import { page } from '$app/state';
	import { goto } from '$app/navigation';
	import { ApiError, del, downloadBlob, get, getBlob, post, put, seen } from '#lib/api.ts';
	import { changedMeanwhile } from '#lib/changed.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { changedMeanwhile } from '#lib/changed.ts';
	import { canWrite, errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { dateIsRight } from '#lib/datecheck.ts';
	import { date, dateTime, money, num, today } from '#lib/format.ts';
	import { decimalInput } from '#lib/calc.ts';
	import { IMPORT_CUSTOMS } from '#lib/types.ts';
	import { PO_TONE, supplierCategory, receiptQuantities, unbilledUnits, type PoReceiptLine, type PurchaseOrder } from '#lib/purchasing.ts';
	import { orderProfiles, type Supplier as Profile } from '#lib/suppliers.ts';
	import { countryName } from '#lib/countries.ts';
	import { i18n } from '#lib/i18n/index.svelte.ts';
	import PoForm from '#lib/components/PoForm.svelte';
	import Field from '#lib/components/Field.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import Picker from '#lib/components/Picker.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import LotsEditor from '#lib/components/LotsEditor.svelte';
	import type { Item, LotLine } from '#lib/items.ts';
	import type { Locations } from '#lib/inventory.ts';
	import CustomValues from '#lib/components/CustomValues.svelte';
	import History from '#lib/components/History.svelte';
	import LinkedFiles from '#lib/components/LinkedFiles.svelte';

	const cid = $derived(page.params.cid!);
	const id = $derived(page.params.id!);
	const base = $derived(`/api/companies/${cid}/purchase-orders/${id}`);
	let po = $state<PurchaseOrder | null>(null);
	let error = $state('');
	let busy = $state('');

	$effect(() => {
		const path = base;
		untrack(async () => {
			po = null;
			error = '';
			try {
				po = await get<PurchaseOrder>(path);
			} catch (e) {
				error = errorText(e);
			}
		});
	});

	// --- Which supplier: several profiles fit an order sent without a TRN; no portal shows it until one is chosen ---
	let choices = $state<Profile[]>([]);
	let chosen = $state('');
	$effect(() => {
		const o = po;
		choices = [];
		if (!o || o.supplier_id || o.status === 'draft' || !canWrite()) return;
		get<Profile[]>(`/api/companies/${cid}/suppliers`).then((all) => {
			const fits = orderProfiles(all, o.supplier);
			if (po === o && fits.length > 1) choices = fits;
		}, () => {});
	});

	async function pdf() {
		busy = 'pdf';
		try {
			downloadBlob(await getBlob(`${base}/pdf`), `${po?.number ?? 'order'}.pdf`);
		} catch (e) {
			toastError(e);
		} finally {
			busy = '';
		}
	}

	/** The order as it is now, in place of the dialog someone else's change was refused in. */
	const reload = async () => {
		emailOpen = receiveOpen = backOpen = billOpen = false;
		po = await get<PurchaseOrder>(base);
	};

	/** `run` acts on the version the page shows (or showed when it asked first). */
	async function act(name: string, run: (updated_at?: string) => Promise<PurchaseOrder>, done: string, updated_at = po?.updated_at) {
		busy = name;
		try {
			po = await run(updated_at);
			// Marked sent but still a draft: it waits for approval (docs/PURCHASING.md "Approvals").
			toast(name === 'sent' && po.status === 'draft' ? t('wf.submitted_toast') : t(done as 'po.saved'));
			return true;
		} catch (e) {
			if (await changedMeanwhile(e, reload)) return false;
			toastError(e);
			return false;
		} finally {
			busy = '';
		}
	}

	// --- Email ---------------------------------------------------------------------------------------
	let emailOpen = $state(false);
	let mail = $state({ to: '', message: '' });
	let mailErrs = $state<Record<string, string>>({});
	function openEmail() {
		mail = { to: po?.supplier.email ?? '', message: '' };
		mailErrs = {};
		emailOpen = true;
	}
	async function send(e: SubmitEvent) {
		e.preventDefault();
		busy = 'email';
		try {
			const to = mail.to.split(/[,;\s]+/).filter(Boolean);
			po = await post<PurchaseOrder>(`${base}/email`, { to, message: mail.message.trim() || undefined, updated_at: po?.updated_at });
			emailOpen = false;
			toast(po.status === 'draft' ? t('wf.submitted_toast') : t('po.sent_toast'));
		} catch (err) {
			if (await changedMeanwhile(err, reload)) return;
			mailErrs = fieldErrors(err);
			toastError(err);
			if (err instanceof ApiError && err.error === 'edited_while_sending') {
				emailOpen = false;
				po = await get<PurchaseOrder>(base);
			}
		} finally {
			busy = '';
		}
	}

	// --- Receive -------------------------------------------------------------------------------------
	let receiveOpen = $state(false);
	let rcv = $state<{ date: string; qty: string[]; lots: LotLine[][]; excise: string[]; permit: string[] }>({ date: today(), qty: [], lots: [], excise: [], permit: [] });
	let rcvErrs = $state<Record<string, string>>({});
	// Batches, serial numbers and bins of what arrives (tracked items, locations with bins).
	let catalogue = $state<Item[]>([]);
	let locs = $state<Locations | null>(null);
	const trackingOf = (i: number) => catalogue.find((x) => x.id === po?.lines[i]?.item_id)?.tracking ?? 'none';
	const rcvBins = $derived(locs?.locations.find((l) => l.id === (po?.location_id || locs?.default_location_id))?.bins ?? []);
	const lotsFor = (i: number) => !!po?.lines[i]?.item_id && catalogue.find((x) => x.id === po!.lines[i]!.item_id)?.track_stock && (trackingOf(i) !== 'none' || rcvBins.length > 0);
	// Excise goods from abroad: who pays their excise (docs/EXCISE.md "Taxable events").
	const exciseFor = (i: number) => overseas && !!catalogue.find((x) => x.id === po?.lines[i]?.item_id)?.excise;
	const exciseOptions = $derived([
		{ value: 'import', label: t('ex.ev.import'), hint: t('ex.evh.import') },
		{ value: 'duty_paid', label: t('ex.ev.purchase'), hint: t('ex.evh.purchase') }
	]);
	const outstanding = (i: number) => {
		const l = po!.lines[i]!;
		return quantityLeft(l.quantity, l.received);
	};
	function openReceive() {
		rcv = { date: today(), qty: po!.lines.map((_, i) => outstanding(i)), lots: po!.lines.map(() => []), excise: po!.lines.map(() => ''), permit: po!.lines.map(() => '') };
		rcvErrs = {};
		receiveOpen = true;
		if (!locs) {
			get<Item[]>(`/api/companies/${cid}/items`).then((x) => (catalogue = x), () => {});
			get<Locations>(`/api/companies/${cid}/stock/locations`).then((x) => (locs = x), () => {});
		}
	}
	const received = $derived(receiptQuantities(rcv.qty));
	async function receive(e: SubmitEvent) {
		e.preventDefault();
		if (!received.length) {
			rcvErrs = { lines: 'required' };
			return;
		}
		const lines = received.map(({ line, quantity }) => ({
			line, quantity, lots: lotsFor(line) && rcv.lots[line]?.length ? rcv.lots[line] : undefined,
			excise: (exciseFor(line) && rcv.excise[line]) || undefined,
			permit_no: (exciseFor(line) && rcv.excise[line] === 'import' && rcv.permit[line]?.trim()) || undefined
		}));
		if (!(await dateIsRight(rcv.date))) return;
		busy = 'receive';
		try {
			po = await post<PurchaseOrder>(`${base}/receive`, { date: rcv.date, lines, updated_at: po?.updated_at });
			receiveOpen = false;
			toast(t('po.received_toast'));
		} catch (err) {
			if (await changedMeanwhile(err, reload)) return;
			// The server reports positions in the list it got; map them back to order lines.
			const raw = fieldErrors(err);
			rcvErrs = Object.fromEntries(
				Object.entries(raw).map(([k, v]) => {
					const m = /^lines\.(\d+)\.(.*)$/.exec(k);
					const line = m && lines[Number(m[1])]?.line;
					return [m ? (m[2]!.startsWith('lots') ? `l${line}.${m[2]}` : ['excise', 'permit_no'].includes(m[2]!) ? `${m[2]}.${line}` : `qty.${line}`) : k, v];
				})
			);
			toastError(err);
		} finally {
			busy = '';
		}
	}

	// --- Take a receipt back -------------------------------------------------------------------------
	let backOpen = $state(false);
	// Per line of the receipt: how many units never came, or how many of each batch and serial number of several.
	let undo = $state({ at: 0, reason: '', qty: [] as string[], lots: [] as string[][] });
	let undoErrs = $state<Record<string, string>>({});
	const undoReceipt = $derived(po?.receipts[undo.at]);
	const byLot = (x: PoReceiptLine) => (x.lots?.length ?? 0) > 1 && x.lots!.some((l) => l.lot);
	function openBack(at: number) {
		const free = unbilledUnits(po!, at);
		const lines = po!.receipts[at]!.lines;
		undo = { at, reason: '', qty: free, lots: lines.map((x, i) => (byLot(x) ? x.lots!.map((l) => (free[i] === quantityLeft(x.quantity, '0') ? l.quantity : '')) : [])) };
		undoErrs = {};
		backOpen = true;
	}
	async function takeBack(e: SubmitEvent) {
		e.preventDefault();
		const r = undoReceipt!;
		if (!undo.reason.trim()) {
			undoErrs = { reason: 'required' };
			return;
		}
		const lines = r.lines
			.map((x, i) => {
				const lots = byLot(x) ? x.lots!.map((l, k) => ({ lot: l.lot, bin: l.bin, quantity: decimalInput(undo.lots[i]![k]!).trim() || '0' })).filter((l) => Number(l.quantity) !== 0) : [];
				// What the lots add up to: the received units less those left of each.
				const quantity = byLot(x) ? quantityLeft(x.quantity, lots.reduce((left, l) => quantityLeft(left, l.quantity), x.quantity)) : decimalInput(undo.qty[i]!).trim() || '0';
				return { i, line: x.line, quantity, lots };
			})
			.filter((x) => Number(x.quantity) !== 0);
		if (!lines.length) {
			undoErrs = { lines: 'required' };
			return;
		}
		busy = 'back';
		undoErrs = {};
		try {
			po = await post<PurchaseOrder>(`${base}/receipts/take-back`, { receipt: undo.at, at: r.at, reason: undo.reason.trim(), lines: lines.map(({ i: _, ...x }) => x), updated_at: po!.updated_at });
			backOpen = false;
			toast(t('po.back_done'));
		} catch (err) {
			// Someone else took some of it back, or billed it: the order as it is now, with what can still go.
			if (await changedMeanwhile(err, reload)) return;
			undoErrs = Object.fromEntries(
				Object.entries(fieldErrors(err)).map(([k, v]) => {
					const m = /^lines\.(\d+)\./.exec(k);
					return [m ? `qty.${lines[Number(m[1])]?.i}` : k, v];
				})
			);
			if (err instanceof ApiError && err.error === 'period_locked') toast(t('po.back_locked'), 'err');
			else toastError(err);
		} finally {
			busy = '';
		}
	}

	// --- Bill ----------------------------------------------------------------------------------------
	let billOpen = $state(false);
	const overseas = $derived(!!po && po.supplier.country !== 'AE');
	const customsOptions = $derived([
		{ value: '', label: t('vr.customs_auto') },
		...IMPORT_CUSTOMS.map((c) => ({ value: c, label: t(`vr.customs.${c}`) })),
		{ value: 'not_declared', label: t('vr.not_declared') }
	]);
	let bill = $state({ date: today(), document_number: '', supply_date: '', permit_no: '', customs: [] as string[], import_value: [] as string[], qty: [] as string[], price: [] as string[] });
	let billErrs = $state<Record<string, string>>({});
	// What the next bill covers by default: what arrived and is not billed yet; with nothing arrived, what was ordered.
	const billable = (i: number) => {
		const l = po!.lines[i]!;
		const any = po!.lines.some((x) => Number(x.received ?? 0) > 0);
		return quantityLeft(any ? l.received : l.quantity, l.billed);
	};
	function openBill() {
		bill = { date: today(), document_number: '', supply_date: '', permit_no: '', customs: po!.lines.map(() => ''), import_value: po!.lines.map(() => ''), qty: po!.lines.map((_, i) => billable(i)), price: po!.lines.map((l) => l.unit_price) };
		billErrs = {};
		billOpen = true;
	}
	async function closeOrder() {
		const version = po?.updated_at;
		if (!(await ask({ title: t('wf.close_title'), body: t('wf.close_body'), confirm: t('wf.close') }))) return;
		await act('close', (updated_at) => post<PurchaseOrder>(`${base}/close`, { updated_at }), 'wf.closed_toast', version);
	}
	async function makeBill(e: SubmitEvent) {
		e.preventDefault();
		if (!(await dateIsRight(bill.date)) || !(await dateIsRight(bill.supply_date))) return;
		busy = 'bill';
		billErrs = {};
		// Every line, in the order's order: those at 0 are not on the bill (all at 0: `lines: required`).
		const lines = bill.qty.map((q, line) => ({
			line, quantity: decimalInput(q).trim() || '0', unit_price: decimalInput(bill.price[line] ?? '').trim() || undefined,
			customs: bill.customs[line] || undefined,
			import_value: ['reverse_charge', 'paid_at_customs'].includes(bill.customs[line]) ? decimalInput(bill.import_value[line]).trim() || undefined : undefined
		}));
		const updated_at = po?.updated_at;
		try {
			const send = (allow_duplicate: boolean) =>
				post<{ purchase_order: PurchaseOrder; expense: { id: string } }>(`${base}/bill`, {
					date: bill.date,
					document_number: bill.document_number.trim() || undefined,
					supply_date: bill.supply_date || undefined,
					permit_no: bill.permit_no.trim() || undefined,
					lines,
					allow_duplicate,
					updated_at
				});
			let r;
			try {
				r = await send(false);
			} catch (err) {
				// The supplier's invoice number is already recorded: the purchase form's confirmation (FTA checklist 2.17).
				if (!(err instanceof ApiError && err.error === 'duplicate')) throw err;
				if (!(await ask({ title: t('exp.duplicate_title'), body: t('exp.duplicate_body'), confirm: t('exp.duplicate_confirm') }))) return;
				r = await send(true);
			}
			po = r.purchase_order;
			billOpen = false;
			toast(t('po.billed_toast'));
		} catch (err) {
			if (await changedMeanwhile(err, reload)) return;
			// `lines.N.field`: N is the order line (one sent per line).
			billErrs = Object.fromEntries(
				Object.entries(fieldErrors(err)).map(([k, v]) => {
					const m = /^lines\.(\d+)\.(.*)$/.exec(k);
					return [m ? `${m[2]}.${m[1]}` : k, v];
				})
			);
			toastError(err);
		} finally {
			busy = '';
		}
	}

	async function cancel() {
		const version = po?.updated_at;
		if (!(await ask({ title: t('po.cancel_title'), body: t('po.cancel_body'), confirm: t('po.cancel'), danger: true }))) return;
		await act('cancel', (updated_at) => post<PurchaseOrder>(`${base}/cancel`, { updated_at }), 'po.cancelled_toast', version);
	}

	async function remove() {
		const version = seen(po);
		if (!(await ask({ title: t('po.delete_title'), body: t('po.delete_body'), confirm: t('common.delete'), danger: true }))) return;
		try {
			await del(base + version);
			toast(t('po.deleted'));
			await goto(`/c/${cid}/purchase-orders`);
		} catch (e) {
			if (await changedMeanwhile(e, reload)) return;
			toastError(e);
		}
	}

	const is = (...s: string[]) => !!po && s.includes(po.status);
</script>

<svelte:head><title>{po?.number ?? t('po.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !po}
		<div class="stack"><div class="skeleton" style="height: 40px; width: 40%"></div><div class="skeleton" style="height: 420px"></div></div>
	{:else}
		<div class="page-head">
			<div class="stack tight">
				<a href="/c/{cid}/purchase-orders" class="small"><span class="back-arrow">←</span> {t('po.title')}</a>
				<div class="row">
					<h1 class="mono">{po.number}</h1>
					<span class="badge {PO_TONE[po.status]}">{tc('pos', po.status)}</span>
				</div>
				<p class="muted small">{po.supplier.name} · {money(po.totals.total, po.currency)}</p>
			</div>
			<div class="row actions">
				<button class="btn" onclick={pdf} disabled={!!busy}><Icon name="download" size={18} />{t('view.pdf')}</button>
				{#if canWrite()}
					{#if is('draft', 'sent', 'partially_received')}
						<button class="btn" onclick={openEmail} disabled={!!busy}><Icon name="send" size={18} />{t('po.email')}</button>
					{/if}
					{#if is('draft')}
						<button class="btn" onclick={() => act('sent', (updated_at) => post<PurchaseOrder>(`${base}/mark-sent`, { updated_at }), 'po.saved')} disabled={!!busy}>{t('po.mark_sent')}</button>
					{/if}
					{#if po.can_receive}
						<button class="btn" onclick={openReceive} disabled={!!busy}><Icon name="box" size={18} />{t('po.receive')}</button>
					{/if}
					{#if is('sent', 'partially_received', 'received', 'partially_billed')}
						<button class="btn primary" onclick={openBill} disabled={!!busy}>
							<Icon name="receipt" size={18} />{t('po.bill')}
						</button>
					{/if}
					{#if is('partially_billed') || (is('billed') && po.can_receive)}
						<button class="btn ghost" onclick={closeOrder} disabled={!!busy}>{t('wf.close')}</button>
					{/if}
					{#if is('draft', 'sent')}
						<button class="btn ghost danger" onclick={cancel} disabled={!!busy}>{t('po.cancel')}</button>
					{/if}
					{#if is('draft', 'cancelled')}
						<button class="btn ghost danger icon" aria-label={t('common.delete')} onclick={remove}><Icon name="trash" size={18} /></button>
					{/if}
				{/if}
			</div>
			{#if po.expense_id}
				<a class="btn primary" href="/c/{cid}/expenses?open={po.expense_id}"><Icon name="receipt" size={18} />{t('po.open_expense')}</a>
			{/if}
		</div>

		{#if po.approval && po.status === 'draft'}
			<div class="alert {po.approval.status === 'rejected' ? 'danger' : po.approval.status === 'approved' ? 'ok' : 'warn'}" role="status">
				{#if po.approval.status === 'pending'}
					<strong>{t('wf.approval.pending', { date: date(po.approval.created_at) })}</strong>
				{:else if po.approval.status === 'approved'}
					<strong>{t('wf.approval.approved', { name: po.approval.decision?.by_name ?? '' })}</strong> {t('wf.po_approved_hint')}
				{:else}
					<strong>{t('wf.approval.rejected', { name: po.approval.decision?.by_name ?? '', comment: po.approval.decision?.comment ?? '' })}</strong>
				{/if}
			</div>
		{/if}

		{#if po.supplier_ack}
			<div class="alert {po.supplier_ack.decision === 'accepted' ? 'ok' : 'danger'}" role="status">
				<strong>{tc('sup.ack', po.supplier_ack.decision)}</strong> · {dateTime(po.supplier_ack.at)}
				{#if po.supplier_ack.note}<br />{t('sup.ack_note', { note: po.supplier_ack.note })}{/if}
			</div>
		{/if}

		{#if choices.length}
			<section class="card stack which">
				<Field
					id="po-which"
					label={t('po.which_supplier')}
					hint={t('po.which_supplier_hint')}
					bind:value={chosen}
					options={[{ value: '', label: '—' }, ...choices.map((p) => ({ value: p.id!, label: p.trn ? `${p.name} · TRN ${p.trn}` : p.name }))]}
				/>
				<div class="row end">
					<button
						class="btn primary"
						disabled={!chosen || !!busy}
						onclick={() => act('supplier', (updated_at) => put<PurchaseOrder>(`${base}/supplier`, { supplier_id: chosen, updated_at }), 'po.saved')}>{t('common.save')}</button
					>
				</div>
			</section>
		{/if}

		{#if po.status === 'draft' && canWrite()}
			{#key po.updated_at}
				<PoForm {cid} order={po} onsaved={(x) => (po = x)} />
			{/key}
		{:else}
			{#key po.updated_at}<div class="cf"><CustomValues {cid} object="purchase_order" id={po.id} values={po.custom_fields} editable={canWrite()} onsaved={reload} /></div>{/key}
			<div class="layout">
				<section class="card stack">
					<div class="grid c2 facts">
						<div class="stack tight">
							<span class="label">{t('po.supplier')}</span>
							<span class="strong">{po.supplier.name}</span>
							{#if po.supplier.trn}<span class="small mono">TRN {po.supplier.trn}</span>{/if}
							{#if po.supplier.email}<span class="small">{po.supplier.email}</span>{/if}
							{#if po.supplier.address}<span class="small muted pre">{po.supplier.address}</span>{/if}
							<span class="small muted">{countryName(po.supplier.country, i18n.locale)}</span>
						</div>
						<div class="stack tight">
							<span class="label">{t('po.issue_date')}</span><span>{date(po.issue_date)}</span>
							{#if po.expected_date}<span class="label">{t('po.expected_date')}</span><span>{date(po.expected_date)}</span>{/if}
							{#if po.sent_at}
								<span class="small muted">{po.sent_to.length ? t('po.sent_info', { to: po.sent_to.join(', '), date: dateTime(po.sent_at) }) : t('po.sent_on', { date: dateTime(po.sent_at) })}</span>
							{/if}
						</div>
					</div>

					<div class="table-wrap">
						<table class="table">
							<thead>
								<tr>
									<th>{t('po.description')}</th>
									<th class="num">{t('po.ordered')}</th>
									<th class="num">{t('po.received')}</th>
									<th class="num">{t('wf.billed')}</th>
									<th class="num">{t('po.price')}</th>
									<th>{t('po.vat')}</th>
									<th class="num">{t('po.net')}</th>
								</tr>
							</thead>
							<tbody>
								{#each po.lines as l, i (i)}
									<tr>
										<td>{l.description}</td>
										<td class="num">{num(l.quantity)} <span class="muted small">{tc('unit', l.unit_code)}</span></td>
										<td class="num" class:done={Number(l.received) >= Number(l.quantity)}>{num(l.received ?? '0')}</td>
										<td class="num" class:done={Number(l.billed ?? 0) === Number(l.quantity)} class:over={Number(l.billed ?? 0) > Number(l.quantity)}>{num(l.billed ?? '0')}</td>
										<td class="num">{money(l.unit_price, po.currency, 4)}</td>
										<td>{tc('tax', supplierCategory(l.tax_category, po.supplier.country))}</td>
										<td class="num">{money(fmtCents(lineNet(l)), po.currency)}</td>
									</tr>
								{/each}
							</tbody>
						</table>
					</div>
					<dl class="sums">
						<dt>{t('po.subtotal')}</dt><dd class="num">{money(po.totals.net, po.currency)}</dd>
						<dt>{t('po.vat_total')}</dt><dd class="num">{money(po.totals.vat, po.currency)}</dd>
						<dt class="strong">{t('po.grand_total')}</dt><dd class="num strong">{money(po.totals.total, po.currency)}</dd>
					</dl>
					{#if po.notes}<p class="small pre">{po.notes}</p>{/if}
				</section>

				{#if po.receipts.length || po.bills?.length || po.taken_back?.length}
					<aside class="stack">
						{#if po.bills?.length}
							<section class="card stack">
								<h2>{t('wf.bills')}</h2>
								<ul class="stack tight receipts">
									{#each po.bills as b (b.expense_id)}
										<li class="stack tight">
											<div class="row between">
												{#if b.out}
													<span class="strong">{b.document_number ?? date(b.date)}</span>
												{:else}
													<a href="/c/{cid}/expenses?open={b.expense_id}" class="strong">{b.document_number ?? date(b.date)}</a>
												{/if}
												<span class="num">{money(sumAmounts(b.lines.map((x) => x.net)), po.currency)}</span>
											</div>
											<span class="small muted">{date(b.date)} · {b.by}</span>
											{#each b.lines as x (x.line)}<span class="small">{num(x.quantity)} × {po.lines[x.line]?.description} @ {money(x.unit_price, po.currency, 4)}</span>{/each}
											{#if b.out}
												<span><span class="badge">{t('wf.bill_out')}</span></span>
											{:else if !b.variances.length && !b.hold}
												<span><span class="badge ok">{t('wf.matched')}</span></span>
											{:else}
												{#each b.variances as v, i (i)}
													<span class="small warn-text">{t(`wf.var.${v.kind}` as 'wf.var.quantity', { expected: v.kind === 'quantity' ? num(v.expected) : money(v.expected, po.currency), actual: v.kind === 'quantity' ? num(v.actual) : money(v.actual, po.currency) })}</span>
												{/each}
												<span class="row hold">
													<span class="badge {b.hold === 'approved' ? 'ok' : b.hold === 'rejected' ? 'danger' : 'warn'}">
														{b.hold === 'approved' ? t('wf.hold.approved', { name: b.hold_request?.decision?.by_name ?? '' }) : b.hold === 'rejected' ? t('wf.hold.rejected', { name: b.hold_request?.decision?.by_name ?? '' }) : t('wf.hold.pending')}
													</span>
													{#if b.hold !== 'approved'}<a class="small" href="/c/{cid}/approvals?tab=documents">{t('wf.review')}</a>{/if}
												</span>
												{#if b.hold_request?.decision?.comment}<span class="small">“{b.hold_request.decision.comment}”</span>{/if}
											{/if}
										</li>
									{/each}
								</ul>
							</section>
						{/if}
						{#if po.receipts.length || po.taken_back?.length}
					<section class="card stack">
						<h2>{t('po.receipts')}</h2>
						<ul class="stack tight receipts">
							{#each po.receipts as r, i (i)}
								<li class="stack tight">
									<div class="row between">
										<span class="small muted">{t('po.receipt_by', { date: date(r.date), name: r.by })}</span>
										{#if canWrite()}<button type="button" class="btn sm ghost" onclick={() => openBack(i)} disabled={!!busy}>{t('po.back')}</button>{/if}
									</div>
									{#each r.lines as x (x.line)}<span>{num(x.quantity)} × {po.lines[x.line]?.description}</span>{/each}
								</li>
							{/each}
							{#each po.taken_back ?? [] as r (r.at)}
								<li class="stack tight">
									{#each r.lines as x (x.line)}<span class="struck">{date(r.date)} · {num(x.quantity)} × {po.lines[x.line]?.description}</span>{/each}
									<span class="small muted">{t('items.back_by', { date: dateTime(r.at), name: r.by, reason: r.reason })}</span>
								</li>
							{/each}
						</ul>
					</section>
						{/if}
					</aside>
				{/if}
			</div>
		{/if}
		<LinkedFiles {cid} kind="purchase_order" {id} />
		{#key po.updated_at}<History {cid} kind="purchase_orders" {id} />{/key}
	{/if}
</div>

<Modal bind:open={emailOpen} title={t('po.email')}>
	<form class="stack" onsubmit={send} novalidate>
		<Field id="po-mail-to" label={t('po.email_to')} type="email" bind:value={mail.to} error={mailErrs.to ?? mailErrs['to.0']} dir="ltr" />
		<Field id="po-mail-msg" field="message" label={t('po.email_message')} type="textarea" rows={3} bind:value={mail.message} error={mailErrs.message} />
		<div class="row end">
			<button type="button" class="btn ghost" onclick={() => (emailOpen = false)}>{t('common.cancel')}</button>
			<button class="btn primary" type="submit" disabled={busy === 'email'}><Icon name="send" size={18} />{busy === 'email' ? t('common.loading') : t('po.send')}</button>
		</div>
	</form>
</Modal>

<Modal bind:open={receiveOpen} title={t('po.receive_title')} wide>
	{#if po}
		<form class="stack" onsubmit={receive} novalidate>
			<p class="small muted">{t('po.receive_hint')}</p>
			<div class="receive-date"><Field id="po-rcv-date" label={t('po.receive_date')} type="date" bind:value={rcv.date} error={rcvErrs.date} /></div>
			<div class="table-wrap">
				<table class="table quantities">
					<thead>
						<tr><th>{t('po.description')}</th><th class="num ref-col">{t('po.ordered')}</th><th class="num">{t('po.outstanding')}</th><th class="num">{t('po.received')}</th></tr>
					</thead>
					<tbody>
						{#each po.lines as l, i (i)}
							<tr>
								<td>{l.description}</td>
								<td class="num ref-col">{num(l.quantity)}</td>
								<td class="num">{num(outstanding(i))}</td>
								<td class="num">
									<input class="qty" aria-label="{t('po.received')}: {l.description}" inputmode="decimal" dir="ltr" bind:value={rcv.qty[i]} disabled={outstanding(i) === '0'} aria-invalid={!!rcvErrs[`qty.${i}`]} />
									{#if rcvErrs[`qty.${i}`]}<span class="err small" role="alert">{tc('v', rcvErrs[`qty.${i}`])}</span>{/if}
								</td>
							</tr>
							{#if lotsFor(i) && outstanding(i) !== '0' && Number(rcv.qty[i]) > 0}
								<tr class="lots-row">
									<td colspan="4">
										<LotsEditor
											{cid}
											id="po-lots-{i}"
											item_id={l.item_id!}
											tracking={trackingOf(i)}
											direction="in"
											bins={rcvBins}
											quantity={rcv.qty[i] ?? '0'}
											bind:value={() => rcv.lots[i] ?? [], (v) => (rcv.lots[i] = v)}
											errors={rcvErrs}
											prefix="l{i}.lots"
										/>
									</td>
								</tr>
							{/if}
						{/each}
					</tbody>
				</table>
			</div>
			{#each po.lines as l, i (i)}
				{#if exciseFor(i) && outstanding(i) !== '0' && Number(decimalInput(rcv.qty[i] ?? '')) > 0}
					<div class="grid c2">
						<Picker id="po-excise-{i}" label={`${t('ex.event')} · ${l.description}`} bind:value={rcv.excise[i]} options={exciseOptions} placeholder={t('common.select')} error={rcvErrs[`excise.${i}`]} />
						{#if rcv.excise[i] === 'import'}
							<Field id="po-excise-permit-{i}" label={t('ex.permit_no')} bind:value={rcv.permit[i]} optional maxlength={20} dir="ltr" error={rcvErrs[`permit_no.${i}`]} />
						{/if}
					</div>
				{/if}
			{/each}
			{#if rcvErrs.lines}<div class="alert danger" role="alert">{tc('v', rcvErrs.lines)}</div>{/if}
			<div class="row end">
				<button type="button" class="btn ghost" onclick={() => (receiveOpen = false)}>{t('common.cancel')}</button>
				<button class="btn primary" type="submit" disabled={busy === 'receive' || !received.length}><Icon name="box" size={18} />{t('po.receive')}</button>
			</div>
		</form>
	{/if}
</Modal>

<Modal bind:open={backOpen} title={t('po.back_title')}>
	{#if po && undoReceipt}
		<form class="stack" onsubmit={takeBack} novalidate>
			<p class="small muted">{t('po.back_hint')}</p>
			<div class="table-wrap">
				<table class="table quantities">
					<thead>
						<tr><th>{t('po.description')}</th><th class="num">{t('po.received')}</th><th class="num">{t('po.back_units')}</th></tr>
					</thead>
					<tbody>
						{#each undoReceipt.lines as x, i (x.line)}
							{@const name = po.lines[x.line]?.description ?? ''}
							<tr>
								<td>{name}</td>
								<td class="num">{num(x.quantity)}</td>
								<td class="num">
									{#if !byLot(x)}<input class="qty" aria-label="{t('po.back_units')}: {name}" inputmode="decimal" dir="ltr" bind:value={undo.qty[i]} aria-invalid={!!undoErrs[`qty.${i}`]} />{/if}
									{#if undoErrs[`qty.${i}`]}<span class="err small" role="alert">{tc('v', undoErrs[`qty.${i}`]!)}</span>{/if}
								</td>
							</tr>
							{#if byLot(x)}
								{#each x.lots! as l, k (k)}
									<tr>
										<td class="small mono" dir="ltr">{[l.lot, l.bin].filter(Boolean).join(' · ')}</td>
										<td class="num">{num(l.quantity)}</td>
										<td class="num"><input class="qty" aria-label="{t('po.back_units')}: {l.lot ?? name}" inputmode="decimal" dir="ltr" bind:value={undo.lots[i]![k]} /></td>
									</tr>
								{/each}
							{/if}
						{/each}
					</tbody>
				</table>
			</div>
			<Field id="po-back-reason" field="reason" label={t('items.back_reason')} bind:value={undo.reason} maxlength={500} error={undoErrs.reason} />
			{#if undoErrs.lines}<div class="alert danger" role="alert">{t('po.back_none')}</div>{/if}
			<div class="row end">
				<button type="button" class="btn ghost" onclick={() => (backOpen = false)}>{t('common.cancel')}</button>
				<button class="btn danger" type="submit" disabled={busy === 'back'}>{busy === 'back' ? t('common.loading') : t('po.back')}</button>
			</div>
		</form>
	{/if}
</Modal>

<Modal bind:open={billOpen} title={t('po.bill_title')} wide>
	<form class="stack" onsubmit={makeBill} novalidate>
		<p class="small muted">{t('po.bill_hint')}</p>
		<div class="grid c2">
			<Field id="po-bill-date" label={t('po.bill_date')} type="date" bind:value={bill.date} error={billErrs.date} />
			<Field id="po-bill-number" label={t('po.bill_number')} bind:value={bill.document_number} optional dir="ltr" error={billErrs.document_number} />
			{#if overseas}
				<Field id="po-bill-supply" label={t('vr.supply_date')} type="date" bind:value={bill.supply_date} optional hint={t('vr.supply_date_hint')} error={billErrs.supply_date} />
				<Field id="po-bill-permit" label={t('exp.permit_no')} bind:value={bill.permit_no} optional maxlength={20} dir="ltr" error={billErrs.permit_no} />
			{/if}
		</div>
		{#if po}
			<div class="stack tight">
				<strong>{t('wf.bill_lines')}</strong>
				<span class="small muted">{t('wf.bill_lines_hint')}</span>
			</div>
			<div class="table-wrap">
				<table class="table quantities">
					<thead>
						<tr><th>{t('po.description')}</th><th class="num ref-col">{t('po.ordered')}</th><th class="num ref-col">{t('po.received')}</th><th class="num ref-col">{t('wf.billed')}</th><th class="num">{t('wf.this_bill')}</th><th class="num">{t('wf.price')}</th></tr>
					</thead>
					<tbody>
						{#each po.lines as l, i (i)}
							<tr>
								<td>{l.description}</td>
								<td class="num ref-col">{num(l.quantity)}</td>
								<td class="num ref-col">{num(l.received ?? '0')}</td>
								<td class="num ref-col">{num(l.billed ?? '0')}</td>
								<td class="num">
									<input class="qty" aria-label="{t('wf.this_bill')}: {l.description}" inputmode="decimal" dir="ltr" bind:value={bill.qty[i]} aria-invalid={!!billErrs[`quantity.${i}`]} />
									{#if billErrs[`quantity.${i}`]}<span class="err small" role="alert">{tc('v', billErrs[`quantity.${i}`])}</span>{/if}
								</td>
								<td class="num">
									<input class="qty" aria-label="{t('wf.price')}: {l.description}" inputmode="decimal" dir="ltr" bind:value={bill.price[i]} aria-invalid={!!billErrs[`unit_price.${i}`]} />
									{#if billErrs[`unit_price.${i}`]}<span class="err small" role="alert">{tc('v', billErrs[`unit_price.${i}`])}</span>{/if}
								</td>
							</tr>
						{/each}
					</tbody>
				</table>
			</div>
			{#if overseas}
				{#each po.lines as l, i}
					{#if ['S', 'AE'].includes(l.tax_category) && Number(decimalInput(bill.qty[i] ?? '')) > 0}
						<div class="grid c2">
							<Field id="po-customs-{i}" label={`${t('vr.customs')} · ${l.description}`} options={customsOptions} bind:value={bill.customs[i]} error={billErrs[`customs.${i}`]} />
							{#if ['reverse_charge', 'paid_at_customs'].includes(bill.customs[i])}
								<Field id="po-import-{i}" label={t('vr.import_value')} hint={t('vr.import_value_hint')} bind:value={bill.import_value[i]} inputmode="decimal" optional dir="ltr" error={billErrs[`import_value.${i}`]} />
							{/if}
						</div>
					{/if}
				{/each}
			{/if}
			{#if billErrs.lines}<div class="alert danger" role="alert">{tc('v', billErrs.lines)}</div>{/if}
		{/if}
		<div class="row end">
			<button type="button" class="btn ghost" onclick={() => (billOpen = false)}>{t('common.cancel')}</button>
			<button class="btn primary" type="submit" disabled={busy === 'bill'}><Icon name="receipt" size={18} />{t('po.bill')}</button>
		</div>
	</form>
</Modal>

<style>
	.struck {
		text-decoration: line-through;
	}
	.lots-row td {
		padding-block-start: 0;
	}
	.cf:not(:empty) {
		margin-block-end: var(--s2);
	}
	.layout {
		display: grid;
		gap: var(--s3);
		grid-template-columns: minmax(0, 1fr);
		align-items: start;
	}
	.layout,
	.which {
		margin-block-end: var(--s3);
	}
	@media (min-width: 1100px) {
		.layout {
			grid-template-columns: minmax(0, 1fr) 320px;
		}
	}
	.label {
		color: var(--muted);
		font-size: 0.85rem;
	}
	.pre {
		white-space: pre-line;
	}
	.sums {
		display: grid;
		grid-template-columns: 1fr auto;
		gap: 6px var(--s2);
		margin: 0;
		margin-inline-start: auto;
		min-width: 260px;
	}
	.sums dd {
		margin: 0;
	}
	.done {
		color: var(--ok);
	}
	.receipts {
		list-style: none;
		margin: 0;
		padding: 0;
	}
	.receipts li + li {
		padding-block-start: var(--s1);
		border-block-start: 1px solid var(--border);
	}
	.qty {
		width: 112px;
		text-align: end;
	}
	.receive-date {
		max-width: 220px;
	}
	.warn-text,
	.over {
		color: var(--warn);
	}
	.hold {
		gap: 8px;
		flex-wrap: wrap;
	}
	/* Keep the quantity inputs in view on a phone. The reference columns are on the order itself. */
	@media (max-width: 639px) {
		.ref-col {
			display: none;
		}
		.quantities :is(th, td) {
			padding-inline: 6px;
		}
		.quantities td:first-child {
			white-space: normal;
			overflow-wrap: anywhere;
		}
		.qty {
			width: 80px;
			padding-inline: 6px;
		}
		td:last-child .qty {
			width: 88px;
		}
	}
</style>
