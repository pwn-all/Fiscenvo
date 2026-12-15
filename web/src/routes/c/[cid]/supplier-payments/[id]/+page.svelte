<script lang="ts">
	// One supplier payment batch (docs/SUPPLIERS.md "Paying suppliers"): the second approval, the bank files, sent
	// to the bank, remittance advice, cancelling; it is paid once its bank line is matched under Bank. Through the bank
	// connection (docs/BANK-PAYMENTS.md): sent from here after a confirmation saying sandbox or live, the bank's
	// statuses per transfer, checked or sent again.
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { downloadBlob, get, getBlob, post } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { canWrite, errorText, fieldErrors, isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc, type Key } from '#lib/i18n/index.svelte.ts';
	import { date, dateTime, money } from '#lib/format.ts';
	import { bankTone, ibanOutcome, tone, type Batch, type IbanCheck } from '#lib/suppliers.ts';
	import Field from '#lib/components/Field.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import LinkedFiles from '#lib/components/LinkedFiles.svelte';

	const cid = $derived(page.params.cid!);
	const id = $derived(page.params.id!);
	const base = $derived(`/api/companies/${cid}/payment-batches/${id}`);
	let batch = $state<Batch | null>(null);
	let error = $state('');
	let busy = $state('');

	$effect(() => {
		const path = base;
		untrack(async () => {
			try {
				batch = await get<Batch>(path);
			} catch (e) {
				error = errorText(e);
			}
		});
	});

	// Only GET includes the current bank route, including warnings and whether another send is possible.
	async function refresh() {
		try {
			batch = await get<Batch>(base);
		} catch (e) {
			toastError(e);
		}
	}

	async function act(name: string, run: () => Promise<Batch>, done: Key) {
		busy = name;
		try {
			batch = await run();
			toast(t(done));
			if (name === 'approve' || name === 'check') await refresh();
		} catch (e) {
			toastError(e);
		} finally {
			busy = '';
		}
	}

	async function download(format: 'pain001' | 'csv') {
		if (!batch) return;
		busy = format;
		try {
			downloadBlob(await getBlob(`${base}/file?format=${format}`), `${batch.number}.${format === 'csv' ? 'csv' : 'xml'}`);
			await refresh(); // a downloaded file takes "Send through your bank" away
		} catch (e) {
			toastError(e);
		} finally {
			busy = '';
		}
	}

	async function email() {
		busy = 'email';
		try {
			const r = await post<{ sent: number; skipped: number; failed: number }>(`${base}/email`, {});
			toast(t('spay.email_toast', { n: r.sent }));
			if (r.skipped) toast(t('spay.email_skipped', { n: r.skipped }));
			await refresh();
		} catch (e) {
			toastError(e);
		} finally {
			busy = '';
		}
	}

	async function cancel() {
		if (!(await ask({ title: t('spay.cancel_title'), body: t('spay.cancel_body'), confirm: t('spay.cancel'), danger: true }))) return;
		act('cancel', () => post<Batch>(`${base}/cancel`), 'spay.cancelled_toast');
	}

	// --- Through the bank -----------------------------------------------------------------------------------
	let confirmOpen = $state(false);
	let purpose = $state('');
	let purposeError = $state('');
	let ibansOk = $state(false);
	const route = $derived(batch?.bank_route ?? null);
	const warned = $derived(route?.iban_warnings ?? []);
	const bank = $derived(batch?.bank ?? null);
	// What the bank has not answered yet: sent again with the same keys.
	const unanswered = $derived(bank?.payments.filter((p) => p.status === 'unknown' || p.status === 'not_sent') ?? []);
	const open_ = $derived(bank?.payments.some((p) => p.status === 'unknown' || p.status === 'pending') ?? false);

	function confirmSend() {
		purpose = route?.purpose ?? '';
		purposeError = '';
		ibansOk = false;
		confirmOpen = true;
	}

	async function sendBank() {
		if (!route) return;
		busy = 'bank';
		purposeError = '';
		try {
			batch = await post<Batch>(`${base}/bank-send`, {
				live: !route.sandbox,
				purpose: batch?.method === 'biller' ? undefined : purpose.trim() || undefined,
				ibans_confirmed: warned.length ? ibansOk : undefined
			});
			confirmOpen = false;
			toast(t('bpay.sent_toast'));
			await refresh();
		} catch (e) {
			purposeError = fieldErrors(e).purpose ?? '';
			if (!purposeError) {
				confirmOpen = false;
				toastError(e);
				// An unanswered send is recorded: show it.
				batch = await get<Batch>(base).catch(() => batch);
			}
		} finally {
			busy = '';
		}
	}

	function checkBank() {
		return act('check', () => post<Batch>(`${base}/bank-status`), 'bpay.checked_toast');
	}

	const is = (...s: string[]) => !!batch && s.includes(batch.status);
	// Sent through the bank: no "mark sent" or file (it could be paid twice); no cancel while the bank has (or may have) any.
	const viaBank = $derived(batch?.method === 'biller' || !!bank);
	// Supplier credit covers every bill: no money to send, marking it sent sets the credit off (no file, no bank send).
	const nothing = $derived(!bank && Number(batch?.total) === 0);
	// Bills of one supplier account travel as one transfer (`end_to_end`).
	const transfers = $derived(
		batch?.items
			? [...new Set(batch.items.map((i) => i.end_to_end))].map((ref) => {
					const items = batch!.items!.filter((i) => i.end_to_end === ref);
					return { ref, items, first: items[0]! };
				})
			: []
	);
	// The payments a send makes: the transfers with something to pay, or what the bank has not answered.
	const toSend = $derived(bank ? unanswered.length : transfers.filter((tr) => tr.items.reduce((n, i) => n + Number(i.amount), 0) !== 0).length);
