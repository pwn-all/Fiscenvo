<script lang="ts">
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { goto } from '$app/navigation';
	import { downloadBlob, get, getBlob, logoUrl, post } from '#lib/api.ts';
	import { changedMeanwhile } from '#lib/changed.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { app, canWrite, errorText, fieldErrors, isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { overCredit } from '#lib/overcredit.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money, num, today } from '#lib/format.ts';
	import { computeTotals, decimalInput, fmtCents } from '#lib/calc.ts';
	import { EXEMPTION_CODES, type Invoice, type TaxCategory } from '#lib/types.ts';
	import type { Locations } from '#lib/inventory.ts';
	import type { Item, LotLine } from '#lib/items.ts';
	import type { Values } from '#lib/custom.ts';
	import { deadlineState, depositLines, progressError, progressStep, DELIVERY_TONE, FILL_TONE, ORDER_TONE, type Delivery, type Order, type OrderStatus } from '#lib/orders.ts';
	import InvoiceDocument from '#lib/components/InvoiceDocument.svelte';
	import SendShare from '#lib/components/SendShare.svelte';
	import Field from '#lib/components/Field.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import LotsEditor from '#lib/components/LotsEditor.svelte';
	import CustomFields from '#lib/components/CustomFields.svelte';
	import CustomValues from '#lib/components/CustomValues.svelte';
	import LinkedFiles from '#lib/components/LinkedFiles.svelte';
	import History from '#lib/components/History.svelte';

	const cid = $derived(page.params.cid!);
	const id = $derived(page.params.id!);
	const base = $derived(`/api/companies/${cid}/sales-orders/${id}`);
	let order = $state<Order | null>(null);
	let error = $state('');
	let busy = $state<string | null>(null);
	let logo = $state<string | null>(null);
	let locs = $state<Locations | null>(null);
	let catalogue = $state<Item[]>([]);

	async function load() {
		try {
			order = await get<Order>(base);
		} catch (e) {
			error = errorText(e);
		}
	}

	$effect(() => {
		base;
		const company = cid;
		untrack(async () => {
			order = null;
			error = '';
			await load();
			get<Locations>(`/api/companies/${company}/stock/locations`).then((l) => (locs = l), () => {});
			get<Item[]>(`/api/companies/${company}/items`).then((x) => (catalogue = x), () => {});
			if (app.me?.companies.find((c) => c.id === company)?.has_logo) logo = await logoUrl(company);
		});
	});

	/** The order as it is now, in place of the dialog someone else's change was refused in. */
	const reload = () => ((progressOpen = variationOpen = deliverOpen = depositOpen = false), load());

	async function run<T>(key: string, f: () => Promise<T>): Promise<T | undefined> {
		busy = key;
		try {
			return await f();
		} catch (e) {
			if (await changedMeanwhile(e, reload)) return;
			toastError(e);
		} finally {
			busy = null;
		}
	}

	// Confirming or raising an order past the customer's credit limit or hold: an owner or admin may go ahead with a reason
	// (docs/STATEMENTS.md).
	const creditPrompt = () => ({ title: t('rcv.override_title'), reason: t('rcv.override_reason'), confirm: t('common.confirm') });

	async function setStatus(status: OrderStatus) {
		const updated_at = order?.updated_at;
		// Its draft invoices could never be issued: they go to the trash with a cancelled order.
		const drafts = (status === 'cancelled' && order?.invoices.filter((i) => i.status === 'draft' && i.kind === 'invoice')) || [];
		if (status === 'cancelled' || status === 'closed') {
			const named = drafts.map((d) => `${date(d.issue_date)}: ${money(d.total, d.currency)}`).join(', ');
			const ok = await ask({
				title: t(status === 'cancelled' ? 'so.cancel_title' : 'so.close_title'),
				body: status !== 'cancelled' ? t('so.close_body') : drafts.length ? t('so.cancel_drafts_body', { drafts: named }) : t('so.cancel_body'),
				confirm: t(status === 'cancelled' ? 'so.cancel' : 'so.close'),
				danger: status === 'cancelled'
			});
			if (!ok) return;
		}
		const body = { status, delete_drafts: drafts.length ? true : undefined, drafts: status === 'cancelled' ? drafts.map((d) => d.id) : undefined, updated_at };
		const o = await run(status, () => overCredit((reason) => post<Order>(`${base}/status`, { ...body, credit_override_reason: reason }), isAdmin(), creditPrompt()));
		if (o) {
			order = o;
			toast(t('so.updated'));
		}
	}

	async function pdf(proforma = false) {
		const name = `${order?.number ?? 'order'}${proforma ? '-proforma' : ''}.pdf`;
		await run('pdf', async () => downloadBlob(await getBlob(`${base}/pdf${proforma ? '?proforma=1' : ''}`), name));
	}

	// --- Progress certificates (docs/SALES-ORDERS.md "Progress billing") ----------------------------------------
	let progressOpen = $state(false);
	let pg = $state<Record<number, string>>({});
	let pgAll = $state('');
	let pgErrors = $state<Record<string, string>>({});
	// What is billed of each line, invoices and drafts: its cumulative percent so far.
	const billedPct = (p: Order['progress'][number]) =>
		Number(p.ordered) ? Math.min(100, ((Number(p.invoiced) + Number(p.drafted)) * 100) / Number(p.ordered)) : 0;
	const pgRows = $derived(
		order?.progress.map((p) => ({
			p,
			done: billedPct(p),
			step: progressStep(p, order!.lines[p.line]!, pg[p.line])
		})) ?? []
	);
	const pgTotal = $derived(pgRows.reduce((s, r) => s + (r.step?.cents ?? 0n), 0n));
	function openProgress() {
		if (!order) return;
		pg = {};
		pgAll = '';
		pgErrors = {};
		progressOpen = true;
	}
	async function certify(e: SubmitEvent) {
		e.preventDefault();
		const lines = pgRows.flatMap((r) => r.step ? [{ line: r.p.line, percent: r.step.percent }] : []);
		pgErrors = Object.fromEntries(pgRows.flatMap((r) => (r.step ? [] : [[`line.${r.p.line}.percent`, progressError(r.done, pg[r.p.line])]])).filter(([, code]) => code));
		if (Object.keys(pgErrors).length) return;
		if (!lines.length) return void (pgErrors = { lines: 'required' });
		busy = 'progress';
		try {
			const r = await post<{ invoice_id: string }>(`${base}/invoice`, { lines, updated_at: order?.updated_at });
			progressOpen = false;
			toast(t('prog.created_toast'));
			await goto(`/c/${cid}/invoices/${r.invoice_id}`);
		} catch (err) {
			if (await changedMeanwhile(err, reload)) return;
			// The server names the request's lines: show each error on its order line.
			const f = fieldErrors(err);
			pgErrors = Object.fromEntries(Object.entries(f).map(([k, v]) => [k.replace(/^lines\.(\d+)\./, (_, n) => `line.${lines[Number(n)]?.line}.`), v]));
			if (!Object.keys(f).length) toastError(err);
		} finally {
			busy = null;
		}
	}

	// --- Variations: lines added to a confirmed order ------------------------------------------------------
	let variationOpen = $state(false);
	const blankVariation = () => ({ description: '', quantity: '1', unit_code: 'C62', unit_price: '', tax_category: 'S' as TaxCategory, exemption_code: 'DL8.46.1' });
	let vr = $state(blankVariation());
	let vrErrors = $state<Record<string, string>>({});
	async function addVariation(e: SubmitEvent) {
		e.preventDefault();
		const updated_at = order?.updated_at;
		busy = 'variation';
		try {
			const line = { ...vr, item_type: 'S', unit_price: decimalInput(vr.unit_price).trim(), quantity: decimalInput(vr.quantity).trim(), exemption_code: vr.tax_category === 'E' ? vr.exemption_code : undefined };
			const varied = await overCredit((reason) => post<Order>(`${base}/variation`, { lines: [line], credit_override_reason: reason, updated_at }), isAdmin(), creditPrompt());
			if (!varied) return;
			order = varied;
			variationOpen = false;
			toast(t('var.added_toast'));
		} catch (err) {
			if (await changedMeanwhile(err, reload)) return;
			vrErrors = fieldErrors(err);
			if (!Object.keys(vrErrors).length) toastError(err);
		} finally {
			busy = null;
		}
	}
	const contractShown = $derived(!!order && order.status !== 'draft' && (!!order.retention || !!order.advance_recovery || Number(order.contract?.certified ?? 0) > 0));
	const progressable = $derived(!!order && (order.status === 'confirmed' || order.status === 'closed') && order.progress.some((p) => billedPct(p) < 100));

	async function invoice() {
		const r = await run('invoice', () => post<{ invoice_id: string }>(`${base}/invoice`, { updated_at: order?.updated_at }));
		if (r) {
			toast(t('so.invoiced_toast'));
			await goto(`/c/${cid}/invoices/${r.invoice_id}`);
		}
	}

	// --- Deliver ------------------------------------------------------------------------------------
	let deliverOpen = $state(false);
	let dv = $state({ date: today(), location_id: '', now: true, qty: {} as Record<number, string>, lots: {} as Record<number, LotLine[]>, custom: {} as Values });
	let dvErrors = $state<Record<string, string>>({});
	const goodsLines = $derived(order ? order.progress.filter((p) => p.goods && Number(p.to_deliver) > 0) : []);
	const activeLocs = $derived(locs?.locations.filter((l) => !l.archived) ?? []);

	function openDeliver() {
		if (!order) return;
		dv = {
			date: today(),
			location_id: order.location_id ?? locs?.default_location_id ?? '',
			now: true,
			qty: Object.fromEntries(goodsLines.map((p) => [p.line, p.to_deliver])),
			lots: {},
			custom: {}
		};
		dvErrors = {};
		deliverOpen = true;
	}

	async function deliver(e: SubmitEvent) {
		e.preventDefault();
		busy = 'deliver';
		try {
			const lines = goodsLines
				.map((p) => ({ line: p.line, quantity: (dv.qty[p.line] ?? '').trim(), lots: $state.snapshot(dv.lots[p.line] ?? []) }))
				.filter((l) => !(Number(l.quantity) <= 0)); // what is no number is refused, not left out
			const note = await post<Delivery>(`${base}/deliver`, { date: dv.date, location_id: dv.location_id || undefined, lines, deliver: dv.now, custom_fields: $state.snapshot(dv.custom), updated_at: order?.updated_at });
			deliverOpen = false;
			toast(t(dv.now ? 'dlv.delivered_toast' : 'dlv.created_toast'));
			await goto(`/c/${cid}/deliveries/${note.id}`);
		} catch (err) {
			if (await changedMeanwhile(err, reload)) return;
			dvErrors = fieldErrors(err);
			if (!Object.keys(dvErrors).length) toastError(err);
		} finally {
			busy = null;
		}
	}

	// --- Deposit ------------------------------------------------------------------------------------
	let depositOpen = $state(false);
	let dp = $state({ by: 'percent' as 'percent' | 'amount', value: '30' });
	let dpErrors = $state<Record<string, string>>({});
	const dpOpts = $derived(dp.by === 'percent' ? { percent: dp.value.trim() } : { amount: dp.value.trim() });
	const dpTotals = $derived(order ? computeTotals(depositLines(order.totals.breakdown, dpOpts, order.advance_room), [], order.exchange_rate, order.currency) : null);

	async function deposit(e: SubmitEvent) {
		e.preventDefault();
		busy = 'deposit';
		try {
			const r = await post<{ invoice_id: string }>(`${base}/deposit`, { ...dpOpts, updated_at: order?.updated_at });
			depositOpen = false;
			toast(t('dep.created_toast'));
			await goto(`/c/${cid}/invoices/${r.invoice_id}`);
		} catch (err) {
			if (await changedMeanwhile(err, reload)) return;
			dpErrors = fieldErrors(err);
			if (!Object.keys(dpErrors).length) toastError(err);
		} finally {
			busy = null;
		}
	}

	const live = $derived(!!order && (order.status === 'draft' || order.status === 'confirmed'));
	const untouched = $derived(!!order && !order.deliveries.some((d) => d.status !== 'cancelled') && !order.invoices.some((i) => !i.deposit));
	const cancellable = $derived(live && !order!.deliveries.some((d) => d.status !== 'cancelled') && !order!.invoices.some((i) => i.status === 'issued' && !i.deposit));
	const editable = $derived(!!order && (order.status === 'draft' || (order.status === 'confirmed' && untouched)));
	const canDeliver = $derived(order?.status === 'confirmed' && goodsLines.length > 0);
	const deadline = $derived(order ? deadlineState(order.deadline, order.overdue, today()) : null);
	const deposits = $derived(order?.invoices.filter((i) => i.deposit) ?? []);
	const bills = $derived(order?.invoices.filter((i) => !i.deposit) ?? []);
	const where = (lid: string | null | undefined) => locs?.locations.find((l) => l.id === lid)?.name || t('stk.main');
	// Batches, serials and bins of what leaves: tracked items, or any stock item at a location with bins.
	const stockItem = (line: number) => catalogue.find((x) => x.id === order?.lines[line]?.item_id && x.track_stock);
	const dvBins = $derived(locs?.locations.find((l) => l.id === (dv.location_id || locs?.default_location_id))?.bins ?? []);
	const lotsFor = (line: number) => {
		const item = stockItem(line);
		return !!item && ((item.tracking ?? 'none') !== 'none' || dvBins.length > 0);
	};
