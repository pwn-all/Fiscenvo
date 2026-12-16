<script lang="ts" module>
	// 80 mm receipt (docs/POS.md). Plain `rc-` class names, so one stylesheet styles the copy on screen and the
	// printed one: an invisible frame holding only the receipt, with an 80 mm page.
	export const RECEIPT_CSS = `
.rc{width:72mm;max-width:100%;margin:0 auto;padding:4mm 0;background:#fff;color:#000;font:12px/1.35 system-ui,-apple-system,'Segoe UI',Tahoma,'Noto Sans Arabic',sans-serif;font-variant-numeric:tabular-nums}
.rc p{margin:0}
.rc-c{text-align:center}
.rc-b{font-weight:700}
.rc-big{font-size:14px;font-weight:700}
.rc-ar{direction:rtl;unicode-bidi:isolate}
.rc hr{border:0;border-top:1px dashed #000;margin:6px 0}
.rc-row{display:flex;justify-content:space-between;gap:8px}
.rc-row>:last-child{text-align:right;white-space:nowrap}
.rc-muted{color:#333;font-size:11px}
.rc-total{font-size:15px;font-weight:700;margin-top:2px}
.rc-item{margin-top:4px}
.rc-mono{font-family:ui-monospace,Menlo,Consolas,monospace}
`;

	/** Prints the receipt alone on an 80 mm page (a thermal printer through the system print dialog). */
	export function printReceipt(el: HTMLElement) {
		const frame = document.createElement('iframe');
		frame.setAttribute('aria-hidden', 'true');
		frame.style.cssText = 'position:fixed;bottom:0;width:0;height:0;border:0';
		document.body.append(frame);
		const doc = frame.contentDocument!;
		doc.open();
		doc.write(
			`<!doctype html><html><head><meta charset="utf-8"><title>&nbsp;</title><style>${RECEIPT_CSS}@page{size:80mm auto;margin:2mm}body{margin:0;background:#fff}</style></head><body>${el.outerHTML}</body></html>`
		);
		doc.close();
		const win = frame.contentWindow!;
		win.onafterprint = () => frame.remove();
		setTimeout(() => {
			win.focus();
			win.print();
		}, 50);
	}
</script>

<script lang="ts">
	import { bi, type Key } from '#lib/i18n/index.svelte.ts';
	import { sumAmounts } from '#lib/calc.ts';
	import { lineGross, type Receipt } from '#lib/pos.ts';

	let { receipt, el = $bindable() }: { receipt: Receipt; el?: HTMLElement } = $props();

	const d = $derived(receipt.document);
	const seller = $derived(d.seller);
	const credit = $derived(d.kind === 'credit_note');
	// The words the law asks for: "Tax Invoice" (simplified to a consumer: Executive Regulation Art. 59(2)), or "Tax Credit Note".
	const title = $derived(credit ? bi('p.credit_note') : d.b2c ? bi('p.simplified_tax_invoice') : bi('p.tax_invoice'));
	const n2 = new Intl.NumberFormat('en-AE', { minimumFractionDigits: 2, maximumFractionDigits: 2 });
	const nq = new Intl.NumberFormat('en-AE', { maximumFractionDigits: 4 });
	const amt = (v?: string | null) => n2.format(Number(v ?? 0));
	const when = (v?: string) =>
		v ? new Intl.DateTimeFormat('en-GB', { dateStyle: 'short', timeStyle: 'short', timeZone: 'Asia/Dubai' }).format(new Date(v)) : '';
	const day = (v?: string) => (v ? v.split('-').reverse().join('/') : '');
	const address = (a?: { building?: string; street: string; additional?: string; city: string; emirate?: string }) =>
		a ? [a.building, a.street, a.additional, a.city, a.emirate ? bi(`emirate.${a.emirate}` as Key).en : ''].filter(Boolean).join(', ') : '';
	const rate = (c: string) => (c === 'S' ? '5%' : c === 'Z' ? '0%' : bi(`tax.${c}` as Key).en);
	const foreign = $derived(receipt.foreign ?? []);
	// Cash handed over in the sale's currency: what reached the document plus the change, less foreign cash.
	const cashGiven = (amount: string) => sumAmounts([amount, receipt.change, ...foreign.map((f) => `-${f.value}`)]);
</script>

