<script lang="ts">
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { get, post } from '#lib/api.ts';
	import { app, canWrite, errorText, level, toast } from '#lib/state.svelte.ts';
	import { areaOf } from '#lib/access.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money } from '#lib/format.ts';
	import { dashboardPeriods } from '#lib/dates.ts';
	import type { Dashboard, Filing, FilingsOverview, FilingSummary } from '#lib/types.ts';
	import CashflowChart from '#lib/components/CashflowChart.svelte';
	import AgingGauge from '#lib/components/AgingGauge.svelte';
	import BankBalances from '#lib/components/BankBalances.svelte';
	import type { BankBalances as Balances } from '#lib/bank.ts';
	import Amount from '#lib/components/Amount.svelte';
	import Icon, { type IconName } from '#lib/components/Icon.svelte';
	import PayrollLeftOut from '#lib/components/PayrollLeftOut.svelte';
	import PluginActions from '#lib/components/PluginActions.svelte';
	import PluginWidgets from '#lib/components/PluginWidgets.svelte';

	const cid = $derived(page.params.cid!);
	let data = $state<Dashboard | null>(null);
	let error = $state('');
	let filings = $state<FilingsOverview | null>(null);
	let deadline = $state<FilingSummary>();
	let vat = $state<Filing | null>(null);
	let range = $state<6 | 12>(Number(localStorage.getItem('dash_range')) === 12 ? 12 : 6);
	let feed = $state<'all' | 'invoices' | 'expenses'>('all');
	// The next 13 weeks (docs/REPORTS.md "Cash-flow forecast"): its lowest balance and the first week below zero.
	let bank = $state<Balances | null>(null);
	let forecast = $state<{ lowest: string | null; shortfall: string | null; periods: { start: string; closing: string }[] } | null>(null);

	$effect(() => {
		const id = cid;
		untrack(async () => {
			data = null;
			error = '';
			filings = null;
			deadline = undefined;
			vat = null;
			bank = null;
			forecast = null;
			await figures(id);
			// Card payments made through payment links since the last visit (best effort).
			post<{ recorded: number }>(`/api/companies/${id}/payments/sync`).then(
				(r) => {
					if (r.recorded > 0) {
						toast(t('olp.synced', { n: r.recorded }));
						if (id === cid) figures(id);
					}
				},
				() => {}
			);
		});
	});
	// What ran on its own meanwhile (recurring invoices, bank feeds) changes every card at once.
	let worked = app.worked;
	$effect(() => {
		if (app.worked === worked) return;
		worked = app.worked;
		untrack(() => figures(cid));
	});

	let asked = 0; // the newest request wins: no card keeps an older answer beside newer ones
	async function figures(id: string) {
		const n = ++asked;
		const now = () => n === asked && id === cid;
		// Deadlines, the VAT estimate, the bank and the forecast are bonus cards: a failure there must not hide the dashboard.
		get<FilingsOverview>(`/api/companies/${id}/filings`).then(async (f) => {
			if (!now()) return;
			filings = f;
			const periods = dashboardPeriods(f);
			deadline = periods.deadline;
			if (periods.estimate) {
				const current = await get<Filing>(`/api/companies/${id}/filings/vat/${periods.estimate.period_start}`).catch(() => null);
				if (now()) vat = current;
			}
		}, () => {});
		if (level('bank') !== 'none') get<Balances>(`/api/companies/${id}/bank/balances`).then((b) => now() && (bank = b), () => {});
		if (level('accounting') !== 'none') get<typeof forecast>(`/api/companies/${id}/ledger/reports/cash-forecast`).then((f) => now() && (forecast = f), () => {});
		try {
			const d = await get<Dashboard>(`/api/companies/${id}/dashboard`);
			if (now()) [data, error] = [d, ''];
		} catch (e) {
			if (now() && !data) error = errorText(e); // figures on the screen stay
		}
	}

	// Share of the time from period start to the due date that has passed: the card fills like a progress bar.
	const elapsed = $derived.by(() => {
		if (!deadline) return 0;
		const [s, d, n] = [deadline.period_start, deadline.due_date, new Date().toISOString().slice(0, 10)].map((x) => Date.parse(x));
		return Math.min(1, Math.max(0, (n! - s!) / Math.max(d! - s!, 1)));
	});
	const firstName = $derived(app.me?.user.name.split(' ')[0] ?? '');
	const profile = $derived(app.company?.profile);

	const months = $derived(data ? data.monthly.slice(-range) : []);
	/** The change since the same days of last month, in whole percent; null when they had none. */
	function delta(field: 'revenue' | 'expenses'): number | null {
		const [prev, cur] = [Number(data?.previous[field]), Number(data?.[`${field}_month`])];
		return prev > 0 ? Math.round(((cur - prev) / prev) * 100) : null;
	}
	// The profit and loss's figures, or the member's own documents when they cannot open the books.
	const booked = $derived(data?.source !== 'documents');

	type FeedItem = { kind: 'invoice' | 'expense'; id: string; name: string; date: string; amount: number; sub: string; href: string };
	const items = $derived.by<FeedItem[]>(() => {
		if (!data) return [];
		const inv: FeedItem[] = data.recent.map((r) => ({
			kind: 'invoice',
			id: r.id,
			name: r.customer_name || '—',
			date: r.issue_date,
			amount: (r.kind === 'credit_note' ? -1 : 1) * Number(r.total_aed),
			sub: [r.number ?? t('status.draft'), date(r.issue_date), r.overdue ? t('dash.overdue') : ''].filter(Boolean).join(' · '),
			href: `/c/${cid}/invoices/${r.id}`
		}));
		const exp: FeedItem[] = data.recent_expenses.map((e) => ({
			kind: 'expense',
			id: e.id,
			name: e.supplier_name,
			date: e.date,
			amount: -Number(e.total),
			sub: [tc('cat', e.category), date(e.date)].join(' · '),
			href: `/c/${cid}/expenses?open=${e.id}`
		}));
		const all = feed === 'invoices' ? inv : feed === 'expenses' ? exp : [...inv, ...exp];
		return all.sort((a, b) => b.date.localeCompare(a.date));
	});
	const initials = (s: string) =>
		s
			.replace(/\b(LLC|L\.L\.C|FZE|FZCO|FZ-LLC|LTD|INC)\b\.?/gi, '')
			.split(/\s+/)
			.filter(Boolean)
			.slice(0, 2)
			.map((w) => w[0]!.toUpperCase())
			.join('');

	// Nothing to fill in for who may only read: the server refuses it at the end.
	const quick = $derived(
		(
			[
				{ href: `/c/${cid}/invoices/new`, label: t('inv.new'), icon: 'plus' },
				{ href: `/c/${cid}/expenses?new=1`, label: t('exp.new'), icon: 'receipt' },
				{ href: `/c/${cid}/documents`, label: t('doc.upload'), icon: 'camera' },
				{ href: `/c/${cid}/customers?new=1`, label: t('cust.new'), icon: 'user-plus' }
			] satisfies { href: string; label: string; icon: IconName }[]
		).filter((q) => canWrite(areaOf(q.href.split('?')[0]!)))
	);

	function setRange(r: 6 | 12) {
		range = r;
		localStorage.setItem('dash_range', String(r));
	}
	let pluginRuns = $state(0);
