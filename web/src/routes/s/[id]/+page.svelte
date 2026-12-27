<script lang="ts">
	// Public customer view of a shared invoice, quote, sales order or delivery note. The key is in the URL fragment, which the
	// browser never sends to the server; the document is decrypted here and nowhere else.
	import { onMount } from 'svelte';
	import { page } from '$app/state';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { safeUrl } from '#lib/validators.ts';
	import { openShare, ShareError, type PayslipSnapshot, type Snapshot } from '#lib/sales.ts';
	import InvoiceDocument from '#lib/components/InvoiceDocument.svelte';
	import DeliveryDocument from '#lib/components/DeliveryDocument.svelte';
	import type { Delivery } from '#lib/orders.ts';
	import LangSwitch from '#lib/components/LangSwitch.svelte';
	import Icon from '#lib/components/Icon.svelte';

	let snap = $state<Snapshot | null>(null);
	let problem = $state<'gone' | 'updating' | 'bad' | 'error' | null>(null);

	onMount(async () => {
		const key = location.hash.slice(1);
		if (!key) return (problem = 'bad');
		try {
			snap = await openShare(page.params.id!, key);
		} catch (e) {
			problem = e instanceof ShareError ? e.code : 'error';
		}
	});

	// A payslip link carries its rows as printed, not a sales document.
	const slip = $derived((snap as unknown as PayslipSnapshot | null)?.kind === 'payslip' ? (snap as unknown as PayslipSnapshot) : null);
	const company = $derived(snap && !slip ? snap.seller.trade_name || snap.seller.legal_name : '');
	const payable = $derived(!!snap?.pay_url && snap.kind === 'invoice' && Number(snap.doc.totals.due) > 0);
</script>

<svelte:head>
	<title>{slip ? slip.title : snap ? `${snap.doc.number ?? ''} · ${company}` : t('app.name')}</title>
	<meta name="robots" content="noindex, nofollow" />
	<meta name="referrer" content="no-referrer" />
</svelte:head>

<div class="share">
	<header class="bar no-print">
		<span class="strong">{slip ? (slip.rows[0]?.[1] ?? t('app.name')) : snap ? t('pub.from', { company }) : t('app.name')}</span>
		<span class="row">
			{#if snap}
				{#if payable}<a class="btn primary" href={safeUrl(snap.pay_url)} rel="noopener noreferrer"><Icon name="send" size={18} />{t('pub.pay')}</a>{/if}
				<button class="btn" onclick={() => print()}><Icon name="printer" size={18} />{t('pub.print')}</button>
			{/if}
			<LangSwitch compact />
		</span>
	</header>

	{#if slip}
		<main class="doc">
			<article class="card stack slip">
				<h1>{slip.title}</h1>
				{#each slip.intro as line, i (i)}<p class="muted">{line}</p>{/each}
				<dl class="rows">
					{#each slip.rows as [label, value], i (i)}
						{#if label || value}<dt>{label}</dt><dd class="num" dir="auto">{value}</dd>{:else}<div class="gap" aria-hidden="true"></div>{/if}
					{/each}
				</dl>
			</article>
			<p class="small muted no-print secure"><Icon name="lock" size={14} />{t('pub.secure')}</p>
		</main>
	{:else if snap}
		<main class="doc">
			{#if snap.kind === 'delivery_note'}
				<DeliveryDocument note={snap.doc as unknown as Delivery} seller={snap.seller} logo={snap.logo} />
			{:else}
				<InvoiceDocument invoice={snap.doc} seller={snap.seller} logo={snap.logo} proforma={!!snap.proforma} />
			{/if}
			<p class="small muted no-print secure"><Icon name="lock" size={14} />{t('pub.secure')}</p>
		</main>
	{:else if problem}
		<main class="center">
			<div class="card stack tight">
				<Icon name="alert" size={24} />
				<p>{problem === 'gone' ? t('pub.gone') : problem === 'updating' ? t('pub.updating') : problem === 'bad' ? t('pub.bad') : t('err.unknown')}</p>
			</div>
		</main>
	{:else}
		<main class="center"><p class="muted" aria-live="polite">{t('pub.loading')}</p></main>
	{/if}
</div>

<style>
	.share {
		min-height: 100dvh;
		display: flex;
		flex-direction: column;
	}
	.bar {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: var(--s2);
		flex-wrap: wrap;
		padding: var(--s2) var(--s3);
	}
	.doc {
		width: 100%;
		max-width: 920px;
		margin: 0 auto;
		padding: 0 var(--s2) var(--s4);
	}
	.slip h1 {
		font-size: 1.25rem;
		margin: 0;
	}
	.rows {
		display: grid;
		grid-template-columns: 1fr auto;
		gap: 6px var(--s2);
		margin: 0;
	}
	.rows dt {
		color: var(--muted);
	}
	.rows dd {
		margin: 0;
		font-weight: 600;
		text-align: end;
		overflow-wrap: anywhere;
	}
	/* A phone: each label above its value. */
	@media (max-width: 560px) {
		.rows {
			grid-template-columns: minmax(0, 1fr);
			gap: 2px;
		}
		.rows dd {
			text-align: start;
			margin-block-end: var(--s1);
		}
	}
	.rows .gap {
		grid-column: 1 / -1;
		height: var(--s1);
		border-block-end: 1px solid var(--border);
	}
	.secure {
		display: flex;
		align-items: center;
		justify-content: center;
		gap: 6px;
		margin-block-start: var(--s2);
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
		.doc {
			padding: 0;
			max-width: none;
		}
	}
</style>
