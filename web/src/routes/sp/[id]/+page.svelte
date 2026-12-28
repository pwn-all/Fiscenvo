<script lang="ts">
	// Supplier portal (docs/SUPPLIERS.md): the orders a buyer sent this supplier (acknowledge or reject), its
	// invoices and their payment state, remittance advice, and an invoice to send against an order. The key is in
	// the URL fragment, which the browser never sends to the server; the page is decrypted here and nowhere else.
	import { onMount } from 'svelte';
	import BillAmounts from '#lib/components/BillAmounts.svelte';
	import { page } from '$app/state';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, dateTime, money } from '#lib/format.ts';
	import { link, PortalError, type Link } from '#lib/portal.ts';
	import { answerOrder, openSupplierPortal, sendInvoice, stillOwed, type SupplierOrder, type SupplierPortal } from '#lib/suppliers.ts';
	import LangSwitch from '#lib/components/LangSwitch.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import Icon from '#lib/components/Icon.svelte';

	type Tab = 'orders' | 'bills' | 'payments';
	let l = $state<Link | null>(null);
	let portal = $state<SupplierPortal | null>(null);
	let problem = $state<'gone' | 'bad' | 'error' | null>(null);
	let tab = $state<Tab>('orders');
	let busy = $state(false);
	let notice = $state('');

	onMount(async () => {
		try {
			l = await link(page.params.id!, location.hash.slice(1));
			portal = await openSupplierPortal(l);
		} catch (e) {
			problem = e instanceof PortalError && (e.code === 'gone' || e.code === 'bad') ? e.code : 'error';
		}
	});

	const p = $derived(portal?.page);
	// Only a plain hex colour reaches the style attribute.
	const brand = $derived(p?.buyer.brand_color && /^#[0-9a-f]{6}$/i.test(p.buyer.brand_color) ? p.buyer.brand_color : null);
	const answerOf = (o: SupplierOrder) => portal?.answers.find((a) => a.po_id === o.id)?.decision ?? o.answer;
	const canAnswer = (o: SupplierOrder) => !answerOf(o) && ['sent', 'partially_received', 'received'].includes(o.status);
	// A partly billed order takes the invoice for the rest (as `purchasing::allowed(status, "bill")`).
	const canSend = (o: SupplierOrder) => ['sent', 'partially_received', 'received', 'partially_billed'].includes(o.status);
	const openOrders = $derived(p ? p.orders.filter(canAnswer).length : 0);
	const owed = $derived(p ? stillOwed(p) : []);

	// --- Answer ---------------------------------------------------------------------------------------------
	let answering = $state<{ order: SupplierOrder; decision: 'accepted' | 'rejected' } | null>(null);
	let note = $state('');
	let answerOpen = $state(false);

	function startAnswer(order: SupplierOrder, decision: 'accepted' | 'rejected') {
		answering = { order, decision };
		note = '';
		answerOpen = true;
	}

	async function submitAnswer(e: SubmitEvent) {
		e.preventDefault();
		if (!l || !portal || !answering) return;
		const { order, decision } = answering;
		busy = true;
		notice = '';
		try {
			await answerOrder(l, order, decision, note);
			portal.answers = [...portal.answers, { po_id: order.id, decision, at: new Date().toISOString() }];
			notice = t('sp.answered', { number: order.number });
		} catch (err) {
			const code = err instanceof PortalError ? err.code : null;
			notice = code === 'changed' ? t('sp.order_changed', { number: order.number }) : code === 'closed' ? t('sp.order_closed') : t('err.unknown');
			if (code === 'changed') portal = await openSupplierPortal(l).catch(() => portal);
		} finally {
			busy = false;
			answerOpen = false;
		}
	}

	// --- Invoice --------------------------------------------------------------------------------------------
	let sending = $state<SupplierOrder | null>(null);
	let sendOpen = $state(false);
	let file = $state<File | null>(null);
	let fileError = $state('');

	function startSend(o: SupplierOrder) {
		sending = o;
		file = null;
		fileError = '';
		sendOpen = true;
	}

	const read = (f: File) =>
		new Promise<string>((resolve, reject) => {
			const r = new FileReader();
			r.onload = () => resolve(String(r.result));
			r.onerror = () => reject(r.error);
			r.readAsDataURL(f);
		});

	async function submitInvoice(e: SubmitEvent) {
		e.preventDefault();
		if (!l || !portal || !sending || !file) return;
		if (file.size > 5 * 1024 * 1024) {
			fileError = t('sp.err_large');
			return;
		}
		busy = true;
		fileError = '';
		try {
			await sendInvoice(l, sending.id, file.name, await read(file));
			notice = t('sp.sent', { number: sending.number });
			sendOpen = false;
			portal = await openSupplierPortal(l).catch(() => portal);
		} catch (err) {
			const code = err instanceof PortalError ? err.code : (err as Error).message;
			fileError =
				code === 'invalid_type' ? t('sp.err_type') : code === 'invalid_document' ? t('sp.err_document') : code === 'active_content' ? t('sp.err_active') : code === 'too_large' ? t('sp.err_large') : code === 'closed' ? t('sp.order_closed') : t('err.unknown');
		} finally {
			busy = false;
		}
	}

	const sentFor = (o: SupplierOrder) => (portal?.uploads ?? []).filter((u) => u.po_id === o.id);
</script>

<svelte:head>
	<title>{p ? `${p.buyer.name} · ${p.supplier.name}` : t('app.name')}</title>
	<meta name="robots" content="noindex, nofollow" />
	<meta name="referrer" content="no-referrer" />
</svelte:head>

<div class="portal" style:--brand={brand}>
	<header class="bar">
		<span class="row brandline">
			{#if p?.logo}<img class="logo" src={p.logo} alt="" />{/if}
			<span class="strong">{p ? p.buyer.name : t('app.name')}</span>
		</span>
		<LangSwitch compact />
	</header>

	{#if p && portal}
		<main class="stack body">
			<section class="stack tight">
				<p class="muted small">{t('sp.for', { supplier: p.supplier.name })}</p>
				<h1>{t('sp.title')}</h1>
			</section>

			<section class="grid kpis">
				{#each owed as o (o.currency)}
					{@const ahead = o.amount.startsWith('-')}
					<div class="card kpi"><span class="muted small">{t(ahead ? 'sp.ahead' : 'sp.owed')}</span><span class="value num">{money(ahead ? o.amount.slice(1) : o.amount, o.currency)}</span></div>
				{/each}
				{#if openOrders}
					<div class="card kpi"><span class="muted small">{t('sp.open_orders')}</span><span class="value">{openOrders}</span></div>
				{/if}
			</section>

			{#if notice}<div class="alert" role="status">{notice}</div>{/if}

			<div class="tabs seg" role="tablist" aria-label={t('sp.title')}>
				<button role="tab" aria-selected={tab === 'orders'} onclick={() => (tab = 'orders')}>
					{t('sp.tab_orders')}{#if openOrders}<span class="count">{openOrders}</span>{/if}
				</button>
				<button role="tab" aria-selected={tab === 'bills'} onclick={() => (tab = 'bills')}>{t('sp.tab_bills')}</button>
				<button role="tab" aria-selected={tab === 'payments'} onclick={() => (tab = 'payments')}>{t('sp.tab_payments')}</button>
			</div>

			{#if tab === 'orders'}
				{#if !p.orders.length}
					<section class="card empty"><p>{t('sp.no_orders')}</p></section>
				{:else}
					{#each p.orders as o (o.id)}
						{@const answer = answerOf(o)}
						<section class="card stack order">
							<div class="row between wrap">
								<span class="row wrap">
									<span class="strong mono">{o.number}</span>
									<span class="badge {o.status === 'cancelled' ? '' : o.status === 'billed' ? 'ok' : 'info'}">{t(`sp.ps.${o.status}` as 'sp.ps.sent')}</span>
									{#if answer}<span class="badge {answer === 'accepted' ? 'ok' : 'danger'}">{t(`sp.ans.${answer}` as 'sp.ans.accepted')}</span>{/if}
								</span>
								<span class="num strong">{money(o.total, o.currency)}</span>
							</div>
							<p class="small muted">
								{date(o.issue_date)}{#if o.expected_date}{' · '}{t('sp.expected', { date: date(o.expected_date) })}{/if} ·
								{t('sp.subtotal', { net: money(o.net, o.currency), vat: money(o.vat, o.currency) })}
							</p>
							<div class="table-wrap">
								<table class="table">
									<tbody>
										{#each o.lines as line, i (i)}
											<tr>
												<td>{line.description}</td>
												<td class="num nowrap"><span dir="ltr">{line.quantity}</span> {tc('unit', line.unit_code)}</td>
												<td class="num nowrap">{money(line.unit_price, o.currency, 4)}</td>
											</tr>
										{/each}
									</tbody>
								</table>
							</div>
							{#if o.notes}<p class="small">{o.notes}</p>{/if}
							{#each sentFor(o) as u (u.id)}
								<p class="small muted row"><Icon name="file" size={14} />{u.kind.toUpperCase()} · {dateTime(u.at)} · {u.received ? t('sp.received') : t('sp.waiting')}</p>
							{/each}
							<div class="row wrap actions">
								{#if canAnswer(o)}
									<button class="btn sm primary" onclick={() => startAnswer(o, 'accepted')} disabled={busy}>{t('sp.acknowledge')}</button>
									<button class="btn sm ghost" onclick={() => startAnswer(o, 'rejected')} disabled={busy}>{t('sp.reject')}</button>
								{/if}
								{#if canSend(o)}<button class="btn sm" onclick={() => startSend(o)} disabled={busy}><Icon name="upload" size={16} />{t('sp.send_invoice')}</button>{/if}
							</div>
						</section>
					{/each}
				{/if}
			{:else if tab === 'bills'}
				{#if !p.bills.length && !p.credits?.length}
					<section class="card empty"><p>{t('sp.no_bills')}</p></section>
				{:else}
					<section class="card flush">
						<ul class="list">
							{#each p.bills as b (b.id)}
								<li class="list-item">
									<span class="grow stack tight">
										<span class="row wrap">
											<span class="strong mono">{b.number ?? '—'}</span>
											<span class="badge {b.state === 'paid' ? 'ok' : b.state === 'unpaid' ? '' : 'info'}">{t(`sp.bs.${b.state}` as 'sp.bs.paid')}</span>
										</span>
										<span class="small muted">
											{date(b.date)}{#if b.state === 'paid' && b.paid_at}{' · '}{t('sp.paid_on', { date: date(b.paid_at) })}{:else if b.due_date}{' · '}{t('sp.due_on', { date: date(b.due_date) })}{/if}
										</span>
									</span>
									<BillAmounts bill={b} />
								</li>
							{/each}
							{#each p.credits ?? [] as c (c.id)}
								<li class="list-item">
									<span class="grow stack tight">
										<span class="row wrap"><span class="strong mono">{c.number ?? '—'}</span><span class="badge info">{t(`sp.${c.kind}`)}</span></span>
										<span class="small muted">{date(c.date)}</span>
									</span>
									<span class="stack tight" style="text-align: end"><span class="small muted">{t('sp.unused')}</span><span class="num strong">{money(c.amount, c.currency)}</span></span>
								</li>
							{/each}
						</ul>
					</section>
				{/if}
			{:else if !p.remittances.length && !p.payments?.length}
				<section class="card empty"><p>{t('sp.no_payments')}</p></section>
			{:else}
				{#each p.remittances as r}
					<section class="card stack tight">
						<div class="row between wrap">
							<span class="row wrap">
								<span class="strong">{t('sp.payment', { reference: r.reference })}</span>
								<span class="badge {r.status === 'paid' ? 'ok' : 'info'}">{t(r.status === 'paid' ? 'sp.bs.paid' : 'sp.bs.in_progress')}</span>
							</span>
							<span class="num strong">{money(r.amount, r.currency)}</span>
						</div>
						<p class="small muted">{t('sp.payment_for', { date: date(r.execution_date) })}</p>
						<p class="small">{t('sp.pays')}:</p>
						<ul class="small plain-list">
							{#each r.bills as b, i (i)}
								<li class="row between"><span class="mono">{b.number ?? date(b.date)}</span><span class="num">{money(b.amount, r.currency)}</span></li>
							{/each}
						</ul>
					</section>
				{/each}
				{#if p.payments?.length}
					<section class="card flush">
						<ul class="list">
							{#each p.payments as x, i (i)}
								<li class="list-item">
									<span class="grow stack tight">
										<span class="strong">{t('sp.payment_on', { date: date(x.date) })}</span>
										<span class="small muted">{t('sp.pays')}: <span class="mono">{x.number ?? date(x.bill_date)}</span></span>
									</span>
									<span class="num strong">{money(x.amount, x.currency)}</span>
								</li>
							{/each}
						</ul>
					</section>
				{/if}
			{/if}

			<footer class="stack tight small muted foot">
				<p>{t('portal.updated', { date: dateTime(portal.refreshed_at), company: p.buyer.name })}</p>
				{#if p.buyer.email || p.buyer.phone}
					<p>{t('portal.contact')} <span dir="ltr">{[p.buyer.email, p.buyer.phone].filter(Boolean).join(' · ')}</span></p>
				{/if}
				<p class="row secure"><Icon name="lock" size={14} />{t('portal.secure')}</p>
			</footer>
		</main>
	{:else if problem}
		<main class="center">
			<div class="card stack tight">
				<Icon name="alert" size={24} />
				<p>{problem === 'gone' ? t('pub.gone') : problem === 'bad' ? t('pub.bad') : t('err.unknown')}</p>
			</div>
		</main>
	{:else}
		<main class="center"><p class="muted" aria-live="polite">{t('portal.loading')}</p></main>
	{/if}
</div>

<Modal bind:open={answerOpen} title={answering ? t(answering.decision === 'accepted' ? 'sp.ack_title' : 'sp.reject_title', { number: answering.order.number }) : ''}>
	<form class="stack" onsubmit={submitAnswer} novalidate>
		<p class="small muted">{answering?.decision === 'accepted' ? t('sp.ack_body') : t('sp.reject_body')}</p>
		<label class="field">
			<span class="label">{t('sp.note')} <span class="muted">({t('common.optional')})</span></span>
			<textarea bind:value={note} rows="3" maxlength="1000"></textarea>
			<span class="hint">{t('sp.note_hint')}</span>
		</label>
		<div class="row end">
			<button type="button" class="btn" onclick={() => (answerOpen = false)}>{t('common.cancel')}</button>
			<button type="submit" class="btn {answering?.decision === 'rejected' ? 'danger' : 'primary'}" disabled={busy}>
				{answering?.decision === 'rejected' ? t('sp.reject') : t('sp.acknowledge')}
			</button>
		</div>
	</form>
</Modal>

<Modal bind:open={sendOpen} title={sending ? t('sp.send_title', { number: sending.number }) : ''}>
	<form class="stack" onsubmit={submitInvoice} novalidate>
		<p class="small muted">{t('sp.send_hint')}</p>
		<label class="field">
			<span class="label">{t('sp.file')}</span>
			<input
				type="file"
				accept=".pdf,.xml,application/pdf,application/xml,text/xml"
				aria-invalid={!!fileError}
				onchange={(e) => ((file = (e.currentTarget as HTMLInputElement).files?.[0] ?? null), (fileError = ''))}
			/>
			{#if fileError}<span class="err" role="alert">{fileError}</span>{/if}
		</label>
		<div class="row end">
			<button type="button" class="btn" onclick={() => (sendOpen = false)}>{t('common.cancel')}</button>
			<button type="submit" class="btn primary" disabled={busy || !file}><Icon name="upload" size={18} />{busy ? t('common.loading') : t('sp.send_invoice')}</button>
		</div>
	</form>
</Modal>

<style>
	.portal {
		min-height: 100dvh;
		display: flex;
		flex-direction: column;
		border-block-start: 4px solid var(--brand, var(--accent));
	}
	.bar {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: var(--s2);
		padding: var(--s2) var(--s3);
	}
	.brandline {
		min-width: 0;
	}
	.logo {
		max-height: 40px;
		max-width: 140px;
		object-fit: contain;
		border-radius: 6px;
		background: white;
		padding: 2px;
	}
	.body {
		width: 100%;
		max-width: 960px;
		margin: 0 auto;
		padding: 0 var(--s2) var(--s4);
	}
	h1 {
		margin: 0;
	}
	.count {
		margin-inline-start: 6px;
		font-size: 0.8em;
		opacity: 0.7;
	}
	.wrap {
		flex-wrap: wrap;
	}
	.order p {
		margin: 0;
	}
	.actions {
		justify-content: flex-end;
	}
	.nowrap {
		white-space: nowrap;
	}
	.plain-list {
		list-style: none;
		padding: 0;
		margin: 0;
		display: grid;
		gap: 4px;
	}
	.foot {
		margin-block-start: var(--s2);
	}
	.foot p {
		margin: 0;
	}
	.secure {
		gap: 6px;
		flex-wrap: nowrap;
	}
	.center {
		flex: 1;
		display: grid;
		place-items: center;
		padding: var(--s3);
	}
	.center .card {
		max-width: 440px;
		align-items: center;
		text-align: center;
	}
	.err {
		color: var(--danger);
		font-size: 0.9em;
	}
</style>
