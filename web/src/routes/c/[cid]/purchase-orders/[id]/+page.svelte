<script lang="ts">
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { goto } from '$app/navigation';
	import { ApiError, del, downloadBlob, get, getBlob, post } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { canWrite, errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, dateTime, money, num, today } from '#lib/format.ts';
	import { PO_TONE, type PurchaseOrder } from '#lib/purchasing.ts';
	import { countryName } from '#lib/countries.ts';
	import { i18n } from '#lib/i18n/index.svelte.ts';
	import PoForm from '#lib/components/PoForm.svelte';
	import Field from '#lib/components/Field.svelte';
	import Modal from '#lib/components/Modal.svelte';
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

	async function act(name: string, run: () => Promise<PurchaseOrder>, done: string) {
		busy = name;
		try {
			po = await run();
			toast(t(done as 'po.saved'));
			return true;
		} catch (e) {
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
			po = await post<PurchaseOrder>(`${base}/email`, { to, message: mail.message.trim() || undefined });
			emailOpen = false;
			toast(t('po.sent_toast'));
		} catch (err) {
			mailErrs = fieldErrors(err);
			toastError(err);
		} finally {
			busy = '';
		}
	}

	// --- Receive -------------------------------------------------------------------------------------
	let receiveOpen = $state(false);
	let rcv = $state<{ date: string; qty: string[]; lots: LotLine[][] }>({ date: today(), qty: [], lots: [] });
	let rcvErrs = $state<Record<string, string>>({});
	// Batches, serial numbers and bins of what arrives (tracked items, locations with bins).
	let catalogue = $state<Item[]>([]);
	let locs = $state<Locations | null>(null);
	const trackingOf = (i: number) => catalogue.find((x) => x.id === po?.lines[i]?.item_id)?.tracking ?? 'none';
	const rcvBins = $derived(locs?.locations.find((l) => l.id === (po?.location_id || locs?.default_location_id))?.bins ?? []);
	const lotsFor = (i: number) => !!po?.lines[i]?.item_id && catalogue.find((x) => x.id === po!.lines[i]!.item_id)?.track_stock && (trackingOf(i) !== 'none' || rcvBins.length > 0);
	const outstanding = (i: number) => {
		const l = po!.lines[i]!;
		return Math.max(0, Number(l.quantity) - Number(l.received ?? 0));
	};
	function openReceive() {
		rcv = { date: today(), qty: po!.lines.map((_, i) => String(outstanding(i))), lots: po!.lines.map(() => []) };
		rcvErrs = {};
		receiveOpen = true;
		if (!locs) {
			get<Item[]>(`/api/companies/${cid}/items`).then((x) => (catalogue = x), () => {});
			get<Locations>(`/api/companies/${cid}/stock/locations`).then((x) => (locs = x), () => {});
		}
	}
	async function receive(e: SubmitEvent) {
		e.preventDefault();
		const lines = rcv.qty
			.map((q, line) => ({ line, quantity: q.trim() || '0', lots: lotsFor(line) && rcv.lots[line]?.length ? rcv.lots[line] : undefined }))
			.filter((l) => Number(l.quantity) !== 0);
		busy = 'receive';
		try {
			po = await post<PurchaseOrder>(`${base}/receive`, { date: rcv.date, lines });
			receiveOpen = false;
			toast(t('po.received_toast'));
		} catch (err) {
			// The server reports positions in the list it got; map them back to order lines.
			const raw = fieldErrors(err);
			rcvErrs = Object.fromEntries(
				Object.entries(raw).map(([k, v]) => {
					const m = /^lines\.(\d+)\.(.*)$/.exec(k);
					const line = m && lines[Number(m[1])]?.line;
					return [m ? (m[2]!.startsWith('lots') ? `l${line}.${m[2]}` : `qty.${line}`) : k, v];
				})
			);
			toastError(err);
		} finally {
			busy = '';
		}
	}

	// --- Bill ----------------------------------------------------------------------------------------
	let billOpen = $state(false);
	let bill = $state({ date: today(), document_number: '' });
	async function makeBill(e: SubmitEvent) {
		e.preventDefault();
		busy = 'bill';
		try {
			const send = (allow_duplicate: boolean) =>
				post<{ purchase_order: PurchaseOrder; expense: { id: string } }>(`${base}/bill`, {
					date: bill.date,
					document_number: bill.document_number.trim() || undefined,
					allow_duplicate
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
			toastError(err);
		} finally {
			busy = '';
		}
	}

	async function cancel() {
		if (!(await ask({ title: t('po.cancel_title'), body: t('po.cancel_body'), confirm: t('po.cancel'), danger: true }))) return;
		await act('cancel', () => post<PurchaseOrder>(`${base}/cancel`), 'po.cancelled_toast');
	}

	async function remove() {
		if (!(await ask({ title: t('po.delete_title'), body: t('po.delete_body'), confirm: t('common.delete'), danger: true }))) return;
		try {
			await del(base);
			toast(t('po.deleted'));
			await goto(`/c/${cid}/purchase-orders`);
		} catch (e) {
			toastError(e);
		}
	}

	const is = (...s: string[]) => !!po && s.includes(po.status);
	const lineNet = (q: string | undefined, price: string) => (Number(q ?? 0) * Number(price)).toFixed(2);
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
				<a href="/c/{cid}/purchase-orders" class="small">← {t('po.title')}</a>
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
						<button class="btn" onclick={() => act('sent', () => post<PurchaseOrder>(`${base}/mark-sent`), 'po.saved')} disabled={!!busy}>{t('po.mark_sent')}</button>
					{/if}
					{#if is('sent', 'partially_received')}
						<button class="btn" onclick={openReceive} disabled={!!busy}><Icon name="box" size={18} />{t('po.receive')}</button>
					{/if}
					{#if is('sent', 'partially_received', 'received')}
						<button class="btn primary" onclick={() => ((bill = { date: today(), document_number: '' }), (billOpen = true))} disabled={!!busy}>
							<Icon name="receipt" size={18} />{t('po.bill')}
						</button>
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

		{#if po.supplier_ack}
			<div class="alert {po.supplier_ack.decision === 'accepted' ? 'ok' : 'danger'}" role="status">
				<strong>{tc('sup.ack', po.supplier_ack.decision)}</strong> · {dateTime(po.supplier_ack.at)}
				{#if po.supplier_ack.note}<br />{t('sup.ack_note', { note: po.supplier_ack.note })}{/if}
			</div>
		{/if}

		{#if po.status === 'draft' && canWrite()}
			{#key po.updated_at}
				<PoForm {cid} order={po} onsaved={(x) => (po = x)} />
			{/key}
		{:else}
			{#key po.updated_at}<div class="cf"><CustomValues {cid} object="purchase_order" id={po.id} values={po.custom_fields} editable={canWrite()} /></div>{/key}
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
										<td class="num">{money(l.unit_price, po.currency)}</td>
										<td>{tc('tax', l.tax_category)}</td>
										<td class="num">{money(lineNet(l.quantity, l.unit_price), po.currency)}</td>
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

				{#if po.receipts.length}
					<aside class="card stack">
						<h2>{t('po.receipts')}</h2>
						<ul class="stack tight receipts">
							{#each po.receipts as r, i (i)}
								<li class="stack tight">
									<span class="small muted">{t('po.receipt_by', { date: date(r.date), name: r.by })}</span>
									{#each r.lines as x (x.line)}<span>{num(x.quantity)} × {po.lines[x.line]?.description}</span>{/each}
								</li>
							{/each}
						</ul>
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
		<Field id="po-mail-msg" label={t('po.email_message')} type="textarea" rows={3} bind:value={mail.message} error={mailErrs.message} />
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
				<table class="table">
					<thead>
						<tr><th>{t('po.description')}</th><th class="num">{t('po.ordered')}</th><th class="num">{t('po.outstanding')}</th><th class="num">{t('po.received')}</th></tr>
					</thead>
					<tbody>
						{#each po.lines as l, i (i)}
							<tr>
								<td>{l.description}</td>
								<td class="num">{num(l.quantity)}</td>
								<td class="num">{num(String(outstanding(i)))}</td>
								<td class="num">
									<input class="qty" aria-label="{t('po.received')}: {l.description}" inputmode="decimal" dir="ltr" bind:value={rcv.qty[i]} disabled={outstanding(i) === 0} aria-invalid={!!rcvErrs[`qty.${i}`]} />
									{#if rcvErrs[`qty.${i}`]}<span class="err small" role="alert">{tc('v', rcvErrs[`qty.${i}`])}</span>{/if}
								</td>
							</tr>
							{#if lotsFor(i) && outstanding(i) > 0 && Number(rcv.qty[i]) > 0}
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
			{#if rcvErrs.lines}<div class="alert danger" role="alert">{tc('v', rcvErrs.lines)}</div>{/if}
			<div class="row end">
				<button type="button" class="btn ghost" onclick={() => (receiveOpen = false)}>{t('common.cancel')}</button>
				<button class="btn primary" type="submit" disabled={busy === 'receive'}><Icon name="box" size={18} />{t('po.receive')}</button>
			</div>
		</form>
	{/if}
</Modal>

<Modal bind:open={billOpen} title={t('po.bill_title')}>
	<form class="stack" onsubmit={makeBill} novalidate>
		<p class="small muted">{t('po.bill_hint')}</p>
		<Field id="po-bill-date" label={t('po.bill_date')} type="date" bind:value={bill.date} />
		<Field id="po-bill-number" label={t('po.bill_number')} bind:value={bill.document_number} optional dir="ltr" />
		<div class="row end">
			<button type="button" class="btn ghost" onclick={() => (billOpen = false)}>{t('common.cancel')}</button>
			<button class="btn primary" type="submit" disabled={busy === 'bill'}><Icon name="receipt" size={18} />{t('po.bill')}</button>
		</div>
	</form>
</Modal>

<style>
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
		width: 96px;
		text-align: end;
	}
	.receive-date {
		max-width: 220px;
	}
</style>