{#snippet L(key: Key)}{bi(key).en} / <span class="rc-ar" lang="ar">{bi(key).ar}</span>{/snippet}

<svelte:head>{@html `<style>${RECEIPT_CSS}</style>`}</svelte:head>

<article class="rc" bind:this={el} dir="ltr" lang="en">
	<div class="rc-c">
		{#if seller.trade_name}<p class="rc-big">{seller.trade_name}</p>{/if}
		<p class="rc-b">{seller.legal_name}</p>
		{#if seller.legal_name_ar}<p class="rc-b rc-ar" lang="ar">{seller.legal_name_ar}</p>{/if}
		<p>{address(seller.address)}</p>
		{#if seller.phone}<p>{seller.phone}</p>{/if}
		{#if seller.trn}<p>{@render L('p.trn')}: <span class="rc-mono">{seller.trn}</span></p>{/if}
	</div>
	<hr />
	<p class="rc-c rc-big">{title.en}</p>
	<p class="rc-c rc-big rc-ar" lang="ar">{title.ar}</p>
	<div class="rc-row"><span>{@render L('p.number')}</span><span class="rc-mono">{d.number}</span></div>
	<div class="rc-row"><span>{@render L('p.date')}</span><span>{when(receipt.sold_at ?? d.issued_at) || day(d.issue_date)}</span></div>
	{#if credit && d.credit_note}
		<div class="rc-row"><span>{@render L('p.original_invoice')}</span><span class="rc-mono">{d.credit_note.original_number} · {day(d.credit_note.original_issue_date)}</span></div>
		<p class="rc-muted">{@render L('p.reason')}: {@render L(`cr.${d.credit_note.reason_code}` as Key)}</p>
	{/if}
	{#if !d.b2c && d.customer}
		<hr />
		<p class="rc-b">{@render L('p.buyer')}</p>
		<p>{d.customer.legal_name || d.customer.name}</p>
		{#if d.customer.trn}<p>{@render L('p.trn')}: <span class="rc-mono">{d.customer.trn}</span></p>{/if}
		<p class="rc-muted">{address(d.customer.address)}</p>
	{/if}
	<hr />
	{#each d.lines as l, i (i)}
		<p class="rc-item">{l.name || l.description}</p>
		<div class="rc-row rc-muted">
			<span>{nq.format(Number(l.quantity))} × {amt(l.unit_price)}{l.discount_percent ? ` −${l.discount_percent}%` : ''} · {rate(l.tax_category)}</span>
			<span>{amt(lineGross(d.totals, i))}</span>
		</div>
	{/each}
	<hr />
	{#each d.adjustments ?? [] as a, i (i)}
		<div class="rc-row"><span>{a.reason} · {rate(a.tax_category)}</span><span>{a.charge ? '+' : '−'}{amt(d.totals.adjustments?.[i]?.amount)}</span></div>
	{/each}
	<div class="rc-row"><span>{@render L('p.subtotal')}</span><span>{amt(d.totals.tax_exclusive)}</span></div>
	{#each d.totals.breakdown as b (b.category)}
		<div class="rc-row"><span>{@render L('p.vat')} {rate(b.category)}</span><span>{amt(b.tax)}</span></div>
	{/each}
	<div class="rc-row rc-total"><span>{@render L('p.total')} {d.currency}</span><span>{amt(d.totals.tax_inclusive)}</span></div>
	{#if d.currency !== 'AED'}
		<!-- Another currency: the VAT in AED and the rate (Executive Regulation Art. 59(1); Decree-Law Art. 69). -->
		<div class="rc-row"><span>{@render L('p.pos_vat_aed')}</span><span>{amt(d.totals.tax_total_aed)}</span></div>
		<div class="rc-row"><span>{@render L('p.rate')}</span><span>{d.exchange_rate}</span></div>
	{/if}
	<hr />
	{#if credit}<p class="rc-b">{@render L('p.refund_paid')}</p>{/if}
	{#each receipt.tenders as p, i (i)}
		{@const own = p.method === 'cash' && !credit ? cashGiven(p.amount) : p.amount}
		{#if Number(own) > 0}
			<div class="rc-row">
				<span>{@render L(p.method === 'cash' ? 'p.cash' : 'p.card')}{p.terminal?.card ? ` ${p.terminal.card}` : ''}</span>
				<span>{amt(own)}</span>
			</div>
		{/if}
	{/each}
	{#each foreign as f (f.currency)}
		<div class="rc-row"><span>{@render L('p.cash')} {f.currency} {amt(f.amount)} × {f.rate}</span><span>{amt(f.value)}</span></div>
	{/each}
	{#if Number(receipt.change) > 0}<div class="rc-row"><span>{@render L('p.change')}</span><span>{amt(receipt.change)}</span></div>{/if}
	{#if seller.invoice_footer}<hr /><p class="rc-c rc-muted">{seller.invoice_footer}</p>{/if}
	<hr />
	<p class="rc-c">{@render L('p.thanks')}</p>
</article>