</script>

<svelte:head><title>{batch?.number ?? t('spay.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !batch}
		<div class="stack"><div class="skeleton" style="height: 40px; width: 40%"></div><div class="skeleton" style="height: 320px"></div></div>
	{:else}
		<div class="page-head">
			<div class="stack tight">
				<a href="/c/{cid}/supplier-payments" class="small"><span class="back-arrow">←</span> {t('spay.title')}</a>
				<div class="row">
					<h1 class="mono">{batch.number}</h1>
					<span class="badge {tone(batch.status)}">{tc('spay.st', batch.status)}</span>
				</div>
				<p class="muted small">
					{batch.account_name ?? '—'} · {date(batch.execution_date)} · <span class="num strong">{money(batch.total, batch.currency)}</span> ·
					{t('spay.bills_n', { n: batch.bills })}
				</p>
			</div>
			{#if canWrite()}
				<div class="row actions">
					{#if is('pending') && isAdmin() && batch.can_approve}
						<button class="btn primary" onclick={() => act('approve', () => post<Batch>(`${base}/approve`), 'spay.approved_toast')} disabled={!!busy}>
							<Icon name="approve" size={18} />{t('spay.approve')}
						</button>
					{/if}
					{#if is('approved') && route?.enabled && !route.file_downloaded && isAdmin() && !bank && !nothing}
						<button class="btn primary" onclick={confirmSend} disabled={!!busy}><Icon name="send" size={18} />{t('bpay.send')}</button>
					{/if}
					{#if is('approved') && !viaBank}
						<button class="btn" class:primary={!route?.enabled || nothing} onclick={() => act('sent', () => post<Batch>(`${base}/mark-sent`), 'spay.sent_toast')} disabled={!!busy}>
							<Icon name="check" size={18} />{batch.method === 'cheque' ? t('chq.batch_issue') : t('spay.mark_sent')}
						</button>
					{/if}
					{#if is('sent', 'paid')}
						<button class="btn" onclick={email} disabled={!!busy}><Icon name="send" size={18} />{t('spay.email')}</button>
					{/if}
					{#if is('pending', 'approved', 'sent') && !bank?.live}
						<button class="btn ghost danger" onclick={cancel} disabled={!!busy}>{t('spay.cancel')}</button>
					{/if}
				</div>
			{/if}
		</div>

		<div class="grid two">
			<section class="card stack">
				{#if is('pending')}
					<div class="alert" role="status">
						<strong>{t('spay.awaiting')}</strong>
						{#if !batch.can_approve}<br />{t('spay.own_batch_hint')}{/if}
					</div>
				{/if}
				{#if bank}
					<!-- Sent through the bank connection: what the bank said of each transfer (docs/BANK-PAYMENTS.md). -->
					<div class="row between wrap">
						<h2>{t('bpay.title')}</h2>
						<span class="badge {bank.sandbox ? 'info' : 'danger'}">{bank.sandbox ? t('bpay.sandbox') : t('bpay.live')}</span>
					</div>
					<p class="small muted">
						{bank.provider_name} · {t('bpay.sent_by', { name: bank.sent_by_name, date: dateTime(bank.attempts[bank.attempts.length - 1] ?? '') })}{#if bank.checked_at}{' · '}{t('bpay.checked', { date: dateTime(bank.checked_at) })}{/if}
					</p>
					{#if unanswered.length}<div class="alert" role="status">{t('bpay.unknown_hint')}</div>{/if}
					<ul class="list bankpays">
						{#each bank.payments as p (p.end_to_end)}
							<li class="list-item">
								<span class="grow stack tight">
									<span class="mono small">{p.end_to_end}</span>
									{#if p.reference}<span class="small muted">{t('bpay.reference')} <span class="mono" dir="ltr">{p.reference}</span></span>{/if}
									{#if p.reason}<span class="small muted">{t('bpay.reason', { code: p.reason })}</span>{/if}
									{#if p.released?.length}
										<span class="small">{t('bpay.released', { bills: p.released.map((i) => i.bill_number ?? date(i.bill_date)).join(', ') })}</span>
									{/if}
								</span>
								<span class="stack tight end">
									<span class="num strong">{money(p.amount, batch.currency)}</span>
									<span class="badge {bankTone(p.status)}">{tc('bpay.st', p.status)}</span>
								</span>
							</li>
						{/each}
					</ul>
					{#if canWrite()}
						<div class="row wrap">
							{#if open_}<button class="btn" onclick={checkBank} disabled={!!busy}><Icon name="refresh" size={18} />{t('bpay.check')}</button>{/if}
							{#if unanswered.length && route?.enabled && isAdmin()}
								<button class="btn primary" onclick={confirmSend} disabled={!!busy}><Icon name="send" size={18} />{t('bpay.send_again')}</button>
							{/if}
						</div>
					{/if}
					<p class="small muted">{t('bpay.reconcile_hint')}</p>
				{:else if route && is('approved') && !nothing}
					<div class="row between wrap">
						<h2>{t('bpay.title')}</h2>
						<span class="badge {route.sandbox ? 'info' : 'danger'}">{route.sandbox ? t('bpay.sandbox') : t('bpay.live')}</span>
					</div>
					{#if route.file_downloaded}<p class="alert small" role="status">{t('bpay.file_downloaded')}</p>
					{:else}<p class="small muted">{t(batch.method === 'biller' ? 'bpay.intro_biller' : 'bpay.intro', { bank: route.provider_name })}</p>{/if}
					{#if !route.file_downloaded && !route.enabled}<p class="small">{t('bpay.off_hint')} <a href="/c/{cid}/supplier-payments">{t('spay.settings')}</a></p>{/if}
				{/if}
				{#if batch.method === 'biller' && batch.biller}
					<h2>{t('bpay.biller_card')}</h2>
					<dl class="facts small">
						<dt>{t('bpay.biller')}</dt><dd>{batch.biller.name}</dd>
						<dt>{t('bpay.consumer')}</dt><dd class="mono" dir="ltr">{batch.biller.consumer_number}</dd>
						{#if batch.biller.bill_type}<dt>{t('bpay.bill_type')}</dt><dd>{batch.biller.bill_type}</dd>{/if}
						{#if batch.biller.amount_due}<dt>{t('bpay.due')}</dt><dd><span class="num">{money(batch.biller.amount_due, batch.currency)}</span></dd>{/if}
						{#if batch.biller.has_auth_code}<dt>{t('bpay.auth_code')}</dt><dd>{t('bpay.has_pin')}</dd>{/if}
					</dl>
				{:else if batch.method === 'cheque'}
					<!-- Paid by cheque (docs/BANK.md "Cheques"): marking it sent issues a cheque per supplier, printed from Bank → Cheques. -->
					<h2>{t('chq.batch_cheque')}</h2>
					<p class="small muted">{is('paid') ? t('chq.batch_issued', { n: batch.cheques?.length ?? 0 }) : t('chq.batch_cheque_hint')}</p>
					{#if is('paid')}<a class="btn" href="/c/{cid}/bank?view=cheques"><Icon name="printer" size={18} />{t('chq.open_register')}</a>{/if}
				{:else if nothing}
					<p class="alert small" role="status">{t('spay.nothing_to_pay')}</p>
				{:else if !bank}
					<h2>{t('spay.file')}</h2>
					<p class="small muted">{t('spay.file_hint')}</p>
					<div class="row wrap">
						<button class="btn" onclick={() => download('pain001')} disabled={!is('approved', 'sent', 'paid') || !!busy}><Icon name="download" size={18} />{t('spay.download_pain')}</button>
						<button class="btn" onclick={() => download('csv')} disabled={!is('approved', 'sent', 'paid') || !!busy}><Icon name="download" size={18} />{t('spay.download_csv')}</button>
					</div>
					{#if is('sent')}<p class="small muted">{t('spay.reconcile_hint')}</p>{/if}
				{/if}
			</section>
			<section class="card stack tight small">
				<span>{t('spay.made_by', { name: batch.created_by_name })} · {dateTime(batch.created_at)}</span>
				{#if batch.approved_by_name && batch.approved_at}<span>{t('spay.approved_by', { name: batch.approved_by_name })} · {dateTime(batch.approved_at)}</span>{/if}
				{#if batch.sent_at}<span>{tc('spay.st', 'sent')} · {dateTime(batch.sent_at)}</span>{/if}
				{#if batch.remitted_at}<span>{t('spay.remitted', { date: dateTime(batch.remitted_at) })}</span>{/if}
				{#if batch.note}<span class="muted">{batch.note}</span>{/if}
			</section>
		</div>

		<section class="card flush">
			<ul class="list">
				{#each transfers as tr (tr.ref)}
					<li class="list-item transfer">
						<span class="grow stack tight">
							<span class="strong">{tr.first.supplier_name}</span>
							{#if tr.first.iban}<span class="small muted mono" dir="ltr">{tr.first.iban}{tr.first.bic ? ` · ${tr.first.bic}` : ''}</span>{/if}
							<span class="small muted">{t('spay.reference')}: <span class="mono">{tr.ref}</span></span>
							<span class="small">
								{#each tr.items as i (i.expense_id)}
									<span class="bill">{Number(i.amount) < 0 ? `${t('spay.credit_note')} ` : ''}{i.bill_number ?? date(i.bill_date)} · {money(i.amount, batch.currency)}</span>
								{/each}
							</span>
						</span>
						<span class="num strong">{money(String(tr.items.reduce((n, i) => n + Number(i.amount), 0).toFixed(2)), batch.currency)}</span>
					</li>
				{/each}
			</ul>
		</section>
		<LinkedFiles {cid} kind="payment_batch" {id} />

		{#if route}
			<!-- The confirmation step: sandbox or live, said before any money moves. -->
			<Modal bind:open={confirmOpen} title={t('bpay.send')}>
				<div class="stack">
					<div class="alert {route.sandbox ? '' : 'danger'}" role="alert">
						<strong>{route.sandbox ? t('bpay.sandbox') : t('bpay.live')}</strong> · {route.sandbox ? t('bpay.sandbox_note') : t('bpay.live_note', { account: batch.account_name ?? '' })}
					</div>
					<dl class="facts">
						<dt>{t('bpay.bank')}</dt><dd>{route.provider_name}</dd>
						<dt>{t('bpay.from')}</dt><dd>{batch.account_name ?? '—'}</dd>
						<dt>{t('bpay.payments')}</dt><dd><span class="num">{toSend}</span></dd>
						<dt>{t('spay.total')}</dt><dd><span class="num strong">{money(bank ? String(unanswered.reduce((n, p) => n + Number(p.amount), 0).toFixed(2)) : batch.total, batch.currency)}</span></dd>
						<dt>{t('spay.date')}</dt><dd>{date(batch.execution_date)}</dd>
						{#if batch.biller}<dt>{t('bpay.biller')}</dt><dd>{batch.biller.name} · <span class="mono" dir="ltr">{batch.biller.consumer_number}</span></dd>{/if}
					</dl>
					{#if batch.method !== 'biller' && !bank}
						<Field id="bp-purpose" label={t('bpay.purpose')} bind:value={purpose} maxlength={3} dir="ltr" hint={t('bpay.purpose_hint')} error={purposeError} />
					{/if}
					{#if warned.length}
						<!-- IBAN checks with the bank that warn (docs/BANK-CONNECTORS.md "IBAN verification"): confirmed before money moves. -->
						<div class="alert warn stack tight" role="alert">
							<strong>{t('bpay.iban_warn_title')}</strong>
							<ul class="warned">
								{#each warned as w (w.supplier_id)}
									<li>{w.name ?? '—'} · {t(`ibc.result.${ibanOutcome({ valid: w.valid, result: w.result } as IbanCheck).key}`)}</li>
								{/each}
							</ul>
							<span class="small">{t('bpay.iban_warn_body')}</span>
							<label class="row small"><input type="checkbox" bind:checked={ibansOk} />{t('bpay.iban_confirm')}</label>
						</div>
					{/if}
					<div class="row end">
						<button class="btn" onclick={() => (confirmOpen = false)}>{t('common.cancel')}</button>
						<button class="btn primary" class:danger={!route.sandbox} onclick={sendBank} disabled={!!busy || (warned.length > 0 && !ibansOk)}>{busy === 'bank' ? t('common.loading') : t('bpay.confirm')}</button>
					</div>
				</div>
			</Modal>
		{/if}
	{/if}
</div>

<style>
	.warned {
		margin: 0;
		padding-inline-start: 1.2em;
	}
	.actions,
	.wrap {
		flex-wrap: wrap;
	}
	.two {
		display: grid;
		gap: var(--s2);
		grid-template-columns: 1fr;
		margin-block-end: var(--s2);
		align-items: start;
	}
	@media (min-width: 900px) {
		.two {
			grid-template-columns: 2fr 1fr;
		}
	}
	.transfer {
		align-items: flex-start;
	}
	.bill {
		display: inline-block;
		margin-inline-end: var(--s2);
	}
	.bankpays {
		border: 1px solid var(--line);
		border-radius: var(--radius);
	}
	.end {
		align-items: flex-end;
	}
	.facts {
		display: grid;
		grid-template-columns: auto 1fr;
		gap: 6px var(--s2);
		margin: 0;
	}
	.facts dt {
		color: var(--muted);
	}
	.facts dd {
		margin: 0;
	}
</style>
