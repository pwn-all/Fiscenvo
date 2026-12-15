<script lang="ts">
	// Customer portal: every issued invoice and credit note, quotes to accept or decline, a statement of
	// account, PDF copies and online payment. The key is in the URL fragment, which the browser never
	// sends to the server; the page is decrypted here and nowhere else.
	import { onMount } from 'svelte';
	import { page } from '$app/state';
	import { intlLocale, t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, dateTime, money, today } from '#lib/format.ts';
	import { sumAmounts } from '#lib/calc.ts';
	import { safeUrl } from '#lib/validators.ts';
	import { answer, link, openPortal, pdfOf, PortalError, statement, type Link, type Portal, type PortalDoc, type PortalQuote } from '#lib/portal.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import LangSwitch from '#lib/components/LangSwitch.svelte';
	import Icon from '#lib/components/Icon.svelte';

	type Tab = 'documents' | 'quotes' | 'orders' | 'statement';
	let l = $state<Link | null>(null);
	let portal = $state<Portal | null>(null);
	let problem = $state<'gone' | 'bad' | 'error' | null>(null);
	let tab = $state<Tab>('documents');
	let busy = $state<string | null>(null);
	let notice = $state('');
	let from = $state(`${today().slice(0, 4)}-01-01`);
	let to = $state(today());

	onMount(async () => {
		try {
			l = await link(page.params.id!, location.hash.slice(1));
			portal = await openPortal(l);
		} catch (e) {
			problem = e instanceof PortalError && (e.code === 'gone' || e.code === 'bad') ? e.code : 'error';
		}
	});

	const p = $derived(portal?.page);
	// Only a plain hex colour reaches the style attribute.
	const brand = $derived(p?.seller.brand_color && /^#[0-9a-f]{6}$/i.test(p.seller.brand_color) ? p.seller.brand_color : null);
	const answered = (q: PortalQuote) => portal?.answers.find((a) => a.quote_id === q.id)?.decision;
	const quoteState = (q: PortalQuote) => answered(q) ?? q.status;
	const openQuotes = $derived(p ? p.quotes.filter((q) => quoteState(q) === 'sent').length : 0);
	// What is still owed per currency: open invoices less the credit left on credit notes.
	const owed = $derived(
		p
			? [...new Set(p.documents.map((d) => d.currency))].sort().map((c) => {
					const docs = p.documents.filter((d) => d.currency === c);
					return { currency: c, amount: sumAmounts(docs.map((d) => (d.kind === 'credit_note' ? `-${d.due}` : d.due))) };
				})
			: []
	);
	const overdue = $derived(p ? p.documents.filter((d) => d.overdue).length : 0);
	const statements = $derived(p ? statement(p.statement, from, to) : []);
	// The statement's figures without their currency, which its column heads name: both columns fit a phone.
	const fig = (v: string) => Number(v).toLocaleString(intlLocale(), { minimumFractionDigits: 2, maximumFractionDigits: 2 });
	const payable = (d: PortalDoc) => d.kind === 'invoice' && !!d.pay_url && Number(d.due) > 0;

	function badge(d: PortalDoc): [string, string] {
		if (d.kind === 'credit_note') return [Number(d.due) > 0 ? 'info' : '', t(Number(d.due) > 0 ? 'portal.credit_left' : 'portal.settled')];
		if (d.overdue) return ['danger', t('portal.overdue')];
		if (d.status === 'written_off') return ['', t('pay.written_off')]; // a bad debt no longer asked for
		return d.status === 'paid' ? ['ok', t('portal.paid')] : d.status === 'partial' ? ['warn', t('portal.partial')] : ['', t('portal.unpaid')];
	}

	async function download(id: string, number: string) {
		if (!l) return;
		busy = id;
		try {
			const url = URL.createObjectURL(await pdfOf(l, id));
			const a = document.createElement('a');
			a.href = url;
			a.download = `${number.replace(/["\\/]/g, '') || 'document'}.pdf`;
			a.click();
			setTimeout(() => URL.revokeObjectURL(url), 60_000);
		} catch {
			notice = t('portal.pdf_missing');
		} finally {
			busy = null;
		}
	}

	async function reply(q: PortalQuote, decision: 'accepted' | 'declined') {
		if (!l || !portal) return;
		const yes = await ask({
			title: t(decision === 'accepted' ? 'portal.accept_title' : 'portal.decline_title', { number: q.number }),
			body: t(decision === 'accepted' ? 'portal.accept_body' : 'portal.decline_body'),
			confirm: t(decision === 'accepted' ? 'portal.accept' : 'portal.decline'),
			danger: decision === 'declined'
		});
		if (!yes) return;
		busy = q.id;
		notice = '';
		try {
			await answer(l, q, decision);
			portal.answers = [...portal.answers, { quote_id: q.id, decision, at: new Date().toISOString() }];
			notice = t(decision === 'accepted' ? 'portal.accepted_note' : 'portal.declined_note', { number: q.number });
		} catch (e) {
			const code = e instanceof PortalError ? e.code : null;
			notice = code === 'changed' ? t('portal.quote_changed', { number: q.number }) : code === 'closed' ? t('portal.quote_closed') : t('err.unknown');
			// Show what the quote says now, so the customer answers that.
			if (code === 'changed') portal = await openPortal(l).catch(() => portal);
		} finally {
			busy = null;
		}
	}

	const kindLabel = (k: string) => t(`portal.kind_${k}` as 'portal.kind_invoice');
	const hasOrders = $derived(!!(p?.orders?.length || p?.deliveries?.length));
</script>

<svelte:head>
	<title>{p ? `${p.seller.name} · ${p.customer.name}` : t('app.name')}</title>
	<meta name="robots" content="noindex, nofollow" />
	<meta name="referrer" content="no-referrer" />
</svelte:head>

<div class="portal" style:--brand={brand}>
	<header class="bar no-print">
		<span class="row brandline">
			{#if p?.logo}<img class="logo" src={p.logo} alt="" />{/if}
			<span class="strong">{p ? p.seller.name : t('app.name')}</span>
		</span>
		<LangSwitch compact />
	</header>

	{#if p && portal}
		<main class="stack body">
			<section class="stack tight">
				<p class="muted small">{t('portal.for', { customer: p.customer.name })}</p>
				<h1>{t('portal.title')}</h1>
			</section>

			<section class="grid kpis">
				{#each owed as o (o.currency)}
					<div class="card kpi">
						<span class="muted small">{Number(o.amount) < 0 ? t('portal.credit_balance') : t('portal.balance_due')}</span>
						<span class="value num">{money(o.amount.replace('-', ''), o.currency)}</span>
					</div>
				{/each}
				{#if overdue}
					<div class="card kpi"><span class="muted small">{t('portal.overdue_count')}</span><span class="value">{overdue}</span></div>
				{/if}
				{#if openQuotes}
					<div class="card kpi"><span class="muted small">{t('portal.open_quotes')}</span><span class="value">{openQuotes}</span></div>
				{/if}
			</section>

			{#if p.subscriptions?.length}
				<section class="card stack tight">
					<h2>{t('pt.subscriptions')}</h2>
					<ul class="subs">
						{#each p.subscriptions as s, i (i)}
							<li class="row between wrap">
								<span class="strong">{s.plan}</span>
								<span class="small muted">
									{[
										money(s.amount, s.currency),
										tc('recf', s.frequency) + (s.interval > 1 ? ` · ${t('rec.every_n', { n: s.interval })}` : ''),
										s.ends ? t('sub.ends', { date: date(s.ends) }) : s.next_run ? t('pt.sub_next', { date: date(s.next_run) }) : ''
									]
										.filter(Boolean)
										.join(' · ')}
								</span>
							</li>
						{/each}
					</ul>
				</section>
			{/if}

			{#if notice}<div class="alert" role="status">{notice}</div>{/if}

			<div class="tabs seg no-print" role="tablist" aria-label={t('portal.title')}>
				<button role="tab" aria-selected={tab === 'documents'} onclick={() => (tab = 'documents')}>{t('portal.tab_documents')}</button>
				<button role="tab" aria-selected={tab === 'quotes'} onclick={() => (tab = 'quotes')}>
					{t('portal.tab_quotes')}{#if openQuotes}<span class="count">{openQuotes}</span>{/if}
				</button>
				{#if hasOrders}<button role="tab" aria-selected={tab === 'orders'} onclick={() => (tab = 'orders')}>{t('so.portal_tab')}</button>{/if}
				<button role="tab" aria-selected={tab === 'statement'} onclick={() => (tab = 'statement')}>{t('portal.tab_statement')}</button>
			</div>

			{#if tab === 'documents'}
				{#if !p.documents.length}
					<section class="card empty"><p>{t('portal.no_documents')}</p></section>
				{:else}
					<section class="card flush">
						<ul class="list">
							{#each p.documents as d (d.id)}
								{@const [tone, label] = badge(d)}
								<li class="list-item doc">
									<span class="grow stack tight">
										<span class="row wrap"><span class="strong mono">{d.number}</span><span class="badge {tone}">{label}</span>{#if d.kind === 'credit_note'}<span class="badge">{kindLabel(d.kind)}</span>{/if}{#if d.deposit}<span class="badge accent">{t('dep.badge')}</span>{/if}</span>
										<span class="small muted">
											{date(d.issue_date)}{#if d.kind === 'invoice' && d.due_date}{' · '}{t('portal.due_on', { date: date(d.due_date) })}{/if}
										</span>
									</span>
									<span class="stack tight amounts">
										<span class="num strong">{money(d.total, d.currency)}</span>
										{#if Number(d.due) > 0 && d.status !== 'unpaid'}<span class="num small muted">{t(d.kind === 'credit_note' ? 'portal.left' : 'portal.to_pay', { amount: money(d.due, d.currency) })}</span>{/if}
									</span>
									<span class="row actions">
										{#if payable(d)}<a class="btn sm primary" href={safeUrl(d.pay_url)} rel="noopener noreferrer">{t('pub.pay')}</a>{/if}
										<button class="btn sm" onclick={() => download(d.id, d.number)} disabled={busy === d.id} aria-label={t('portal.pdf_of', { number: d.number })}>
											<Icon name="download" size={16} />PDF
										</button>
									</span>
								</li>
							{/each}
						</ul>
					</section>
				{/if}
				{#if p.receipts?.length}
					<h3 class="receipts-title">{t('vch.receipts')}</h3>
					<section class="card flush">
						<ul class="list">
							{#each p.receipts as r (r.id)}
								<li class="list-item doc">
									<span class="grow stack tight">
										<span class="strong mono">{r.number}</span>
										<span class="small muted">{date(r.date)} · {r.documents}</span>
									</span>
									<span class="num strong amounts">{money(r.amount, r.currency)}</span>
									<span class="row actions">
										<button class="btn sm" onclick={() => download(r.id, r.number)} disabled={busy === r.id} aria-label={t('portal.pdf_of', { number: r.number })}>
											<Icon name="download" size={16} />PDF
										</button>
									</span>
								</li>
							{/each}
						</ul>
					</section>
				{/if}
			{:else if tab === 'quotes'}
				{#if !p.quotes.length}
					<section class="card empty"><p>{t('portal.no_quotes')}</p></section>
				{:else}
					<section class="card flush">
						<ul class="list">
							{#each p.quotes as q (q.id)}
								{@const s = quoteState(q)}
								<li class="list-item doc">
									<span class="grow stack tight">
										<span class="row wrap">
											<span class="strong mono">{q.number}</span>
											<span class="badge" class:ok={s === 'accepted' || s === 'converted'} class:danger={s === 'declined'} class:warn={s === 'expired'} class:info={s === 'sent'}>{t(`portal.quote_${s}` as 'portal.quote_sent')}</span>
										</span>
										<span class="small muted">{date(q.issue_date)}{#if q.valid_until}{' · '}{t('portal.valid_until', { date: date(q.valid_until) })}{/if}</span>
									</span>
									<span class="num strong amounts">{money(q.total, q.currency)}</span>
									<span class="row actions">
										{#if s === 'sent'}
											<button class="btn sm primary" onclick={() => reply(q, 'accepted')} disabled={!!busy}>{t('portal.accept')}</button>
											<button class="btn sm ghost" onclick={() => reply(q, 'declined')} disabled={!!busy}>{t('portal.decline')}</button>
										{/if}
										<button class="btn sm" onclick={() => download(q.id, q.number)} disabled={busy === q.id} aria-label={t('portal.pdf_of', { number: q.number })}>
											<Icon name="download" size={16} />PDF
										</button>
									</span>
								</li>
							{/each}
						</ul>
					</section>
				{/if}
			{:else if tab === 'orders'}
				{#if p.orders?.length}
					<section class="card flush">
						<h2 class="pad">{t('so.title')}</h2>
						<ul class="list">
							{#each p.orders as o (o.id)}
								<li class="list-item doc">
									<span class="grow stack tight">
										<span class="row wrap">
											<span class="strong mono">{o.number}</span>
											{#if o.status !== 'confirmed'}<span class="badge {o.status === 'cancelled' ? 'danger' : 'ok'}">{t(`sos.${o.status}` as 'sos.closed')}</span>{/if}
											{#if o.delivered}<span class="badge {o.delivered === 'full' ? 'ok' : o.delivered === 'partial' ? 'warn' : ''}">{t(`so.delivered.${o.delivered}` as 'so.delivered.none')}</span>{/if}
											<span class="badge {o.invoiced === 'full' ? 'ok' : o.invoiced === 'partial' ? 'warn' : ''}">{t(`so.invoiced.${o.invoiced}` as 'so.invoiced.none')}</span>
										</span>
										<span class="small muted">{date(o.issue_date)}{#if o.delivery_date}{' · '}{t('so.deliver_by_date', { date: date(o.delivery_date) })}{/if}</span>
									</span>
									<span class="num strong amounts">{money(o.total, o.currency)}</span>
									<span class="row actions">
										<button class="btn sm" onclick={() => download(o.id, o.number)} disabled={busy === o.id} aria-label={t('portal.pdf_of', { number: o.number })}><Icon name="download" size={16} />PDF</button>
									</span>
								</li>
							{/each}
						</ul>
					</section>
				{/if}
				{#if p.deliveries?.length}
					<section class="card flush">
						<h2 class="pad">{t('dlv.title')}</h2>
						<ul class="list">
							{#each p.deliveries as d (d.id)}
								<li class="list-item doc">
									<span class="grow stack tight">
										<span class="row wrap">
											<span class="strong mono">{d.number}</span>
											{#if d.order_number}<span class="small muted mono">{d.order_number}</span>{/if}
											{#if d.status === 'cancelled'}<span class="badge danger">{t('dls.cancelled')}</span>{/if}
										</span>
										<span class="small muted">{date(d.date)}{#if d.received_by}{' · '}{t('dlv.received_by_name', { name: d.received_by })}{/if}</span>
									</span>
									<span class="row actions">
										<button class="btn sm" onclick={() => download(d.id, d.number)} disabled={busy === d.id} aria-label={t('portal.pdf_of', { number: d.number })}><Icon name="download" size={16} />PDF</button>
									</span>
								</li>
							{/each}
						</ul>
					</section>
				{/if}
			{:else}
				<section class="card stack">
					<div class="row wrap end-row no-print">
						<label class="field"><span class="label">{t('portal.from')}</span><input type="date" bind:value={from} max={to} /></label>
						<label class="field"><span class="label">{t('portal.to')}</span><input type="date" bind:value={to} min={from} /></label>
						<button class="btn" onclick={() => print()}><Icon name="printer" size={18} />{t('pub.print')}</button>
					</div>
					<h2 class="print-only">{t('portal.statement_of', { customer: p.customer.name, company: p.seller.name })}</h2>
					<p class="small muted">{t('portal.period', { from: date(from), to: date(to) })}</p>
					{#if !statements.length}
						<p class="muted">{t('portal.no_documents')}</p>
					{/if}
					{#each statements as s (s.currency)}
						<div class="table-wrap">
							<table class="table">
								<caption class="sr-only">{t('portal.tab_statement')} · {s.currency}</caption>
								<thead>
									<tr>
										<th>{t('portal.description')}</th>
										<th class="num">{t('portal.amount')} <span class="nowrap">({s.currency})</span></th>
										<th class="num">{t('portal.balance')} <span class="nowrap">({s.currency})</span></th>
									</tr>
								</thead>
								<tbody>
									<tr><td class="strong">{t('portal.opening')}</td><td></td><td class="num strong nowrap">{fig(s.opening)}</td></tr>
									{#each s.lines as e, i (i)}
										<tr>
											<td>
												<span class="stack tight">
													<span>{kindLabel(e.kind)} <span class="mono nowrap">{e.number}</span></span>
													<span class="small muted nowrap">{date(e.date)}</span>
												</span>
											</td>
											<td class="num nowrap">{fig(e.amount)}</td>
											<td class="num nowrap">{fig(e.balance)}</td>
										</tr>
									{/each}
									<tr><td class="strong">{t('portal.closing')}</td><td></td><td class="num strong nowrap">{fig(s.closing)}</td></tr>
								</tbody>
							</table>
						</div>
					{/each}
					<p class="small muted">{t('portal.statement_hint')}</p>
				</section>
			{/if}

			<footer class="stack tight small muted foot">
				<p>{t('portal.updated', { date: dateTime(portal.refreshed_at), company: p.seller.name })}</p>
				{#if p.seller.email || p.seller.phone}
					<p>{t('portal.contact')} <span dir="ltr">{[p.seller.email, p.seller.phone].filter(Boolean).join(' · ')}</span></p>
				{/if}
				<p class="row secure no-print"><Icon name="lock" size={14} />{t('portal.secure')}</p>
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

<style>
	.receipts-title {
		margin-block: var(--s3) var(--s1);
	}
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
	.pad {
		padding: 16px 16px 0;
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
	.doc {
		flex-wrap: wrap;
	}
	.amounts {
		align-items: flex-end;
		text-align: end;
	}
	.actions {
		flex-wrap: wrap;
		justify-content: flex-end;
	}
	@media (max-width: 639px) {
		.doc .grow {
			flex-basis: 60%;
		}
		.actions {
			flex-basis: 100%;
		}
	}
	.end-row {
		align-items: flex-end;
	}
	.end-row .field {
		margin: 0;
	}
	.nowrap {
		white-space: nowrap;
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
	@media (max-width: 639px) {
		.table :global(th),
		.table :global(td) {
			padding-inline: 8px;
		}
	}
	.print-only {
		display: none;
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
	@media print {
		.portal {
			border: 0;
		}
		.body {
			padding: 0;
			max-width: none;
		}
		.kpis {
			display: none;
		}
		.print-only {
			display: block;
		}
	}
	.subs {
		list-style: none;
		margin: 0;
		padding: 0;
		display: grid;
		gap: 6px;
	}
</style>
