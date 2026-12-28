<script lang="ts">
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { goto } from '$app/navigation';
	import { ApiError, downloadBlob, get, getBlob, logoUrl, post } from '#lib/api.ts';
	import { app, canWrite, errorText, toast, toastError } from '#lib/state.svelte.ts';
	import { changedMeanwhile } from '#lib/changed.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { money } from '#lib/format.ts';
	import type { Invoice } from '#lib/types.ts';
	import type { Quote } from '#lib/sales.ts';
	import InvoiceDocument from '#lib/components/InvoiceDocument.svelte';
	import SendShare from '#lib/components/SendShare.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import CustomValues from '#lib/components/CustomValues.svelte';

	const cid = $derived(page.params.cid!);
	const id = $derived(page.params.id!);
	const base = $derived(`/api/companies/${cid}/quotes/${id}`);
	let quote = $state<Quote | null>(null);
	let error = $state('');
	let busy = $state<string | null>(null);
	let logo = $state<string | null>(null);

	async function load() {
		try {
			quote = await get<Quote>(base);
		} catch (e) {
			error = errorText(e);
		}
	}

	$effect(() => {
		base;
		const company = cid;
		untrack(async () => {
			quote = null;
			error = '';
			await load();
			if (app.me?.companies.find((c) => c.id === company)?.has_logo) logo = await logoUrl(company);
		});
	});

	async function setStatus(status: 'sent' | 'accepted' | 'declined') {
		busy = status;
		try {
			quote = await post<Quote>(`${base}/status`, { status, updated_at: quote?.updated_at });
			toast(t('sq.updated'));
		} catch (e) {
			if (await changedMeanwhile(e, load)) return;
			toastError(e);
		} finally {
			busy = null;
		}
	}

	async function proforma() {
		busy = 'pdf';
		try {
			downloadBlob(await getBlob(`${base}/pdf?proforma=1`), `${quote?.number ?? 'quote'}-proforma.pdf`);
		} catch (e) {
			toastError(e);
		} finally {
			busy = null;
		}
	}

	async function pdf() {
		busy = 'pdf';
		try {
			downloadBlob(await getBlob(`${base}/pdf`), `${quote?.number ?? 'quote'}.pdf`);
		} catch (e) {
			toastError(e);
		} finally {
			busy = null;
		}
	}

	// A deal that has an invoice or a sales order already gets a further one only when confirmed.
	async function take<T>(path: string, label: string): Promise<T | null> {
		const updated_at = quote?.updated_at;
		try {
			return await post<T>(`${base}/${path}`, { updated_at });
		} catch (e) {
			if (!(e instanceof ApiError) || e.error !== 'deal_invoiced') throw e;
			if (!(await ask({ title: label, body: t('err.deal_invoiced'), confirm: label }))) return null;
			return await post<T>(`${base}/${path}`, { another: true, updated_at });
		}
	}

	async function convert() {
		busy = 'convert';
		try {
			const r = await take<{ invoice_id: string }>('convert', t('sq.convert'));
			if (!r) return;
			toast(t('sq.converted_toast'));
			await goto(`/c/${cid}/invoices/${r.invoice_id}`);
		} catch (e) {
			if (await changedMeanwhile(e, load)) return;
			toastError(e);
		} finally {
			busy = null;
		}
	}

	async function toOrder() {
		busy = 'order';
		try {
			const r = await take<{ order_id: string }>('order', t('so.convert_quote'));
			if (!r) return;
			toast(t('so.from_quote_toast'));
			await goto(`/c/${cid}/orders/${r.order_id}`);
		} catch (e) {
			if (await changedMeanwhile(e, load)) return;
			toastError(e);
		} finally {
			busy = null;
		}
	}

	const badge: Record<string, string> = { draft: '', sent: 'info', accepted: 'ok', expired: 'warn', declined: 'danger', converted: 'accent' };
	const open = $derived(!!quote && ['draft', 'sent', 'expired', 'accepted'].includes(quote.status));
	const editable = $derived(!!quote && ['draft', 'sent', 'expired'].includes(quote.status));
</script>

<svelte:head><title>{quote?.number ?? t('sq.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !quote || !app.company}
		<div class="stack"><div class="skeleton" style="height: 40px; width: 40%"></div><div class="skeleton" style="height: 480px"></div></div>
	{:else}
		<div class="page-head no-print">
			<div class="stack tight">
				<a href="/c/{cid}/quotes" class="small"><span class="back-arrow">←</span> {t('sq.title')}</a>
				<div class="row">
					<h1 class="mono">{quote.number}</h1>
					<span class="badge {badge[quote.status]}">{tc('sqs', quote.status)}</span>
				</div>
				<p class="muted small">{quote.customer?.name ?? ''} · {money(quote.totals.tax_inclusive, quote.currency)}</p>
			</div>
			<div class="row actions">
				<button class="btn" onclick={() => print()}><Icon name="printer" size={18} />{t('view.print')}</button>
				<button class="btn" onclick={pdf} disabled={!!busy}><Icon name="download" size={18} />{t('view.pdf')}</button>
				<button class="btn" onclick={proforma} disabled={!!busy} title={t('pf.hint')}><Icon name="file" size={18} />{t('pf.download')}</button>
				{#if canWrite()}
					{#if editable}<a class="btn" href="/c/{cid}/quotes/{quote.id}/edit"><Icon name="edit" size={18} />{t('common.edit')}</a>{/if}
					{#if quote.status === 'draft'}
						<button class="btn" onclick={() => setStatus('sent')} disabled={!!busy}>{t('sq.mark_sent')}</button>
					{/if}
					{#if ['draft', 'sent', 'expired'].includes(quote.status)}
						<button class="btn" onclick={() => setStatus('accepted')} disabled={!!busy}><Icon name="check" size={18} />{t('sq.accept')}</button>
						<button class="btn ghost danger" onclick={() => setStatus('declined')} disabled={!!busy}>{t('sq.decline')}</button>
					{/if}
					{#if open}
						<button class="btn" onclick={toOrder} disabled={!!busy}>
							<Icon name="clipboard" size={18} />{busy === 'order' ? t('common.loading') : t('so.convert_quote')}
						</button>
						<button class="btn primary" onclick={convert} disabled={!!busy}>
							<Icon name="file" size={18} />{busy === 'convert' ? t('common.loading') : t('sq.convert')}
						</button>
					{/if}
				{/if}
				{#if quote.sales_order}
					<a class="btn primary" href="/c/{cid}/orders/{quote.sales_order.id}"><Icon name="clipboard" size={18} />{t('so.open_order', { number: quote.sales_order.number })}</a>
				{/if}
				{#if quote.invoice_id}
					<a class="btn primary" href="/c/{cid}/invoices/{quote.invoice_id}"><Icon name="file" size={18} />{t('sq.open_invoice')}</a>
				{/if}
			</div>
		</div>

		<div class="layout">
			<InvoiceDocument invoice={quote as unknown as Invoice} seller={app.company.profile} {logo} />
			<aside class="stack no-print">
				{#key quote.id}<CustomValues {cid} object="quote" id={quote.id} values={quote.custom_fields} editable={canWrite()} onsaved={load} />{/key}
				<SendShare {cid} kind="quote" id={quote.id} number={quote.number ?? ''} customerEmail={quote.customer?.email ?? null} version={quote.updated_at} onsent={load} />
			</aside>
		</div>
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
	@media print {
		.layout {
			display: block;
		}
	}
</style>
