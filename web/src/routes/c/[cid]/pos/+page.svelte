<script lang="ts">
	// The till (docs/POS.md): full screen over the app and touch-sized, for a tablet or phone (the PWA) or a desktop
	// with a keyboard-wedge scanner. Shelf prices include VAT; every total is computed exactly as the issued invoice
	// computes it, and the server repeats every check (catalogue prices, discount limit, tenders).
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { ApiError, downloadBlob, get, getBlob, post } from '#lib/api.ts';
	import { app, errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { money, num } from '#lib/format.ts';
	import { computeTotals, sumAmounts } from '#lib/calc.ts';
	import type { Item } from '#lib/items.ts';
	import type { Customer, InvoiceSummary } from '#lib/types.ts';
	import {
		byCode, cartTotals, compound, lineGross, percentOk, quickCash, reportFile, shelfPrice, tenderState, tenders, zNumber,
		type CartLine, type PosState, type Receipt, type Session
	} from '#lib/pos.ts';
	import Modal from '#lib/components/Modal.svelte';
	import Field from '#lib/components/Field.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import PosReceipt, { printReceipt } from '#lib/components/PosReceipt.svelte';
	import BarcodeScanner from '#lib/components/BarcodeScanner.svelte';

	const cid = $derived(page.params.cid!);
	const base = $derived(`/api/companies/${cid}/pos`);
	let pos = $state<PosState | null>(null);
	let items = $state<Item[]>([]);
	let error = $state('');
	const session = $derived(pos?.session ?? null);
	const canSell = $derived(!!app.company && app.company.role !== 'viewer');

	async function load(id: string) {
		error = '';
		try {
			const [p, list] = await Promise.all([get<PosState>(`/api/companies/${id}/pos`), get<Item[]>(`/api/companies/${id}/items`)]);
			pos = p;
			items = list.filter((i) => i.currency === 'AED'); // the till sells in dirhams
		} catch (e) {
			error = errorText(e);
		}
	}
	$effect(() => {
		const id = cid;
		untrack(() => load(id));
	});
	const refresh = () => get<PosState>(base).then((p) => (pos = p), () => {});

	/** The first field error of a 422 in words, else the error itself. */
	function describe(e: unknown): string {
		const [field, code] = Object.entries(fieldErrors(e))[0] ?? [];
		return field ? `${field}: ${tc('v', code)}` : errorText(e);
	}

	// --- Opening ---------------------------------------------------------------------------------------
	let float = $state('');
	let register = $state('');
	let openErrors = $state<Record<string, string>>({});
	let busy = $state(false);

	async function openSession(e: SubmitEvent) {
		e.preventDefault();
		busy = true;
		openErrors = {};
		try {
			const s = await post<Session>(`${base}/sessions`, { float: float.trim() || '0', register: register.trim() || undefined });
			pos = { ...pos!, session: s };
			searchEl?.focus();
		} catch (err) {
			openErrors = fieldErrors(err);
			if (!Object.keys(openErrors).length) toastError(err);
		} finally {
			busy = false;
		}
	}

	// --- Catalogue and scanning ------------------------------------------------------------------------
	let q = $state('');
	let category = $state('');
	let searchEl = $state<HTMLInputElement>();
	let scanOpen = $state(false);
	const categories = $derived([...new Set(items.map((i) => i.category).filter((c): c is string => !!c))].sort((a, b) => a.localeCompare(b)));
	const shown = $derived(
		items.filter(
			(i) => (!category || i.category === category) && `${i.name} ${i.sku ?? ''} ${i.barcode ?? ''}`.toLowerCase().includes(q.trim().toLowerCase())
		)
	);
	const shelf = $derived(new Map(items.map((i) => [i.id, shelfPrice(i)])));

	function scan(code: string) {
		scanOpen = false;
		const it = byCode(items, code);
		if (it) add(it);
		else toast(t('pos.not_found', { code }), 'err');
	}
	function onSearchKey(e: KeyboardEvent) {
		if (e.key !== 'Enter') return;
		e.preventDefault();
		const it = byCode(items, q) ?? (shown.length === 1 ? shown[0] : undefined);
		if (it) add(it);
		else if (q.trim()) toast(t('pos.not_found', { code: q.trim() }), 'err');
	}
	// A keyboard-wedge scanner types into whatever has focus: outside a field, its keys go to the search box.
	function onKey(e: KeyboardEvent) {
		if (!session || e.ctrlKey || e.metaKey || e.altKey || e.key.length !== 1 || document.querySelector('dialog[open]')) return;
		const el = document.activeElement;
		if (el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement || el instanceof HTMLSelectElement) return;
		searchEl?.focus();
	}

	// --- Cart ------------------------------------------------------------------------------------------
	let cart = $state<CartLine[]>([]);
	let orderDiscount = $state('');
	let customer = $state<Customer | null>(null);
	let cartOpen = $state(false); // phones: the cart is a sheet
	const totals = $derived(cartTotals(cart, orderDiscount));
	const limit = $derived(pos?.max_discount ?? '0');
	const overLimit = $derived(cart.some((c) => Number(compound(c.discount, orderDiscount) || 0) > Number(limit)));
	const badInput = $derived(cart.some((c) => !(Number(c.quantity) > 0) || !percentOk(c.discount)) || !percentOk(orderDiscount));
	const consumer = (c: Customer) => c.kind === 'individual' && !c.trn && !c.tin && !c.peppol_endpoint;

	const round4 = (n: number) => String(Math.round(n * 10000) / 10000);
	function add(item: Item) {
		const at = cart.findIndex((c) => c.item.id === item.id && !c.discount);
		if (at >= 0) cart[at]!.quantity = round4(Number(cart[at]!.quantity) + 1);
		else cart.push({ item, quantity: '1', discount: '' });
		q = '';
	}
	function step(i: number, by: number) {
		const n = Number(cart[i]!.quantity) + by;
		if (n <= 0) cart.splice(i, 1);
		else cart[i]!.quantity = round4(n);
	}
	function clearCart() {
		cart = [];
		orderDiscount = '';
		customer = null;
	}

	// --- Customer --------------------------------------------------------------------------------------
	let customersOpen = $state(false);
	let customers = $state<Customer[] | null>(null);
	let cq = $state('');
	const matching = $derived((customers ?? []).filter((c) => `${c.name} ${c.legal_name ?? ''} ${c.trn ?? ''}`.toLowerCase().includes(cq.trim().toLowerCase())).slice(0, 50));
	async function chooseCustomer() {
		customersOpen = true;
		cq = '';
		if (!customers) customers = await get<Customer[]>(`/api/companies/${cid}/customers`).catch((e) => (toastError(e), []));
	}
	function pick(c: Customer | null) {
		// The walk-in customer is the default; choosing it explicitly is the same.
		customer = c && c.id !== pos?.settings.walk_in_customer_id ? c : null;
		customersOpen = false;
	}

	// --- Payment and receipt ---------------------------------------------------------------------------
	let payOpen = $state(false);
	let card = $state('');
	let cash = $state('');
	let payError = $state('');
	const pay = $derived(tenderState(totals.tax_inclusive, card, cash));
	let receipt = $state<Receipt | null>(null);
	let receiptOpen = $state(false);
	let receiptEl = $state<HTMLElement>();

	function startPay() {
		card = '';
		cash = '';
		payError = '';
		payOpen = true;
	}
	async function complete() {
		busy = true;
		payError = '';
		try {
			const r = await post<Receipt>(`${base}/sales`, {
				customer_id: customer?.id,
				lines: cart.map((c) => ({ item_id: c.item.id, quantity: c.quantity, discount_percent: compound(c.discount, orderDiscount) || undefined })),
				payments: tenders(card, cash)
			});
			payOpen = false;
			cartOpen = false;
			clearCart();
			show(r);
			toast(t('pos.sold', { number: r.document.number ?? '' }));
			refresh();
		} catch (e) {
			payError = describe(e);
		} finally {
			busy = false;
		}
	}
	function show(r: Receipt) {
		receipt = r;
		receiptOpen = true;
	}

	// --- Refunds ---------------------------------------------------------------------------------------
	let refundOpen = $state(false);
	let refundNo = $state('');
	let sale = $state<Receipt | null>(null);
	let back = $state<string[]>([]);
	let refundMethod = $state<'cash' | 'card'>('cash');
	let refundReason = $state('');
	let refundError = $state('');
	const recent = $derived((session?.documents ?? []).filter((d) => d.kind === 'invoice').slice(0, 8));
	const refundLines = $derived(
		sale ? back.map((qty, i) => ({ line: i, quantity: qty.trim() })).filter((l) => Number(l.quantity) > 0) : []
	);
	const refundTotal = $derived(
		sale ? computeTotals(refundLines.map((l) => ({ ...sale!.document.lines[l.line]!, quantity: l.quantity }))).tax_inclusive : '0.00'
	);

	function startRefund() {
		refundNo = '';
		sale = null;
		refundReason = '';
		refundError = '';
		refundOpen = true;
	}
	async function findSale(id?: string) {
		refundError = '';
		try {
			let target = id;
			if (!target) {
				const want = refundNo.trim().toLowerCase();
				const list = await get<InvoiceSummary[]>(`/api/companies/${cid}/invoices?kind=invoice`);
				target = list.find((s) => s.number?.toLowerCase() === want)?.id;
			}
			if (!target) return void (refundError = t('pos.no_receipt'));
			sale = await get<Receipt>(`${base}/sales/${target}`);
			back = sale.document.lines.map(() => '');
		} catch (e) {
			refundError = e instanceof ApiError && e.status === 404 ? t('pos.no_receipt') : errorText(e);
		}
	}
	const left = (i: number) => round4(Number(sale!.document.lines[i]!.quantity) - Number(sale!.returned[i] ?? 0));
	async function doRefund() {
		busy = true;
		refundError = '';
		try {
			const r = await post<Receipt>(`${base}/sales/${sale!.document.id}/refund`, {
				lines: refundLines,
				method: refundMethod,
				reason: refundReason.trim() || undefined
			});
			refundOpen = false;
			show(r);
			toast(t('pos.refunded', { number: r.document.number ?? '' }));
			refresh();
		} catch (e) {
			refundError = describe(e);
		} finally {
			busy = false;
		}
	}

	// --- Cash in and out, closing -----------------------------------------------------------------------
	let cashOpen = $state(false);
	let moveKind = $state<'in' | 'out'>('in');
	let moveAmount = $state('');
	let moveReason = $state('');
	let moveErrors = $state<Record<string, string>>({});
	async function moveCash(e: SubmitEvent) {
		e.preventDefault();
		busy = true;
		moveErrors = {};
		try {
			const s = await post<Session>(`${base}/sessions/${session!.id}/cash`, { kind: moveKind, amount: moveAmount.trim(), reason: moveReason.trim() });
			pos = { ...pos!, session: s };
			cashOpen = false;
			moveAmount = moveReason = '';
			toast(t('pos.cash_saved'));
		} catch (err) {
			moveErrors = fieldErrors(err);
			if (!Object.keys(moveErrors).length) toastError(err);
		} finally {
			busy = false;
		}
	}

	let closeOpen = $state(false);
	let counted = $state('');
	let closeNote = $state('');
	let closeErrors = $state<Record<string, string>>({});
	let closed = $state<Session | null>(null);
	// Expected cash can be negative (refunds above takings): negate the string, never prefix a second minus.
	const negate = (v: string) => (v.startsWith('-') ? v.slice(1) : `-${v}`);
	const diff = $derived(session && counted.trim() ? sumAmounts([counted, negate(session.report.expected_cash)]) : null);
	async function closeSession(e: SubmitEvent) {
		e.preventDefault();
		busy = true;
		closeErrors = {};
		try {
			closed = await post<Session>(`${base}/sessions/${session!.id}/close`, { counted: counted.trim(), note: closeNote.trim() || undefined });
			pos = { ...pos!, session: null };
			closeOpen = false;
			counted = closeNote = '';
			toast(t('pos.closed'));
		} catch (err) {
			closeErrors = fieldErrors(err);
			if (!Object.keys(closeErrors).length) toastError(err);
		} finally {
			busy = false;
		}
	}
	async function report(s: Session) {
		try {
			downloadBlob(await getBlob(`${base}/sessions/${s.id}/report`), reportFile(s));
		} catch (e) {
			toastError(e);
		}
	}
	const signed = (d: string | null) => (d && Number(d) > 0 ? t('pos.over') : d && Number(d) < 0 ? t('pos.short') : '');
</script>

<svelte:head><title>{t('pos.title')} · {t('app.name')}</title></svelte:head>
<svelte:window onkeydown={onKey} />

<div class="pos">
	<header class="bar">
		<a class="btn ghost sm exit" href="/c/{cid}" aria-label={t('pos.exit')}><Icon name="chevron" size={16} /><span class="hide-sm">{t('pos.exit')}</span></a>
		<div class="grow title">
			<span class="strong">{t('pos.title')}</span>
			{#if session}<span class="muted small">{zNumber(session.number)}{session.register ? ` · ${session.register}` : ''} · {session.cashier}</span>{/if}
		</div>
		{#if session}
			{#if pos?.can_refund}<button class="btn sm" onclick={startRefund} aria-label={t('pos.refund')}><Icon name="refresh" size={16} /><span class="hide-sm">{t('pos.refund')}</span></button>{/if}
			<button class="btn sm" onclick={() => (cashOpen = true)} aria-label={t('pos.cash_move')}><Icon name="wallet" size={16} /><span class="hide-sm">{t('pos.cash_move')}</span></button>
			<button class="btn sm" onclick={() => ((closeOpen = true), (closed = null))} aria-label={t('pos.close')}><Icon name="lock" size={16} /><span class="hide-sm">{t('pos.close')}</span></button>
		{/if}
		<a class="btn ghost sm icon" href="/c/{cid}/pos/sessions" title={t('pos.sessions')} aria-label={t('pos.sessions')}><Icon name="sliders" size={18} /></a>
	</header>

	{#if error}
		<div class="center"><div class="alert danger" role="alert">{error}</div></div>
	{:else if !pos}
		<div class="center" aria-busy="true"><div class="skeleton" style="height: 240px; width: min(420px, 90vw)"></div></div>
	{:else if !canSell}
		<div class="center"><div class="card narrow"><p>{t('pos.no_role')}</p></div></div>
	{:else if !session}
		<div class="center">
			<form class="card narrow stack loose" onsubmit={openSession}>
				<div class="stack tight">
					<h1>{t('pos.open_title')}</h1>
					<p class="muted">{t('pos.open_sub')}</p>
				</div>
				{#if closed}
					<div class="alert ok row between">
						<span>{t('pos.closed')} · {zNumber(closed.number)} · {t('pos.difference')} {money(closed.report.difference)} {signed(closed.report.difference)}</span>
						<button type="button" class="btn sm" onclick={() => report(closed!)}><Icon name="download" size={16} />{t('pos.z_report')}</button>
					</div>
				{/if}
				<Field id="pos-float" label={t('pos.float')} bind:value={float} inputmode="decimal" dir="ltr" placeholder="0.00" error={openErrors.float} />
				<Field id="pos-register" label={t('pos.register')} bind:value={register} optional maxlength={60} hint={t('pos.register_hint')} error={openErrors.register} />
				<button class="btn primary block big" type="submit" disabled={busy}>{t('pos.open')}</button>
			</form>
		</div>
	{:else}
		<div class="till">
			<section class="catalogue" aria-label={t('nav.items')}>
				<div class="row search">
					<input
						class="grow"
						type="search"
						bind:this={searchEl}
						bind:value={q}
						onkeydown={onSearchKey}
						placeholder={t('pos.search')}
						aria-label={t('pos.search')}
						autocomplete="off"
					/>
					<button class="btn icon" onclick={() => (scanOpen = true)} title={t('pos.scan')} aria-label={t('pos.scan')}><Icon name="camera" /></button>
				</div>
				{#if categories.length}
					<div class="tabs cats" role="tablist" aria-label={t('items.category')}>
						<button role="tab" aria-selected={!category} onclick={() => (category = '')}>{t('pos.all')}</button>
						{#each categories as c (c)}
							<button role="tab" aria-selected={category === c} onclick={() => (category = c)}>{c}</button>
						{/each}
					</div>
				{/if}
				{#if !items.length}
					<p class="empty">{t('pos.no_items')}</p>
				{:else if !shown.length}
					<p class="empty">{t('items.none_found')}</p>
				{:else}
					<div class="tiles">
						{#each shown as i (i.id)}
							<button class="tile" onclick={() => add(i)}>
								<span class="tname">{i.name}</span>
								<span class="row between">
									<span class="strong">{money(shelf.get(i.id))}</span>
									{#if i.stock}<span class="badge {i.stock.low ? 'warn' : ''}">{num(i.stock.on_hand)}</span>{/if}
								</span>
							</button>
						{/each}
					</div>
				{/if}
			</section>

			<aside class="cart" class:open={cartOpen} aria-label={t('pos.cart')}>
				<div class="row between cust">
					<div class="stack tiny grow">
						<span class="strong ellipsis">{customer ? customer.name : t('pos.walk_in')}</span>
						<span class="small muted">{customer && !consumer(customer) ? t('pos.b2b_note') : t('pos.b2c_note')}</span>
					</div>
					<button class="btn sm" onclick={chooseCustomer}><Icon name="users" size={16} />{t('pos.change_customer')}</button>
					<button class="btn sm icon only-sm" onclick={() => (cartOpen = false)} aria-label={t('common.close')}><Icon name="x" size={16} /></button>
				</div>

				<div class="lines">
					{#if !cart.length}
						<p class="muted small pad">{t('pos.cart_empty')}</p>
					{/if}
					{#each cart as c, i (i)}
						<div class="line">
							<div class="row between">
								<span class="strong grow ellipsis">{c.item.name}</span>
								<span class="strong num">{money(lineGross(totals, i))}</span>
							</div>
							<div class="row">
								<button class="btn sm icon" onclick={() => step(i, -1)} aria-label={t('pos.less')}>−</button>
								<input class="qty" bind:value={c.quantity} inputmode="decimal" dir="ltr" aria-label={t('pos.qty')} aria-invalid={!(Number(c.quantity) > 0)} />
								<button class="btn sm icon" onclick={() => step(i, 1)} aria-label={t('pos.more')}>+</button>
								<span class="small muted grow">× {money(shelf.get(c.item.id))}</span>
								{#if Number(limit) > 0}
									<input class="disc" bind:value={c.discount} inputmode="decimal" dir="ltr" placeholder="%" aria-label={t('pos.line_discount')} aria-invalid={!percentOk(c.discount)} title={t('pos.discount_max', { n: limit })} />
								{/if}
								<button class="btn ghost sm icon" onclick={() => cart.splice(i, 1)} aria-label={t('pos.remove')}><Icon name="trash" size={16} /></button>
							</div>
						</div>
					{/each}
				</div>

				<div class="sum stack tight">
					{#if Number(limit) > 0 && cart.length}
						<label class="row between small">
							<span class="muted">{t('pos.order_discount')} · {t('pos.discount_max', { n: limit })}</span>
							<input class="disc" bind:value={orderDiscount} inputmode="decimal" dir="ltr" placeholder="%" aria-invalid={!percentOk(orderDiscount)} />
						</label>
					{/if}
					{#if overLimit}<p class="err" role="alert">{t('pos.discount_over', { n: limit })}</p>{/if}
					<div class="row between small muted"><span>{t('pos.subtotal')}</span><span class="num">{money(totals.tax_exclusive)}</span></div>
					{#each totals.breakdown as b (b.category)}
						<div class="row between small muted"><span>{t('pos.vat_line', { rate: b.rate !== null ? `${b.rate}%` : tc('tax', b.category) })}</span><span class="num">{money(b.tax)}</span></div>
					{/each}
					<div class="row between total"><span>{t('pos.total')}</span><span class="num">{money(totals.tax_inclusive)}</span></div>
					<div class="row">
						{#if cart.length}<button class="btn" onclick={clearCart}>{t('pos.clear')}</button>{/if}
						<button class="btn primary big grow" disabled={!cart.length || overLimit || badInput} onclick={startPay}>
							{t('pos.pay', { amount: money(totals.tax_inclusive) })}
						</button>
					</div>
				</div>
			</aside>

			<button class="cartbar only-sm" onclick={() => (cartOpen = true)} hidden={cartOpen}>
				<Icon name="cart" /><span class="grow">{t('pos.cart')} · {t('pos.items_n', { n: cart.length })}</span><span class="strong">{money(totals.tax_inclusive)}</span>
			</button>
		</div>
	{/if}
</div>

<Modal bind:open={scanOpen} title={t('pos.scan')}>
	{#if scanOpen}<BarcodeScanner onscan={scan} />{/if}
</Modal>

<Modal bind:open={customersOpen} title={t('pos.choose_customer')}>
	<div class="stack">
		<input type="search" bind:value={cq} placeholder={t('pos.customer_search')} aria-label={t('pos.customer_search')} />
		<ul class="list picks">
			<li><button class="pick" onclick={() => pick(null)}><span class="grow strong">{t('pos.walk_in')}</span><span class="badge">{t('pos.b2c_note')}</span></button></li>
			{#each matching.filter((c) => c.id !== pos?.settings.walk_in_customer_id) as c (c.id)}
				<li>
					<button class="pick" onclick={() => pick(c)}>
						<span class="grow stack tiny"><span class="strong">{c.name}</span>{#if c.trn}<span class="small muted mono">{c.trn}</span>{/if}</span>
						<span class="badge {consumer(c) ? '' : 'info'}">{consumer(c) ? t('pos.b2c_note') : t('pos.b2b_note')}</span>
					</button>
				</li>
			{/each}
		</ul>
	</div>
</Modal>

<Modal bind:open={payOpen} title={t('pos.pay_title')}>
	<div class="stack loose">
		<div class="due"><span class="muted">{t('pos.due')}</span><span class="amount">{money(totals.tax_inclusive)}</span></div>
		<div class="grid c2">
			<Field id="pay-cash" label={t('pos.cash_received')} bind:value={cash} inputmode="decimal" dir="ltr" placeholder="0.00" />
			<Field id="pay-card" label={t('pos.card_amount')} bind:value={card} inputmode="decimal" dir="ltr" placeholder="0.00" />
		</div>
		<div class="row">
			<button class="btn sm" onclick={() => ((cash = sumAmounts([totals.tax_inclusive, `-${card || '0'}`])), undefined)}>{t('pos.exact_cash')}</button>
			{#each quickCash(totals.tax_inclusive) as note (note)}
				<button class="btn sm" onclick={() => (cash = note)}>{money(note)}</button>
			{/each}
			<button class="btn sm" onclick={() => ((card = totals.tax_inclusive), (cash = ''))}>{t('pos.all_card')}</button>
		</div>
		{#if pay.error === 'card_over'}
			<p class="err" role="alert">{t('pos.card_over')}</p>
		{:else if Number(pay.left) > 0}
			<div class="row between"><span>{t('pos.left')}</span><span class="strong num">{money(pay.left)}</span></div>
		{:else if Number(pay.change) > 0}
			<div class="row between change"><span>{t('pos.change')}</span><span class="num">{money(pay.change)}</span></div>
		{/if}
		{#if payError}<div class="alert danger" role="alert">{payError}</div>{/if}
		<button class="btn primary block big" disabled={busy || !!pay.error || Number(pay.left) > 0} onclick={complete}>{t('pos.complete')}</button>
	</div>
</Modal>

<Modal bind:open={receiptOpen} title={t('pos.receipt')}>
	{#if receipt}
		<div class="stack">
			<div class="paper"><PosReceipt {receipt} bind:el={receiptEl} /></div>
			<div class="row end">
				<button class="btn" onclick={() => receiptEl && printReceipt(receiptEl)}><Icon name="printer" size={18} />{t('pos.print')}</button>
				<button class="btn primary" onclick={() => ((receiptOpen = false), searchEl?.focus())}>{t('pos.new_sale')}</button>
			</div>
		</div>
	{/if}
</Modal>

<Modal bind:open={refundOpen} title={t('pos.refund_title')}>
	<div class="stack loose">
		<form class="row" onsubmit={(e) => (e.preventDefault(), findSale())}>
			<input class="grow" bind:value={refundNo} placeholder={t('pos.receipt_number')} aria-label={t('pos.receipt_number')} dir="ltr" autocomplete="off" />
			<button class="btn" type="submit" disabled={!refundNo.trim()}><Icon name="search" size={16} />{t('pos.find')}</button>
		</form>
		{#if !sale && recent.length}
			<div class="stack tight">
				<span class="label">{t('pos.recent')}</span>
				<div class="row">
					{#each recent as d (d.id)}<button class="btn sm" onclick={() => findSale(d.id)}><span class="mono">{d.number}</span> · {money(d.total)}</button>{/each}
				</div>
			</div>
		{/if}
		{#if sale}
			<div class="stack tight">
				<span class="strong mono">{sale.document.number}</span>
				{#each sale.document.lines as l, i (i)}
					<div class="row between rline">
						<span class="grow stack tiny">
							<span>{l.name || l.description}</span>
							<span class="small muted">{t('pos.sold_qty', { n: num(l.quantity) })}{Number(sale.returned[i]) > 0 ? ` · ${t('pos.returned_qty', { n: num(sale.returned[i]!) })}` : ''}</span>
						</span>
						<input class="qty" bind:value={back[i]} inputmode="decimal" dir="ltr" placeholder="0" aria-label="{t('pos.return_qty')}: {l.name || l.description}" disabled={Number(left(i)) <= 0} />
						<button class="btn sm" onclick={() => (back[i] = left(i))} disabled={Number(left(i)) <= 0}>{t('pos.all')}</button>
					</div>
				{/each}
			</div>
			<div class="tabs seg" role="tablist" aria-label={t('pos.refund_method')}>
				{#each ['cash', 'card'] as const as m (m)}
					<button role="tab" aria-selected={refundMethod === m} onclick={() => (refundMethod = m)}>{tc('pos.tender', m)}</button>
				{/each}
			</div>
			<Field id="refund-reason" label={t('pos.refund_reason')} bind:value={refundReason} optional maxlength={500} />
			<button class="btn primary block big" disabled={busy || !refundLines.length} onclick={doRefund}>{t('pos.refund_total', { amount: money(refundTotal) })}</button>
		{/if}
		{#if refundError}<div class="alert danger" role="alert">{refundError}</div>{/if}
	</div>
</Modal>

<Modal bind:open={cashOpen} title={t('pos.cash_move')}>
	<form class="stack loose" onsubmit={moveCash}>
		<div class="tabs seg" role="tablist" aria-label={t('pos.cash_move')}>
			<button type="button" role="tab" aria-selected={moveKind === 'in'} onclick={() => (moveKind = 'in')}>{t('pos.cash_in')}</button>
			<button type="button" role="tab" aria-selected={moveKind === 'out'} onclick={() => (moveKind = 'out')}>{t('pos.cash_out')}</button>
		</div>
		<Field id="mv-amount" label={t('pos.amount')} bind:value={moveAmount} inputmode="decimal" dir="ltr" placeholder="0.00" error={moveErrors.amount} />
		<Field id="mv-reason" label={t('pos.reason')} bind:value={moveReason} maxlength={200} hint={t('pos.cash_hint')} error={moveErrors.reason} />
		<button class="btn primary block" type="submit" disabled={busy || !moveAmount.trim() || !moveReason.trim()}>{moveKind === 'in' ? t('pos.cash_in') : t('pos.cash_out')}</button>
	</form>
</Modal>

<Modal bind:open={closeOpen} title={t('pos.close_title')}>
	{#if session}
		{@const r = session.report}
		<form class="stack loose" onsubmit={closeSession}>
			<dl class="facts">
				<dt>{t('pos.sales_n')}</dt><dd class="num">{r.sales} · {money(r.gross_sales)}</dd>
				<dt>{t('pos.refunds_n')}</dt><dd class="num">{r.refunds} · {money(r.refunded)}</dd>
				{#each r.tenders as tn (tn.method)}<dt>{tc('pos.tender', tn.method)}</dt><dd class="num">{money(sumAmounts([tn.sales, `-${tn.refunds}`]))}</dd>{/each}
				<dt>{t('pos.float_short')}</dt><dd class="num">{money(r.float)}</dd>
				<dt>{t('pos.cash_in')} / {t('pos.cash_out')}</dt><dd class="num">{money(r.cash_in)} / {money(r.cash_out)}</dd>
				<dt class="strong">{t('pos.expected')}</dt><dd class="num strong">{money(r.expected_cash)}</dd>
			</dl>
			<Field id="close-counted" label={t('pos.counted')} bind:value={counted} inputmode="decimal" dir="ltr" placeholder="0.00" hint={t('pos.close_hint')} error={closeErrors.counted} />
			{#if diff !== null}
				<div class="row between"><span>{t('pos.difference')}</span><span class="strong num">{money(diff)} {signed(diff)}</span></div>
			{/if}
			<Field id="close-note" label={t('pos.reason')} bind:value={closeNote} optional maxlength={500} />
			<div class="row between">
				<button type="button" class="btn" onclick={() => report(session!)}><Icon name="download" size={16} />{t('pos.x_report')}</button>
				<button class="btn primary" type="submit" disabled={busy || !counted.trim()}>{t('pos.close')}</button>
			</div>
		</form>
	{/if}
</Modal>

<style>
	.pos {
		position: fixed;
		inset: 0;
		z-index: 40;
		display: grid;
		grid-template-rows: auto 1fr;
		background: var(--bg);
		overflow: hidden;
	}
	.bar {
		display: flex;
		align-items: center;
		gap: var(--s1);
		padding: 10px var(--s2);
		padding-block-start: max(10px, env(safe-area-inset-top));
		border-block-end: 1px solid var(--border);
		background: var(--surface);
	}
	.exit :global(svg) {
		transform: scaleX(-1);
	}
	.title {
		display: flex;
		flex-direction: column;
		min-width: 0;
	}
	.title > span {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.center {
		display: grid;
		place-items: center;
		padding: var(--s3) var(--s2);
		overflow-y: auto;
	}
	.narrow {
		width: min(460px, 100%);
	}
	.btn.big {
		min-height: 56px;
		font-size: 1.05rem;
	}
	.till {
		display: grid;
		grid-template-columns: minmax(0, 1fr) minmax(340px, 420px);
		min-height: 0;
	}
	.catalogue {
		display: flex;
		flex-direction: column;
		gap: var(--s2);
		padding: var(--s2);
		min-height: 0;
		overflow-y: auto;
	}
	.search input {
		min-height: 52px;
		font-size: 1.05rem;
	}
	.cats {
		margin: 0;
		flex: none;
	}
	.tiles {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(150px, 1fr));
		gap: var(--s1);
	}
	.tile {
		display: flex;
		flex-direction: column;
		justify-content: space-between;
		gap: var(--s1);
		min-height: 96px;
		padding: 14px;
		border: 1px solid var(--border);
		border-radius: var(--radius);
		background: var(--surface);
		color: var(--text);
		font: inherit;
		text-align: start;
		cursor: pointer;
		transition:
			transform 0.15s var(--ease),
			border-color 0.2s var(--ease);
	}
	.tile:hover {
		border-color: var(--border-strong);
	}
	.tile:active {
		transform: scale(0.97);
	}
	.tname {
		display: -webkit-box;
		-webkit-line-clamp: 2;
		line-clamp: 2;
		-webkit-box-orient: vertical;
		overflow: hidden;
		font-weight: 500;
	}
	.cart {
		display: flex;
		flex-direction: column;
		min-height: 0;
		border-inline-start: 1px solid var(--border);
		background: var(--surface);
	}
	.cust {
		padding: var(--s2);
		border-block-end: 1px solid var(--border);
		flex-wrap: nowrap;
	}
	.lines {
		flex: 1;
		overflow-y: auto;
		padding: 0 var(--s2);
	}
	.pad {
		padding: var(--s2) 0;
	}
	.line {
		display: flex;
		flex-direction: column;
		gap: 6px;
		padding: 12px 0;
		border-block-end: 1px solid var(--border);
	}
	.qty {
		width: 72px;
		min-height: 36px;
		padding: 4px 8px;
		text-align: center;
	}
	.disc {
		width: 64px;
		min-height: 36px;
		padding: 4px 8px;
		text-align: center;
	}
	.sum {
		padding: var(--s2);
		padding-block-end: max(var(--s2), env(safe-area-inset-bottom));
		border-block-start: 1px solid var(--border);
	}
	.total {
		font-size: 1.35rem;
		font-weight: 600;
	}
	.stack.tiny {
		gap: 2px;
	}
	.ellipsis {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.only-sm {
		display: none;
	}
	.cartbar {
		align-items: center;
		gap: var(--s1);
		margin: var(--s1) var(--s2);
		margin-block-end: max(var(--s1), env(safe-area-inset-bottom));
		min-height: 56px;
		padding: 0 20px;
		border: 0;
		border-radius: 999px;
		background: var(--accent);
		color: var(--accent-contrast);
		font: inherit;
		font-weight: 500;
		cursor: pointer;
	}
	.due {
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: 4px;
	}
	.due .amount {
		font-size: 2.2rem;
		font-weight: 600;
		font-variant-numeric: tabular-nums;
	}
	.change {
		font-size: 1.3rem;
		font-weight: 600;
		color: var(--ok);
	}
	.paper {
		padding: var(--s2);
		border-radius: var(--radius);
		background: #fff;
		overflow-x: auto;
	}
	.picks {
		max-height: 50vh;
		overflow-y: auto;
	}
	.pick {
		display: flex;
		align-items: center;
		gap: var(--s1);
		width: 100%;
		min-height: var(--tap);
		padding: 10px 12px;
		border: 0;
		border-radius: var(--radius-sm);
		background: none;
		color: inherit;
		font: inherit;
		text-align: start;
		cursor: pointer;
	}
	.pick:hover {
		background: var(--surface-2);
	}
	.rline {
		flex-wrap: nowrap;
	}
	.seg {
		margin: 0;
	}
	.facts {
		display: grid;
		grid-template-columns: 1fr auto;
		gap: 8px 16px;
		margin: 0;
	}
	.facts dd {
		margin: 0;
	}
	@media (max-width: 899px) {
		.till {
			grid-template-columns: 1fr;
			grid-template-rows: 1fr auto;
		}
		.only-sm {
			display: inline-flex;
		}
		.cartbar[hidden] {
			display: none;
		}
		.cart {
			display: none;
			border: 0;
		}
		.cart.open {
			display: flex;
			position: fixed;
			inset: 0;
			z-index: 41;
		}
		.hide-sm {
			display: none;
		}
	}
</style>
