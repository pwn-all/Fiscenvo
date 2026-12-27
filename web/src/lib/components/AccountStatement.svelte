<script lang="ts">
	// A customer's or a supplier's statement (docs/STATEMENTS.md): the lines of a period with the balance brought
	// forward and a running balance, or the documents open on its last day, per currency, with their ageing; as PDF,
	// XLSX or CSV, and emailed to a customer with the PDF.
	import { untrack } from 'svelte';
	import { get, getBlob, downloadBlob, post } from '#lib/api.ts';
	import { canWrite, errorText, fieldErrors, toast } from '#lib/state.svelte.ts';
	import { intlLocale, t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money, today } from '#lib/format.ts';
	import { splitEmails } from '#lib/sales.ts';
	import type { Credit, Statement } from '#lib/receivables.ts';
	import Field from './Field.svelte';
	import Modal from './Modal.svelte';
	import Icon from './Icon.svelte';

	let {
		cid,
		customerId = '',
		supplierId = '',
		email = null,
		credit = null
	}: { cid: string; customerId?: string; supplierId?: string; email?: string | null; credit?: Credit | null } = $props();

	const base = $derived(supplierId ? `/api/companies/${cid}/suppliers/${supplierId}/statement` : `/api/companies/${cid}/customers/${customerId}/statement`);
	let from = $state(`${today().slice(0, 8)}01`);
	let to = $state(today());
	let kind = $state<'activity' | 'open'>('activity');
	let s = $state<Statement | null>(null);
	let error = $state('');
	let busy = $state<string | null>(null);
	const query = $derived(`from=${from}&to=${to}&type=${kind}`);

	async function load(path: string) {
		if (!/^\d{4}-\d{2}-\d{2}$/.test(from) || !/^\d{4}-\d{2}-\d{2}$/.test(to)) return;
		error = '';
		try {
			const got = await get<Statement>(path);
			if (path === `${base}?${query}`) s = got; // a slower, older answer never wins
		} catch (e) {
			error = errorText(e);
		}
	}
	$effect(() => {
		const path = `${base}?${query}`;
		untrack(() => load(path));
	});

	async function download(format: 'pdf' | 'xlsx' | 'csv') {
		busy = format;
		try {
			downloadBlob(await getBlob(`${base}?${query}&format=${format}`), `statement-${s?.party.name ?? ''}-${to}.${format}`);
		} catch (e) {
			toast(errorText(e), 'err');
		} finally {
			busy = null;
		}
	}

	let open = $state(false);
	let form = $state({ to: '', cc: '', message: '', language: 'both' });
	let errors = $state<Record<string, string>>({});
	let sendError = $state('');
	async function send(e: SubmitEvent) {
		e.preventDefault();
		busy = 'send';
		sendError = '';
		errors = {};
		try {
			await post(`${base}/email`, {
				from,
				until: to,
				type: kind,
				to: splitEmails(form.to),
				cc: splitEmails(form.cc),
				message: form.message.trim() || undefined,
				language: form.language
			});
			toast(t('mail.sent'));
			open = false;
		} catch (err) {
			sendError = errorText(err);
			errors = Object.fromEntries(Object.entries(fieldErrors(err)).map(([k, v]) => [k.split('.')[0], v]));
		} finally {
			busy = null;
		}
	}

	const labels = $derived([t('rcv.bucket.current'), t('rcv.bucket.n', { from: 1, to: 30 }), t('rcv.bucket.n', { from: 31, to: 60 }), t('rcv.bucket.n', { from: 61, to: 90 }), t('rcv.bucket.over', { n: 90 })]);
	const docHref = (kind: string, id: string) => (supplierId ? `/c/${cid}/expenses?open=${id}` : `/c/${cid}/invoices/${id}`);
	const signed = (x: string) => Number(x) < 0;
	// Lines in the card's currency (named in its header): figures only, so the table fits a phone.
	const fig = (x: string) => new Intl.NumberFormat(intlLocale(), { minimumFractionDigits: 2, maximumFractionDigits: 2 }).format(Number(x));
</script>