</script>

<svelte:head><title>{t('nav.dashboard')} · {t('app.name')}</title></svelte:head>

{#snippet trend(field: 'revenue' | 'expenses')}
	{@const d = delta(field)}
	{#if d !== null}
		{@const good = field === 'revenue' ? d >= 0 : d <= 0}
		<span class="chip {good ? 'up' : 'down'}" title={t('dash.vs_last')}>
			<svg width="8" height="6" viewBox="0 0 8 6" aria-hidden="true" class:flip={d < 0}><path d="M4 0 8 6H0z" fill="currentColor" /></svg>
			{Math.abs(d)}%<span class="sr-only"> {t('dash.vs_last')}</span>
		</span>
	{/if}
{/snippet}

<div class="page wide">
	<div class="page-head head">
		<div class="stack tight">
			<h1>{t('dash.greeting', { name: firstName })}</h1>
			<p class="muted small">{t('dash.aed_note')}</p>
		</div>
		<div class="row quick-desktop">
			{#each quick as q, i (q.href)}
				<a class="btn {i === 0 ? 'primary' : ''}" href={q.href}><Icon name={q.icon} size={18} />{q.label}</a>
			{/each}
		</div>
	</div>

	<PayrollLeftOut hidden={data?.payroll_hidden ?? false} />
	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !data}
		<div class="bento loading" aria-busy="true">
			{#each ['rev', 'exp', 'hero', 'act', 'age', 'flow'] as a (a)}<div class="skeleton" style="grid-area: {a}; min-height: 150px"></div>{/each}
		</div>
	{:else}
		<div class="bento" class:banked={!!bank}>
			<a class="card hero rise" href="/c/{cid}/invoices" style="--i: 0">
				<div class="card-top">
					<h2>{t('dash.receivable')}</h2>
					<span class="go light"><Icon name="arrow" size={18} /></span>
				</div>
				<div class="hero-value"><Amount value={data.receivable} animate /></div>
				<div class="hero-foot">
					<div class="row">
						{#if data.overdue_count}<span class="chip solid">{t('dash.overdue_count', { n: data.overdue_count })}</span>{/if}
						{#if Number(data.credits) > 0}<span class="chip solid">{t('dash.less_credit', { amount: money(data.credits) })}</span>{/if}
					</div>
					<svg class="spark" viewBox="0 0 120 40" aria-hidden="true" preserveAspectRatio="none">
						{#each data.monthly as m, i (m.month)}
							{@const max = Math.max(1, ...data.monthly.map((x) => Number(x.revenue)))}
							{@const h = Math.max(2, (38 * Math.max(0, Number(m.revenue))) / max)}
							<rect x={i * 10 + 3} y={40 - h} width="3" height={h} rx="1.5" style="--i: {i}" />
						{/each}
					</svg>
				</div>
			</a>

			<div class="quick-mobile">
				{#each quick as q, i (q.href)}
					<a class="qa {i === 0 ? 'primary' : ''}" href={q.href}><span class="qa-icon"><Icon name={q.icon} size={22} /></span><span class="qa-label">{q.label}</span></a>
				{/each}
			</div>

			<div class="rest">
				<a class="card stat rise" style="grid-area: rev; --i: 1" href="/c/{cid}/invoices">
					<div class="card-top"><h2>{t(booked ? 'dash.revenue' : 'dash.sales')}</h2>{@render trend('revenue')}</div>
					<div class="stat-value"><Amount value={data.revenue_month} animate /></div>
					<span class="small muted">{t('dash.this_month')}</span>
				</a>
				<a class="card stat rise" style="grid-area: exp; --i: 2" href="/c/{cid}/expenses">
					<div class="card-top"><h2>{t(booked ? 'dash.expenses' : 'dash.purchases')}</h2>{@render trend('expenses')}</div>
					<div class="stat-value"><Amount value={data.expenses_month} animate /></div>
					<span class="small muted">{t('dash.this_month')}</span>
				</a>

				{#if bank}<BankBalances {cid} data={bank} />{/if}

				<div class="pair" style="grid-area: due">
					{#if deadline}
						<a class="card stat goal rise" href="/c/{cid}/tax/{deadline.kind}/{deadline.period_start}" style="--i: 3; --fill: {elapsed * 100}%">
							<div class="card-top">
								<h2>{t(`tx.${deadline.kind}_return`)}</h2>
								<span class="go"><Icon name="arrow" size={18} /></span>
							</div>
							<div class="stat-value">
								{#if deadline.days_left > 0}{deadline.days_left}<span class="unit">{t('dash.days')}</span>{:else if deadline.days_left === 0}<span class="unit">{t('tx.due_today')}</span>{:else}<span class="late">{-deadline.days_left}</span><span class="unit">{t('dash.days_late')}</span>{/if}
							</div>
							<span class="small muted">{t('tx.due', { date: date(deadline.due_date) })}</span>
							{#if deadline.status === 'filed' && Number(deadline.outstanding) > 0}
								<span class="small strong">{t('vd.unpaid', { amount: money(deadline.outstanding) })}</span>
							{/if}
						</a>
					{:else}
						<a class="card stat rise" href="/c/{cid}/{filings && !filings.configured ? 'settings?tab=tax' : 'tax'}" style="--i: 3">
							<div class="card-top"><h2>{t('dl.title')}</h2><span class="go"><Icon name="arrow" size={18} /></span></div>
							<p class="muted">{filings && !filings.configured ? t('dl.setup') : t('dl.none')}</p>
						</a>
					{/if}
					<a class="card stat rise" href="/c/{cid}/invoices" style="--i: 4">
						<div class="card-top">
							<h2>{t('dash.overdue')}</h2>
							<span class="go"><Icon name="arrow" size={18} /></span>
						</div>
						<div class="stat-value" class:late={Number(data.overdue) > 0}><Amount value={data.overdue} animate /></div>
						<span class="small muted">{data.overdue_count ? t('dash.overdue_count', { n: data.overdue_count }) : t('dash.none_overdue')}</span>
					</a>
					<a class="card stat rise" href="/c/{cid}/expenses" style="--i: 5">
						<div class="card-top">
							<h2>{t('dash.payable')}</h2>
							<span class="go"><Icon name="arrow" size={18} /></span>
						</div>
						<div class="stat-value"><Amount value={data.payable.total} animate /></div>
						<span class="small muted">
							{#if data.payable.overdue_count}<span class="late">{t('dash.payable_overdue', { amount: money(data.payable.overdue) })}</span>{' · '}{/if}{t('dash.payable_soon', { amount: money(data.payable.due_soon) })}
						</span>
						{#if Number(data.payable.credits)}<span class="small muted">{t('dash.less_credit', { amount: money(data.payable.credits) })}</span>{/if}
					</a>
				</div>

				<section class="card activity rise" style="grid-area: act; --i: 2">
					<div class="card-top">
						<h2>{t('dash.activity')}</h2>
						<a class="go" href="/c/{cid}/invoices" aria-label={t('dash.view_all')}><Icon name="arrow" size={18} /></a>
					</div>
					<div class="tabs seg" role="tablist" aria-label={t('dash.activity')}>
						{#each [['all', t('dash.all')], ['invoices', t('nav.invoices')], ['expenses', t('nav.expenses')]] as [k, label] (k)}
							<button role="tab" aria-selected={feed === k} onclick={() => (feed = k as typeof feed)}>{label}</button>
						{/each}
					</div>
					{#if items.length}
						<ul class="feed">
							{#each items as it (it.kind + it.id)}
								<li class="fade-in">
									<a href={it.href}>
										<span class="mono-icon" class:exp={it.kind === 'expense'}>{initials(it.name) || '•'}</span>
										<span class="grow stack tiny">
											<span class="feed-name" dir="auto">{it.name}</span>
											<span class="small muted">{it.sub}</span>
										</span>
										<span class="feed-amount" class:pos={it.amount > 0}><Amount value={it.amount} signed /></span>
									</a>
								</li>
							{/each}
						</ul>
					{:else}
						<div class="empty">
							<h3>{t('dash.empty')}</h3>
							<p>{t('dash.empty_sub')}</p>
						</div>
					{/if}
				</section>

				<section class="card flow rise" style="grid-area: flow; --i: 5">
					<div class="card-top">
						<h2>{t(booked ? 'dash.cashflow' : 'dash.sales_purchases')}</h2>
						<div class="row">
							<select aria-label={t('dash.period')} value={range} onchange={(e) => setRange(Number(e.currentTarget.value) as 6 | 12)}>
								<option value={6}>{t('dash.months', { n: 6 })}</option>
								<option value={12}>{t('dash.months', { n: 12 })}</option>
							</select>
						</div>
					</div>
					{#if data.profit_month !== null}
						<p class="small profit"><span class="muted">{t('dash.profit')}</span> <strong>{t('dash.profit_month', { amount: money(data.profit_month) })}</strong> · <strong>{t('dash.profit_year', { amount: money(data.profit_year) })}</strong></p>
					{/if}
					{#key range}<CashflowChart data={months} {booked} />{/key}
					{#if forecast?.lowest}
						{@const low = forecast.periods.reduce((a, p) => (Number(p.closing) < Number(a.closing) ? p : a), forecast.periods[0]!)}
						<a class="forecast small" class:neg={!!forecast.shortfall} href="/c/{cid}/reports/forecast">
							<Icon name="chart" size={14} />
							{forecast.shortfall ? t('fc.dash_short', { date: date(forecast.shortfall) }) : t('fc.dash_low', { amount: money(forecast.lowest), date: date(low.start) })}
						</a>
					{/if}
				</section>

				<section class="card age rise" style="grid-area: age; --i: 4">
					<div class="card-top">
						<h2>{t('aging.title')}</h2>
						<a class="go" href="/c/{cid}/invoices" aria-label={t('dash.view_all')}><Icon name="arrow" size={18} /></a>
					</div>
					<AgingGauge aging={data.aging} />
				</section>

				<a class="card vat rise" style="grid-area: vat; --i: 6" href={vat ? `/c/${cid}/tax/vat/${vat.period_start}` : `/c/${cid}/tax`}>
					<div class="card-top">
						<h2>{profile?.vat_registered ? t('dash.vat') : t('dash.revenue_ytd')}</h2>
						<span class="go glass"><Icon name="arrow" size={18} /></span>
					</div>
					<div class="vat-value">
						{#if profile?.vat_registered}
							<!-- A refund is shown as the amount refundable, the label says which (as on the return page). -->
							<Amount value={vat?.vat?.payable ? Math.abs(Number(vat.vat.payable)) : data.vat_month} animate />
						{:else}
							<Amount value={data.revenue_year} animate />
						{/if}
					</div>
					<div class="small vat-sub">
						{#if profile?.vat_registered}{vat && Number(vat.vat?.payable) < 0 ? t('dash.vat_refund') : vat ? t('dash.vat_payable') : t('dash.vat_month')}{/if}
					</div>
					<div class="row">
						{#if profile?.trn}<span class="chip glass">TRN ··{profile.trn.slice(-4)}</span>{/if}
						{#if vat}
							<span class="chip glass">{t('tx.period', { from: date(vat.reporting_start ?? vat.period_start), to: date(vat.reporting_end ?? vat.period_end) })}</span>
							<span class="chip glass">{t('tx.due', { date: date(vat.due_date) })}</span>
						{/if}
					</div>
				</a>

				<section class="card top rise" style="grid-area: top; --i: 7">
					<div class="card-top"><h2>{t('dash.top_customers')}</h2></div>
					<div class="people">
						{#each data.top_customers as c (c.id)}
							{@const bill = canWrite('sales')}
							<a class="person" href="/c/{cid}/{bill ? `invoices/new?customer=${c.id}` : `customers/${c.id}`}" title="{c.name} · {money(c.revenue)}" aria-label={bill ? t('dash.invoice_for', { name: c.name }) : c.name}>{initials(c.name)}</a>
						{/each}
						{#if canWrite('sales')}<a class="person add" href="/c/{cid}/customers?new=1" aria-label={t('cust.new')} title={t('cust.new')}><Icon name="plus" /></a>{/if}
					</div>
				</section>
			</div>
		</div>
		<div class="plugins">
			<div class="row"><PluginActions {cid} context="dashboard" ondone={() => pluginRuns++} /></div>
			<PluginWidgets {cid} refresh={pluginRuns} />
		</div>
	{/if}
</div>

<style>
	.head {
		align-items: flex-end;
	}
	.plugins {
		margin-block-start: var(--s2);
	}
	.chip {
		display: inline-flex;
		align-items: center;
		gap: 6px;
		height: 30px;
		padding: 0 12px;
		border-radius: 999px;
		background: var(--surface-2);
		font-size: 0.8rem;
		font-weight: 500;
		white-space: nowrap;
	}
	.chip.up {
		color: var(--ok);
	}
	.chip.down {
		color: var(--danger);
	}
	.chip .flip {
		transform: rotate(180deg);
	}
	.chip.solid {
		background: rgb(255 255 255 / 0.85);
		color: var(--ink);
	}
	.chip.glass {
		background: rgb(255 255 255 / 0.14);
		color: #fff;
		backdrop-filter: blur(6px);
	}
	.card-top {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: var(--s1);
	}
	.card-top h2 {
		font-size: 1.25rem;
		font-weight: 450;
	}
	a.card {
		color: inherit;
		text-decoration: none;
		transition:
			transform 0.35s var(--spring),
			background 0.2s var(--ease);
	}
	a.card:hover {
		transform: translateY(-3px);
	}
	.stack.tiny {
		gap: 2px;
	}

	/* Bento grid ------------------------------------------------------------------- */
	.bento {
		display: grid;
		gap: var(--s2);
		grid-template-columns: minmax(0, 0.95fr) minmax(0, 1.55fr) minmax(0, 1.25fr);
		grid-template-areas:
			'rev hero act'
			'exp hero act'
			'age due act'
			'age flow vat'
			'top flow vat';
	}
	.bento.banked {
		grid-template-areas:
			'rev hero act'
			'exp hero act'
			'bank bank act'
			'due due act'
			'age flow vat'
			'top flow vat';
	}
	/* Six entries; ten where the column stands beside the bank card. */
	.feed li:nth-child(n + 7) {
		display: none;
	}
	@media (min-width: 1200px) {
		.banked .feed li:nth-child(n + 7) {
			display: list-item;
		}
	}
	.rest {
		display: contents;
	}
	.hero {
		grid-area: hero;
	}
	.pair {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(min(240px, 45%), 1fr));
		gap: var(--s2);
	}
	.profit {
		margin: 0;
	}
	.quick-mobile {
		display: none;
	}
	.stat {
		display: flex;
		flex-direction: column;
		gap: 6px;
		min-height: 150px;
	}
	.stat .card-top {
		margin-block-end: auto;
	}
	.stat-value {
		font-size: clamp(1.7rem, 1.2rem + 1.4vw, 2.5rem);
		line-height: 1.1;
		margin-block-start: var(--s2);
	}
	.unit {
		font-size: 0.45em;
		margin-inline-start: 6px;
		color: var(--muted);
		letter-spacing: 0;
	}
	.late {
		color: var(--danger);
	}

	/* The deadline card fills with elapsed time, like a progress bar, from the start of the line. */
	.goal {
		--towards: to right;
		background:
			linear-gradient(var(--towards), var(--surface-2) var(--fill), transparent var(--fill)),
			var(--surface);
	}
	:global([dir='rtl']) .goal {
		--towards: to left;
	}

	a.card.hero {
		display: flex;
		flex-direction: column;
		min-height: 300px;
		background: var(--hero);
		color: var(--hero-text);
		border: 0;
		overflow: hidden;
	}
	.hero h2 {
		color: var(--hero-text);
	}
	.go.light {
		background: #fff;
		color: var(--ink);
	}
	.hero-value {
		margin-block: auto var(--s2);
		font-size: clamp(2.6rem, 1.6rem + 3vw, 4.6rem);
		line-height: 1;
		font-weight: 400;
	}
	.hero-foot {
		display: flex;
		align-items: flex-end;
		justify-content: space-between;
		gap: var(--s2);
	}
	.spark {
		width: 140px;
		height: 48px;
		flex: none;
	}
	.spark rect {
		fill: var(--ink);
		transform-box: fill-box;
		transform-origin: bottom;
		animation: grow 0.7s var(--ease) both;
		animation-delay: calc(0.3s + var(--i) * 40ms);
	}
	:global([dir='rtl']) .spark {
		transform: scaleX(-1);
	}
	@keyframes grow {
		from {
			transform: scaleY(0);
		}
	}

	.activity {
		display: flex;
		flex-direction: column;
		gap: var(--s2);
	}
	.tabs.seg {
		margin: 0;
		background: var(--surface-2);
		border: 0;
	}
	.tabs.seg button {
		min-height: 36px;
		padding: 0 16px;
	}
	.feed {
		list-style: none;
		margin: 0;
		padding: 0;
	}
	.feed li + li {
		border-block-start: 1px solid var(--border);
	}
	.feed a {
		display: flex;
		align-items: center;
		gap: 14px;
		padding: 12px 0;
		color: inherit;
		text-decoration: none;
	}
	.feed a:hover .feed-name {
		text-decoration: underline;
	}
	.mono-icon {
		display: grid;
		place-items: center;
		width: 48px;
		height: 48px;
		flex: none;
		border-radius: 16px;
		background: var(--surface-2);
		font-weight: 600;
		font-size: 0.9rem;
		letter-spacing: 0.02em;
	}
	.mono-icon.exp {
		background: transparent;
		border: 1px solid var(--border-strong);
		color: var(--muted);
	}
	.feed-name {
		font-weight: 500;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.feed-amount {
		font-weight: 600;
		font-size: 0.95rem;
	}
	.feed-amount :global(.cur) {
		display: none; /* the page says all amounts are AED */
	}
	.feed-amount.pos {
		color: var(--ok);
	}

	.flow select {
		width: auto;
		min-height: 40px;
		border-radius: 999px;
		background-color: var(--surface-2);
		font-size: 0.9rem;
	}
	.flow {
		display: flex;
		flex-direction: column;
		gap: var(--s2);
	}

	a.card.vat {
		display: flex;
		flex-direction: column;
		gap: 8px;
		min-height: 260px;
		background: var(--vat-card);
		color: #fff;
		border: 0;
	}
	.vat h2 {
		color: #fff;
		font-weight: 600;
		letter-spacing: 0.01em;
	}
	.go.glass {
		background: rgb(255 255 255 / 0.16);
		color: #fff;
	}
	.vat-value {
		margin-block-start: auto;
		font-size: clamp(2rem, 1.4rem + 1.8vw, 3rem);
		line-height: 1.1;
	}
	.vat-sub {
		opacity: 0.75;
		margin-block-end: 8px;
	}

	.people {
		display: flex;
		flex-wrap: wrap;
		gap: 10px;
		margin-block-start: var(--s2);
	}
	.person {
		display: grid;
		place-items: center;
		width: 64px;
		height: 64px;
		border-radius: 20px;
		background: linear-gradient(150deg, #d9eeff, #8ec5f7);
		color: var(--ink);
		font-weight: 600;
		font-size: 1.05rem;
		text-decoration: none;
		transition: transform 0.3s var(--spring);
	}
	.person:nth-child(2) {
		background: linear-gradient(150deg, #f3e3d6, #d9a98a);
	}
	.person:nth-child(3) {
		background: linear-gradient(150deg, #e4e0f7, #a9a0e0);
	}
	.person:nth-child(4) {
		background: linear-gradient(150deg, #dcefe4, #8fcaa6);
	}
	.person:hover {
		transform: translateY(-3px) rotate(-3deg);
		text-decoration: none;
	}
	.person.add {
		background: var(--surface-2);
		color: var(--text);
	}

	/* Tablet: two columns. */
	@media (max-width: 1199px) {
		.bento {
			grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
			grid-template-areas:
				'hero hero'
				'rev exp'
				'due due'
				'flow flow'
				'act age'
				'vat top';
		}
		.bento.banked {
			grid-template-areas:
				'hero hero'
				'rev exp'
				'bank bank'
				'due due'
				'flow flow'
				'act age'
				'vat top';
		}
	}

	/* Phone: a big figure with actions on the dark page, everything else on a sheet. */
	@media (max-width: 639px) {
		.quick-desktop,
		.head {
			display: none;
		}
		.page.wide {
			padding: var(--s1) 0 0;
		}
		.plugins {
			padding: 0 var(--s2);
		}
		.bento {
			display: block;
		}
		a.card.hero {
			min-height: 0;
			padding: var(--s2) var(--s2) var(--s3);
			background: none;
			color: var(--text);
			box-shadow: none;
		}
		.hero h2 {
			color: var(--muted);
			font-size: 0.95rem;
		}
		.hero .go,
		.spark {
			display: none;
		}
		.hero-value {
			margin-block: var(--s1) var(--s2);
			font-size: clamp(2.6rem, 13vw, 3.6rem);
		}
		.chip.solid {
			background: var(--surface);
			color: var(--text);
		}
		.quick-mobile {
			display: grid;
			grid-template-columns: repeat(4, minmax(0, 1fr));
			gap: 10px;
			padding: 0 var(--s2) var(--s3);
		}
		.qa {
			display: flex;
			flex-direction: column;
			align-items: center;
			gap: 8px;
			color: var(--muted);
			font-size: 0.74rem;
			text-align: center;
			text-decoration: none;
		}
		.qa-icon {
			display: grid;
			place-items: center;
			width: 100%;
			height: 60px;
			border-radius: 999px;
			background: var(--surface);
			color: var(--text);
			transition: transform 0.2s var(--spring);
		}
		.qa:active .qa-icon {
			transform: scale(0.94);
		}
		.qa.primary .qa-icon {
			background: var(--accent);
			color: var(--accent-contrast);
		}
		.rest {
			display: grid;
			grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
			grid-template-areas:
				'rev exp'
				'due due'
				'act act'
				'flow flow'
				'age age'
				'vat vat'
				'top top';
			gap: 10px;
			min-height: 60dvh;
			padding: var(--s3) var(--s2) var(--s4);
			border-start-start-radius: 32px;
			border-start-end-radius: 32px;
			background: var(--surface);
		}
		.banked .rest {
			grid-template-areas:
				'rev exp'
				'bank bank'
				'due due'
				'act act'
				'flow flow'
				'age age'
				'vat vat'
				'top top';
		}
		.rest > .card,
		.pair > .card {
			box-shadow: none;
			border: 0;
		}
		.stat {
			min-height: 128px;
			padding: var(--s2);
			border-radius: 24px;
			background-color: var(--surface-2);
		}
		.goal {
			background:
				linear-gradient(var(--towards), var(--surface-3) var(--fill), transparent var(--fill)),
				var(--surface-2);
		}
		.pair {
			gap: 10px;
		}
		.card-top h2 {
			font-size: 1.05rem;
		}
		.stat-value {
			font-size: 1.55rem;
		}
		.activity,
		.flow,
		.age,
		.top {
			padding: var(--s2) 0;
			border-radius: 0;
			background: none;
		}
		.activity {
			border-block-start: 0;
		}
		.vat {
			margin-block: var(--s1);
			min-height: 210px;
			padding: var(--s3) var(--s2);
		}
		.person {
			width: 58px;
			height: 58px;
		}
	}
	.forecast {
		display: inline-flex;
		align-items: center;
		gap: 6px;
		margin-block-start: 8px;
		color: var(--muted);
	}
	.forecast.neg {
		color: var(--danger, #dc2626);
	}
</style>