</script>

<svelte:head><title>{order?.number ?? t('so.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !order || !app.company}
		<div class="stack"><div class="skeleton" style="height: 40px; width: 40%"></div><div class="skeleton" style="height: 480px"></div></div>
	{:else}
		<div class="page-head no-print">
			<div class="stack tight">
				<a href="/c/{cid}/orders" class="small"><span class="back-arrow">←</span> {t('so.title')}</a>
				<div class="row wrap">
					<h1 class="mono">{order.number}</h1>
					<span class="badge {ORDER_TONE[order.status]}">{tc('sos', order.status)}</span>
					{#if order.delivered}<span class="badge {FILL_TONE[order.delivered]}">{tc('so.delivered', order.delivered)}</span>{/if}
					<span class="badge {FILL_TONE[order.invoiced]}">{tc('so.invoiced', order.invoiced)}</span>
				</div>
				<p class="muted small">
					{order.customer?.name ?? ''} · {money(order.totals.tax_inclusive, order.currency)}
					{#if order.quote}· <a href="/c/{cid}/quotes/{order.quote.id}">{t('so.from_quote', { number: order.quote.number })}</a>
					{:else if order.quote_id}· <a href="/c/{cid}/quotes/{order.quote_id}">{t('so.from_a_quote')}</a>{/if}
				</p>
			</div>
			<div class="row actions">
				<button class="btn" onclick={() => print()}><Icon name="printer" size={18} />{t('view.print')}</button>
				<button class="btn" onclick={() => pdf()} disabled={!!busy}><Icon name="download" size={18} />{t('view.pdf')}</button>
				<button class="btn" onclick={() => pdf(true)} disabled={!!busy} title={t('pf.hint')}><Icon name="file" size={18} />{t('pf.download')}</button>
				{#if canWrite()}
					{#if editable}<a class="btn" href="/c/{cid}/orders/{order.id}/edit"><Icon name="edit" size={18} />{t('common.edit')}</a>{/if}
					{#if order.status === 'draft'}
						<button class="btn primary" onclick={() => setStatus('confirmed')} disabled={!!busy}><Icon name="check" size={18} />{t('so.confirm')}</button>
					{/if}
					{#if order.status === 'confirmed' && untouched}
						<button class="btn ghost" onclick={() => setStatus('draft')} disabled={!!busy}>{t('so.to_draft')}</button>
					{/if}
					{#if live}
						<button class="btn" onclick={() => ((dp = { by: 'percent', value: '30' }), (dpErrors = {}), (depositOpen = true))} disabled={!!busy}><Icon name="wallet" size={18} />{t('dep.request')}</button>
					{/if}
					{#if canDeliver}
						<button class="btn primary" onclick={openDeliver} disabled={!!busy}><Icon name="box" size={18} />{t('so.deliver')}</button>
					{/if}
					{#if progressable}
						<button class="btn" onclick={openProgress} disabled={!!busy}><Icon name="file" size={18} />{t('prog.bill')}</button>
					{/if}
					{#if order.status === 'confirmed'}
						<button class="btn ghost" onclick={() => ((vr = blankVariation()), (vrErrors = {}), (variationOpen = true))} disabled={!!busy}><Icon name="plus" size={18} />{t('var.add')}</button>
					{/if}
					{#if order.to_invoice}
						<button class="btn primary" onclick={invoice} disabled={!!busy}>
							<Icon name="file" size={18} />{busy === 'invoice' ? t('common.loading') : t('so.invoice')}
						</button>
					{/if}
					{#if order.status === 'confirmed'}
						<button class="btn ghost" onclick={() => setStatus('closed')} disabled={!!busy}>{t('so.close')}</button>
					{/if}
					{#if order.status === 'closed'}
						<button class="btn ghost" onclick={() => setStatus('confirmed')} disabled={!!busy}>{t('so.reopen')}</button>
					{/if}
					{#if cancellable}
						<button class="btn ghost danger" onclick={() => setStatus('cancelled')} disabled={!!busy}>{t('so.cancel')}</button>
					{/if}
				{/if}
			</div>
		</div>

		{#if deadline}
			<div class="alert {deadline === 'late' ? 'danger' : 'warn'} no-print deadline" role="status">
				<Icon name="alert" size={18} />
				<span>{t(deadline === 'late' ? 'so.deadline_late' : 'so.deadline_soon', { date: date(order.deadline) })} <span class="muted">{t('so.deadline_hint')}</span></span>
			</div>
		{/if}

		<div class="layout">
			<div class="stack loose">
				{#if order.status !== 'draft'}
					<section class="card flush no-print">
						<h2 class="pad">{t('so.progress')}</h2>
						<ul class="list narrow">
							{#each order.progress as p (p.line)}
								<li class="list-item stack tight">
									<span class="strong">{order.lines[p.line]?.description}</span>
									<span class="small muted">
										{t('so.ordered')} {num(p.ordered)}{#if p.goods}{' · '}{t('so.delivered_col')} {num(p.delivered)}{/if} · {t('so.invoiced_col')} {num(p.invoiced)}{#if p.on_hand !== null}{' · '}{t('so.on_hand')} {num(p.on_hand)}{/if}
									</span>
									<span class="row tight-row">
										{#if !p.goods}<span class="badge">{t('so.service')}</span>{/if}
										{#if Number(p.to_deliver) > 0}<span class="badge warn">{t('so.to_deliver')} {num(p.to_deliver)}</span>{/if}
										{#if Number(p.to_invoice) > 0}<span class="badge info">{t('so.to_invoice')} {num(p.to_invoice)}</span>{/if}
									</span>
								</li>
							{/each}
						</ul>
						<div class="table-wrap wide">
							<table class="table">
								<thead>
									<tr>
										<th>{t('so.item')}</th>
										<th class="num">{t('so.ordered')}</th>
										<th class="num">{t('so.delivered_col')}</th>
										<th class="num">{t('so.invoiced_col')}</th>
										<th class="num">{t('so.to_deliver')}</th>
										<th class="num">{t('so.to_invoice')}</th>
										<th class="num">{t('so.on_hand')}</th>
									</tr>
								</thead>
								<tbody>
									{#each order.progress as p (p.line)}
										{@const l = order.lines[p.line]}
										<tr>
											<td>{l?.description}{#if !p.goods}<span class="badge">{t('so.service')}</span>{/if}</td>
											<td class="num">{num(p.ordered)}</td>
											<td class="num">{p.goods ? num(p.delivered) : '—'}</td>
											<td class="num">{num(p.invoiced)}{#if Number(p.drafted) > 0}<span class="small muted"> +{num(p.drafted)} {t('so.on_draft')}</span>{/if}</td>
											<td class="num" class:strong={Number(p.to_deliver) > 0}>{p.goods ? num(p.to_deliver) : '—'}</td>
											<td class="num" class:strong={Number(p.to_invoice) > 0}>{num(p.to_invoice)}</td>
											<td class="num" class:warn-text={p.on_hand !== null && Number(p.on_hand) < Number(p.to_deliver)}>{p.on_hand === null ? '—' : num(p.on_hand)}</td>
										</tr>
									{/each}
								</tbody>
							</table>
						</div>
					</section>
				{/if}
				<InvoiceDocument invoice={order as unknown as Invoice} seller={app.company.profile} {logo} />
			</div>

			<aside class="stack no-print">
				{#if contractShown}
					<section class="card stack tight">
						<h2>{t('prog.contract')}</h2>
						<dl class="preview">
							<dt class="muted">{t('prog.value')}</dt><dd class="num">{money(order.contract.value, order.currency)}</dd>
							<dt class="muted">{t('prog.certified')}</dt><dd class="num">{money(order.contract.certified, order.currency)}</dd>
							<dt class="muted">{t('prog.to_bill')}</dt><dd class="num">{money(order.contract.to_bill, order.currency)}</dd>
							<dt class="muted">{t('prog.retention_held')}</dt><dd class="num strong">{money(order.contract.retention_held, order.currency)}</dd>
							<dt class="muted">{t('prog.advance_left')}</dt><dd class="num">{money(order.contract.advance_left, order.currency)}</dd>
						</dl>
						<div class="bar" aria-hidden="true"><span style="inline-size: {Math.min(100, Number(order.contract.percent))}%"></span></div>
						<p class="small">{t('prog.complete', { percent: num(order.contract.percent, 2) })}</p>
						{#if order.retention}
							{@const r = order.retention}
							<p class="small muted">
								{[t(r.vat === 'upfront' ? 'prog.terms_upfront' : 'prog.terms_on_release', { percent: num(r.percent, 2) }), order.advance_recovery ? t('prog.terms_advance', { percent: num(order.advance_recovery, 2) }) : '']
									.filter(Boolean)
									.join(' · ')}
							</p>
						{/if}
						<a class="small" href="/c/{cid}/reports/retention">{t('ret.report_link')}</a>
					</section>
				{/if}
				<section class="card stack tight">
					<h2>{t('so.deliveries')}</h2>
					{#if !order.deliveries.length}
						<p class="small muted">{t('so.no_deliveries')}</p>
					{:else}
						<ul class="mini">
							{#each order.deliveries as d (d.id)}
								<li>
									<a class="mono strong" href="/c/{cid}/deliveries/{d.id}">{d.number}</a>
									<span class="small muted">{date(d.date)}</span>
									<span class="badge {DELIVERY_TONE[d.status]}">{tc('dls', d.status)}</span>
									{#if d.received_by}<span class="small muted grow-line">{t('dlv.received_by_name', { name: d.received_by })}</span>{/if}
								</li>
							{/each}
						</ul>
					{/if}
				</section>
				<section class="card stack tight">
					<h2>{t('so.invoices')}</h2>
					{#if !order.invoices.length}
						<p class="small muted">{t('so.no_invoices')}</p>
					{/if}
					{#if deposits.length}
						<p class="cap">{t('dep.title')}</p>
						<ul class="mini">
							{#each deposits as d (d.id)}
								<li>
									<a class="mono strong" href="/c/{cid}/invoices/{d.id}">{d.number ?? t('so.draft_invoice')}</a>
									<span class="num small">{money(d.total, d.currency)}</span>
									<span class="badge {d.status === 'issued' ? 'ok' : ''}">{tc('status', d.status)}</span>
									{#if d.remaining !== null}<span class="small muted grow-line">{t('dep.remaining', { amount: money(d.remaining, d.currency) })}</span>{/if}
								</li>
							{/each}
						</ul>
					{/if}
					{#if bills.length}
						{#if deposits.length}<p class="cap">{t('so.bills')}</p>{/if}
						<ul class="mini">
							{#each bills as d (d.id)}
								<li>
									<a class="mono strong" href="/c/{cid}/invoices/{d.id}">{d.number ?? t('so.draft_invoice')}</a>
									<span class="num small">{money(d.total, d.currency)}</span>
									<span class="badge {d.status === 'issued' ? 'ok' : ''}">{d.kind === 'credit_note' ? t('so.credit_note') : tc('status', d.status)}</span>
								</li>
							{/each}
						</ul>
					{/if}
				</section>
				{#if order.status !== 'draft'}
					<SendShare {cid} kind="sales-order" id={order.id} number={order.number} customerEmail={order.customer?.email ?? null} version={order.updated_at} onsent={load} />
				{/if}
				<CustomValues {cid} object="sales_order" id={order.id} values={order.custom_fields} editable={canWrite()} onsaved={load} />
				<LinkedFiles {cid} kind="sales_order" id={order.id} />
				{#key order}<History {cid} kind="sales_orders" id={order.id} />{/key}
			</aside>
		</div>

		<Modal bind:open={deliverOpen} title={t('so.deliver_title', { number: order.number })} wide>
			<form class="stack" onsubmit={deliver} novalidate>
				<div class="grid c2">
					<Field id="dv-date" label={t('dlv.date')} type="date" bind:value={dv.date} max={today()} error={dvErrors.date} />
					{#if activeLocs.length > 1}
						<Field id="dv-loc" label={t('so.ships_from')} bind:value={dv.location_id} options={activeLocs.map((l) => ({ value: l.id, label: l.name || t('stk.main') }))} error={dvErrors.location_id} />
					{/if}
				</div>
				<div class="table-wrap">
					<table class="table fit">
						<thead><tr><th>{t('so.item')}</th><th class="num">{t('so.to_deliver')}</th><th class="num">{t('so.on_hand')}</th><th class="num">{t('dlv.quantity')}</th></tr></thead>
						<tbody>
							{#each goodsLines as p, i (p.line)}
								<tr>
									<td>{order.lines[p.line]?.description}</td>
									<td class="num">{num(p.to_deliver)}</td>
									<td class="num">{p.on_hand === null ? '—' : num(p.on_hand)}</td>
									<td class="num qty">
										<input
											aria-label={t('dlv.quantity')}
											bind:value={dv.qty[p.line]}
											inputmode="decimal"
											dir="ltr"
											aria-invalid={!!dvErrors[`lines.${i}.quantity`]}
										/>
									</td>
								</tr>
								{#if lotsFor(p.line) && Number(dv.qty[p.line]) > 0}
									<tr class="lots-row">
										<td colspan="4">
											<LotsEditor
												{cid}
												id="dv-lots-{p.line}"
												item_id={stockItem(p.line)!.id}
												tracking={stockItem(p.line)!.tracking ?? 'none'}
												direction="out"
												bins={dvBins}
												quantity={dv.qty[p.line] ?? '0'}
												bind:value={() => dv.lots[p.line] ?? [], (v) => (dv.lots[p.line] = v)}
												location_id={dv.location_id || locs?.default_location_id || undefined}
												date={dv.date}
												errors={dvErrors}
												prefix="lines.{i}.lots"
											/>
										</td>
									</tr>
								{/if}
							{/each}
						</tbody>
					</table>
				</div>
				{#if dvErrors.lines}<div class="alert danger" role="alert">{tc('v', dvErrors.lines)}</div>{/if}
				<CustomFields {cid} record="delivery" bind:values={dv.custom} errors={dvErrors} fresh idp="dv-cf" />
				<label class="check">
					<input type="checkbox" bind:checked={dv.now} />
					<span><span class="strong">{t('so.deliver_now')}</span><br /><span class="small muted">{t('so.deliver_now_hint')}</span></span>
				</label>
				{#if order.location_id && activeLocs.length <= 1}<p class="small muted">{t('so.ships_from')}: {where(order.location_id)}</p>{/if}
				<div class="row end">
					<button type="button" class="btn ghost" onclick={() => (deliverOpen = false)}>{t('common.cancel')}</button>
					<button class="btn primary" disabled={!!busy}>{busy === 'deliver' ? t('common.loading') : dv.now ? t('so.deliver_confirm') : t('so.deliver_draft')}</button>
				</div>
			</form>
		</Modal>

		<Modal bind:open={progressOpen} title={t('prog.title', { number: order.number })} wide>
			<form class="stack" onsubmit={certify} novalidate>
				<p class="small muted">{t('prog.intro')}</p>
				<div class="row wrap all">
					<Field id="pg-all" label={t('prog.all_lines')} bind:value={pgAll} inputmode="decimal" dir="ltr" placeholder="60" />
					<button type="button" class="btn" onclick={() => order && (pg = Object.fromEntries(order.progress.map((p) => [p.line, pgAll.trim()])))} disabled={!pgAll.trim()}>{t('prog.apply_all')}</button>
				</div>
				<div class="table-wrap">
					<table class="table fit progress-lines">
						<thead><tr><th>{t('so.item')}</th><th class="num">{t('prog.billed')}</th><th class="num">{t('prog.to_date')}</th><th class="num">{t('prog.this')}</th></tr></thead>
						<tbody>
							{#each pgRows as r (r.p.line)}
								<tr>
									<td>{order.lines[r.p.line]?.description}{#if r.p.goods}<div class="small muted">{t('prog.goods_note')}</div>{/if}</td>
									<td class="num">{num(r.done, 2)}%</td>
									<td class="num qty">
										<input aria-label={t('prog.to_date')} placeholder={r.done.toFixed(2)} bind:value={pg[r.p.line]} inputmode="decimal" dir="ltr" aria-invalid={!!pgErrors[`line.${r.p.line}.percent`]} />
										{#if pgErrors[`line.${r.p.line}.percent`]}<div class="err small">{tc('v', pgErrors[`line.${r.p.line}.percent`])}</div>{/if}
									</td>
									<td class="num">{money(fmtCents(r.step?.cents ?? 0n), order.currency)}</td>
								</tr>
							{/each}
						</tbody>
					</table>
				</div>
				{#if pgErrors.lines}<div class="alert danger" role="alert">{t('prog.nothing')}</div>{/if}
				<dl class="preview">
					<dt class="strong">{t('prog.this_total')}</dt><dd class="num strong">{money(fmtCents(pgTotal), order.currency)}</dd>
				</dl>
				{#if order.retention || order.advance_recovery}
					<p class="alert info small">{t('prog.deductions_note')}</p>
				{/if}
				<div class="row end">
					<button type="button" class="btn ghost" onclick={() => (progressOpen = false)}>{t('common.cancel')}</button>
					<button class="btn primary" disabled={!!busy}>{busy === 'progress' ? t('common.loading') : t('prog.create')}</button>
				</div>
			</form>
		</Modal>

		<Modal bind:open={variationOpen} title={t('var.title', { number: order.number })}>
			<form class="stack" onsubmit={addVariation} novalidate>
				<p class="small muted">{t('var.intro')}</p>
				<Field id="vr-desc" label={t('line.description')} bind:value={vr.description} maxlength={1000} error={vrErrors['lines.0.description']} />
				<div class="grid c2">
					<Field id="vr-qty" field="lines.0.quantity" label={t('line.quantity')} bind:value={vr.quantity} inputmode="decimal" dir="ltr" error={vrErrors['lines.0.quantity']} />
					<Field id="vr-price" label={t('line.unit_price')} bind:value={vr.unit_price} inputmode="decimal" dir="ltr" error={vrErrors['lines.0.unit_price']} />
					<Field id="vr-cat" label={t('ei.category')} bind:value={vr.tax_category} options={(['S', 'Z', 'E', 'O'] as const).map((c) => ({ value: c, label: tc('tax', c) }))} />
					{#if vr.tax_category === 'E'}
						<Field id="vr-ex" label={t('line.exemption')} bind:value={vr.exemption_code} options={EXEMPTION_CODES.map((c) => ({ value: c, label: tc('ex', c) }))} />
					{/if}
				</div>
				<div class="row end">
					<button type="button" class="btn ghost" onclick={() => (variationOpen = false)}>{t('common.cancel')}</button>
					<button class="btn primary" disabled={!!busy}>{busy === 'variation' ? t('common.loading') : t('var.add')}</button>
				</div>
			</form>
		</Modal>

		<Modal bind:open={depositOpen} title={t('dep.request')}>
			<form class="stack" onsubmit={deposit} novalidate>
				<p class="small muted">{t('dep.intro')}</p>
				<div class="tabs seg" role="tablist" aria-label={t('dep.request')}>
					<button type="button" role="tab" aria-selected={dp.by === 'percent'} onclick={() => (dp = { by: 'percent', value: '30' })}>{t('dep.by_percent')}</button>
					<button type="button" role="tab" aria-selected={dp.by === 'amount'} onclick={() => (dp = { by: 'amount', value: '' })}>{t('dep.by_amount')}</button>
				</div>
				<Field
					id="dp-value" field={dp.by}
					label={dp.by === 'percent' ? t('dep.percent') : t('dep.amount', { currency: order.currency })}
					bind:value={dp.value}
					inputmode="decimal"
					dir="ltr"
					error={dpErrors.percent ?? dpErrors.amount}
				/>
				{#if dpTotals && Number(dpTotals.tax_exclusive) > 0}
					<dl class="preview">
						<dt class="muted">{t('tot.subtotal')}</dt><dd class="num">{money(dpTotals.tax_exclusive, order.currency)}</dd>
						<dt class="muted">{t('tot.vat')}</dt><dd class="num">{money(dpTotals.tax_total, order.currency)}</dd>
						<dt class="strong">{t('tot.total')}</dt><dd class="num strong">{money(dpTotals.tax_inclusive, order.currency)}</dd>
					</dl>
				{/if}
				<p class="alert info small">{t('dep.vat_note')}</p>
				<div class="row end">
					<button type="button" class="btn ghost" onclick={() => (depositOpen = false)}>{t('common.cancel')}</button>
					<button class="btn primary" disabled={!!busy}>{busy === 'deposit' ? t('common.loading') : t('dep.create')}</button>
				</div>
			</form>
		</Modal>
	{/if}
</div>

<style>
	.layout {
		display: grid;
		gap: var(--s3);
		grid-template-columns: minmax(0, 1fr);
		align-items: start;
	}
	@media (min-width: 1100px) {
		.layout {
			grid-template-columns: minmax(0, 1fr) 320px;
		}
	}
	.wrap {
		flex-wrap: wrap;
	}
	.tight-row {
		gap: 4px;
		flex-wrap: wrap;
	}
	.list-item.stack {
		align-items: stretch;
	}
	.narrow {
		display: block;
	}
	.wide {
		display: none;
	}
	@media (min-width: 720px) {
		.narrow {
			display: none;
		}
		.wide {
			display: block;
		}
	}
	.pad {
		padding: 16px 16px 0;
		margin: 0;
	}
	.deadline {
		display: flex;
		gap: 8px;
		align-items: flex-start;
		margin-block-end: var(--s2);
	}
	.mini {
		list-style: none;
		margin: 0;
		padding: 0;
		display: grid;
		gap: 8px;
	}
	.mini li {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 6px 10px;
	}
	.grow-line {
		flex-basis: 100%;
	}
	.cap {
		margin: 6px 0 0;
		font-size: 12px;
		font-weight: 650;
		color: var(--muted);
	}
	.qty input {
		width: 110px;
		text-align: end;
	}
	.lots-row td {
		padding-block-start: 0;
	}
	/* Phones: the columns share the dialog's width, so a line's batches fit under it without scrolling. */
	@media (max-width: 520px) {
		.fit {
			table-layout: fixed;
			width: 100%;
		}
		.fit th:nth-child(2),
		.fit th:nth-child(3) {
			width: 18%;
		}
		.fit th:nth-child(4) {
			width: 28%;
		}
		.fit th,
		.fit td {
			padding-inline: 6px;
			white-space: normal;
		}
		.qty input {
			width: 100%;
			padding-inline: 8px;
		}
		.progress-lines th:nth-child(3) {
			width: 27%;
		}
		.progress-lines td {
			overflow-wrap: anywhere;
		}
		.progress-lines td.qty {
			padding-inline: 3px;
		}
		.progress-lines .qty input {
			padding-inline: 4px;
		}
		.lots-row td {
			padding-inline: 0;
		}
	}
	.preview {
		display: grid;
		grid-template-columns: 1fr auto;
		gap: 4px 12px;
		margin: 0;
	}
	.preview dd {
		margin: 0;
	}
	.end {
		justify-content: flex-end;
	}
	.all {
		align-items: flex-end;
		gap: 8px;
	}
	.bar {
		block-size: 6px;
		border-radius: 3px;
		background: var(--surface-2, #e4e4e7);
		overflow: hidden;
	}
	.bar span {
		display: block;
		block-size: 100%;
		background: var(--accent, #0e7c66);
	}
	.err {
		color: var(--danger, #dc2626);
	}
	.warn-text {
		color: var(--warn, #b45309);
	}
	@media print {
		.layout {
			display: block;
		}
	}
</style>