<section class="stack">
	{#if credit && (credit.limit || credit.hold || Number(credit.owed))}
		<div class="card credit row wrap">
			<div class="stack tight">
				<span class="small muted">{t('rcv.owed')}</span>
				<span class="strong num">{money(credit.owed)}</span>
			</div>
			{#if Number(credit.orders)}
				<div class="stack tight">
					<span class="small muted">{t('rcv.on_order')}</span>
					<span class="strong num">{money(credit.orders)}</span>
				</div>
			{/if}
			{#if credit.limit}
				<div class="stack tight">
					<span class="small muted">{t('rcv.limit')}</span>
					<span class="strong num">{money(credit.limit)}</span>
				</div>
				<div class="stack tight">
					<span class="small muted">{t('rcv.room')}</span>
					<span class="strong num" class:neg={Number(credit.limit) - Number(credit.exposure) < 0}>{money(String(Number(credit.limit) - Number(credit.exposure)))}</span>
				</div>
			{/if}
			{#if credit.hold}<span class="badge danger">{t('rcv.on_hold')}</span>{/if}
			{#if credit.mode === 'off' && (credit.limit || credit.hold)}<span class="small muted grow">{t('rcv.control_off')}</span>{/if}
		</div>
	{/if}

	<div class="tabs seg" role="radiogroup" aria-label={t('rcv.statement')}>
		{#each ['activity', 'open'] as const as k (k)}
			<button type="button" role="radio" aria-checked={kind === k} onclick={() => (kind = k)}>{t(`rcv.type.${k}`)}</button>
		{/each}
	</div>
	<div class="filters">
		{#if kind === 'activity'}<Field id="st-from" label={t('lg.from')} type="date" bind:value={from} />{/if}
		<Field id="st-to" label={kind === 'open' ? t('lg.as_of') : t('lg.to')} type="date" bind:value={to} />
	</div>
	<div class="row wrap">
		<button class="btn sm" onclick={() => download('pdf')} disabled={!!busy || !s}><Icon name="download" size={16} />PDF</button>
		<button class="btn sm" onclick={() => download('xlsx')} disabled={!!busy || !s}>XLSX</button>
		<button class="btn sm" onclick={() => download('csv')} disabled={!!busy || !s}>CSV</button>
		{#if customerId && canWrite()}
			<button class="btn sm primary" onclick={() => ((form = { to: '', cc: '', message: '', language: 'both' }), (errors = {}), (sendError = ''), (open = true))} disabled={!s}>
				<Icon name="send" size={16} />{t('rcv.email_statement')}
			</button>
		{/if}
	</div>

	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !s}
		<div class="skeleton" style="height: 160px"></div>
	{:else if !s.accounts.length}
		<section class="card empty"><h3>{t('rcv.nothing')}</h3><p>{t('rcv.nothing_sub')}</p></section>
	{:else}
		{#each s.accounts as a (a.currency)}
			<section class="card flush">
				<div class="head row between wrap">
					<h3>{a.currency}</h3>
					<span class="small muted">{kind === 'open' ? t('rcv.open_at', { date: date(s.to) }) : `${date(s.from)} – ${date(s.to)}`}</span>
				</div>
				<div class="table-wrap">
					<table class="table">
						{#if kind === 'activity'}
							<thead><tr><th>{t('rcv.details')}</th><th class="num">{t('lg.amount')}</th><th class="num">{t('lg.balance')}</th></tr></thead>
							<tbody>
								<tr class="sub"><td>{t('rcv.opening')}</td><td></td><td class="num">{fig(a.opening)}</td></tr>
								{#each a.lines as l, i (i)}
									<tr>
										<td>
											<a href={docHref(l.kind, l.doc_id)}>{tc('rcv.kind', l.kind)} <span class="mono">{l.number}</span></a>
											<span class="small muted when">{date(l.doc_date ?? l.date)}{#if l.doc_date}{' · '}<bdi>{t('rcv.supplied_on', { date: date(l.date) })}</bdi>{/if}</span>
										</td>
										<td class="num" class:neg={signed(l.amount)}>{fig(l.amount)}</td>
										<td class="num">{fig(l.balance)}</td>
									</tr>
								{:else}
									<tr><td colspan="3" class="muted small">{t('rcv.no_lines')}</td></tr>
								{/each}
								<tr class="key"><td>{t('rcv.closing')}</td><td></td><td class="num">{money(a.closing, a.currency)}</td></tr>
							</tbody>
						{:else}
							<thead><tr><th>{t('rcv.details')}</th><th class="num">{t('rcv.days_late')}</th><th class="num">{t('rcv.open')}</th></tr></thead>
							<tbody>
								{#each a.items as i (i.doc_id)}
									<tr>
										<td>
											<a href={docHref(i.kind, i.doc_id)}>{tc('rcv.kind', i.kind)} <span class="mono">{i.number}</span></a>
											<span class="small muted when">{date(i.date)}{#if i.due_date}{' · '}{t('rcv.due_on', { date: date(i.due_date) })}{/if}</span>
										</td>
										<td class="num" class:late={i.due_date && i.days > 0}>{i.due_date && i.days > 0 ? i.days : ''}</td>
										<td class="num" class:neg={signed(i.open)}>{fig(i.open)}</td>
									</tr>
								{:else}
									<tr><td colspan="3" class="muted small">{t('rcv.none_open')}</td></tr>
								{/each}
								<tr class="key"><td colspan="2">{t('rcv.total_open')}</td><td class="num">{money(a.closing, a.currency)}</td></tr>
							</tbody>
						{/if}
					</table>
				</div>
				<div class="aging">
					{#each labels as label, b (b)}
						<div class="cell" class:late={b > 0 && Number(a.aging[b])}>
							<span class="small muted">{label}</span>
							<span class="num">{money(a.aging[b] ?? '0', a.currency)}</span>
						</div>
					{/each}
				</div>
			</section>
		{/each}
	{/if}
</section>

<Modal bind:open title={t('rcv.email_statement')}>
	<form class="stack" onsubmit={send} novalidate>
		{#if sendError}<div class="alert danger" role="alert">{sendError}</div>{/if}
		<p class="small muted">{kind === 'open' ? t('rcv.open_at', { date: date(to) }) : `${date(from)} – ${date(to)}`}</p>
		<Field id="st-mail-to" label={t('mail.to')} bind:value={form.to} optional={!!email} dir="ltr" inputmode="email" hint={email ? t('mail.to_hint', { email }) : t('mail.to_hint_none')} error={errors.to} />
		<Field id="st-mail-cc" label={t('mail.cc')} bind:value={form.cc} optional dir="ltr" inputmode="email" error={errors.cc} />
		<Field id="st-mail-msg" label={t('mail.message')} type="textarea" bind:value={form.message} optional rows={3} error={errors.message} />
		<Field
			id="st-mail-lang"
			label={t('mail.language')}
			bind:value={form.language}
			options={[
				{ value: 'both', label: t('mail.lang_both') },
				{ value: 'en', label: t('mail.lang_en') },
				{ value: 'ar', label: t('mail.lang_ar') }
			]}
		/>
		<div class="row end">
			<button type="button" class="btn" onclick={() => (open = false)}>{t('common.cancel')}</button>
			<button type="submit" class="btn primary" disabled={busy === 'send'}><Icon name="send" size={18} />{busy === 'send' ? t('common.loading') : t('mail.send')}</button>
		</div>
	</form>
</Modal>

<style>
	.filters {
		display: grid;
		gap: var(--s2);
		grid-template-columns: repeat(auto-fit, minmax(140px, 1fr));
		max-width: 480px;
	}
	.tabs {
		margin: 0;
		align-self: flex-start;
	}
	/* :hover too: a tapped radio keeps :hover on touch screens, and the app's tab hover would whiten the pill's text. */
	.tabs [aria-checked='true'],
	.tabs [aria-checked='true']:hover {
		background: var(--pill);
		color: var(--pill-text);
	}
	.when {
		display: block;
	}
	.mono {
		white-space: nowrap;
	}
	.late {
		color: var(--danger);
	}
	.credit {
		gap: var(--s3);
		align-items: center;
		padding: var(--s2) var(--s3);
	}
	.wrap {
		flex-wrap: wrap;
	}
	.head {
		padding: var(--s2) var(--s3) 0;
	}
	.head h3 {
		margin: 0;
	}
	.neg {
		color: var(--danger);
	}
	.sub td {
		color: var(--muted);
	}
	.key td {
		font-weight: 600;
		border-block-start: 2px solid var(--border-strong);
	}
	.aging {
		display: flex;
		flex-wrap: wrap;
		gap: 1px;
		background: var(--border);
		border-block-start: 1px solid var(--border);
	}
	.cell {
		flex: 1 1 110px;
		display: flex;
		flex-direction: column;
		gap: 2px;
		padding: var(--s1) var(--s2);
		background: var(--surface);
	}
	.cell.late .num {
		color: var(--danger);
		font-weight: 600;
	}
</style>
