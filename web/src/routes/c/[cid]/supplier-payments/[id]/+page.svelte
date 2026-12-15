<script lang="ts">
	// One supplier payment batch (docs/SUPPLIERS.md "Paying suppliers"): the second approval, the bank files, sent
	// to the bank, remittance advice, cancelling; it is paid once its bank line is matched under Bank.
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { downloadBlob, get, getBlob, post } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { canWrite, errorText, isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, dateTime, money } from '#lib/format.ts';
	import { tone, type Batch } from '#lib/suppliers.ts';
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

	async function act(name: string, run: () => Promise<Batch>, done: string) {
		busy = name;
		try {
			batch = await run();
			toast(t(done as 'spay.sent_toast'));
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
			batch = await get<Batch>(base);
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

	const is = (...s: string[]) => !!batch && s.includes(batch.status);
	// Bills of one supplier account travel as one transfer (`end_to_end`).
	const transfers = $derived(
		batch?.items
			? [...new Set(batch.items.map((i) => i.end_to_end))].map((ref) => {
					const items = batch!.items!.filter((i) => i.end_to_end === ref);
					return { ref, items, first: items[0]! };
				})
			: []
	);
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
					{#if is('approved')}
						<button class="btn primary" onclick={() => act('sent', () => post<Batch>(`${base}/mark-sent`), 'spay.sent_toast')} disabled={!!busy}>
							<Icon name="check" size={18} />{batch.method === 'cheque' ? t('chq.batch_issue') : t('spay.mark_sent')}
						</button>
					{/if}
					{#if is('sent', 'paid')}
						<button class="btn" onclick={email} disabled={!!busy}><Icon name="send" size={18} />{t('spay.email')}</button>
					{/if}
					{#if is('pending', 'approved', 'sent')}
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
				{#if batch.method === 'cheque'}
					<!-- Paid by cheque (docs/BANK.md "Cheques"): marking it sent issues a cheque per supplier, printed from Bank → Cheques. -->
					<h2>{t('chq.batch_cheque')}</h2>
					<p class="small muted">{is('paid') ? t('chq.batch_issued', { n: batch.cheques?.length ?? 0 }) : t('chq.batch_cheque_hint')}</p>
					{#if is('paid')}<a class="btn" href="/c/{cid}/bank?view=cheques"><Icon name="printer" size={18} />{t('chq.open_register')}</a>{/if}
				{:else}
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
	{/if}
</div>

<style>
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
</style>
