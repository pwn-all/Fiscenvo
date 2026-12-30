<script lang="ts">
	// Bilingual (EN + AR) tax invoice / credit note, styled for A4 print.
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { bi, tc, type Key } from '#lib/i18n/index.svelte.ts';
	import { documentTitle } from '#lib/sales.ts';
	import { categoryVat, fmtCents, parseDec, printedPrice } from '#lib/calc.ts';
	import { display, fieldsOf, linkNames, loadFields, type FieldDef } from '#lib/custom.ts';
	import type { Address, CompanyProfile, Invoice } from '#lib/types.ts';
	import { en } from '#lib/i18n/en.ts';
	import { ar } from '#lib/i18n/ar.ts';

	let {
		invoice,
		seller,
		logo = null,
		proforma = false
	}: { invoice: Invoice; seller: CompanyProfile; logo?: string | null; /** A quote or order as a proforma invoice (B157). */ proforma?: boolean } = $props();

	const n2 = new Intl.NumberFormat('en-AE', { minimumFractionDigits: 2, maximumFractionDigits: 2 });
	const nq = new Intl.NumberFormat('en-AE', { maximumFractionDigits: 4 });
	const amt = (v?: string | null) => n2.format(Number(v ?? 0));
	const day = (v?: string | null) => (v ? v.split('-').reverse().join('/') : '');
	const emirateBoth = (code?: string) => (code ? `${en[`emirate.${code}` as keyof typeof en] ?? code} / ${ar[`emirate.${code}` as keyof typeof en] ?? code}` : '');

	// Custom fields marked "print" (docs/CUSTOMIZATION.md): an issued document shows what was frozen on
	// issue, a draft or a quote its fields as they are now (as its PDF does).
	let live = $state<FieldDef[]>([]);
	let names = $state<Record<string, string>>({});
	// A share link (no company in the address) carries what its PDF prints.
	const frozen = $derived(invoice.status === 'issued' || invoice.kind === 'self_billed' || !page.params.cid);
	$effect(() => {
		const c = page.params.cid;
		if (!c || frozen || !Object.keys(invoice.custom_fields ?? {}).length) return;
		untrack(async () => {
			live = fieldsOf(await loadFields(c).catch(() => []), 'sales').filter((f) => f.print);
			names = await linkNames(c, live);
		});
	});
	const printed = $derived(
		frozen
			? (invoice.printed ?? [])
			: live
					.map((f) => ({ name: f.label, name_ar: f.label_ar ?? undefined, value: display(f, invoice.custom_fields?.[f.key], (b) => (b ? 'Yes / نعم' : 'No / لا'), names) }))
					.filter((x) => x.value)
	);

	// Quotes and sales orders reuse this view with their own title and date ("valid until", "deliver by");
	// neither is a tax document.
	const isOrder = $derived((invoice.kind as string) === 'sales_order');
	const isQuote = $derived((invoice.kind as string) === 'quote' || isOrder);
	const selfBilled = $derived(invoice.kind === 'self_billed');
	// A deemed supply: nobody pays it (no bank details); a free-zone beneficiary other than the buyer (BTAE-01).
	const deemed = $derived(invoice.transaction_flags?.[1] === '1');
	const beneficiary = $derived(invoice.transaction_flags?.[0] === '1' ? invoice.beneficiary : undefined);
	const delivery = $derived(invoice.delivery?.address || invoice.delivery?.party_name ? invoice.delivery : undefined);
	const title = $derived(bi(documentTitle(invoice, seller.vat_registered, proforma)));
	// What a credit note corrects or a debit note adds to.
	const ref = $derived(invoice.kind === 'credit_note' || selfBilled ? invoice.credit_note : invoice.debit_note);
	// A self-billed invoice is the supplier's: the supplier heads it and we are billed.
	const issuer = $derived(
		selfBilled && invoice.customer
			? { ...invoice.customer, legal_name: invoice.customer.legal_name || invoice.customer.name, bank: undefined, invoice_footer: undefined }
			: seller
	);
	const buyer = $derived(selfBilled ? { ...seller, name: seller.legal_name } : invoice.customer);
	// Executive Regulation Art. 29(7): no VAT amount on a margin-scheme invoice, and a statement instead.
	const margin = $derived(invoice.lines.some((l) => l.tax_category === 'N'));
	// Executive Regulation Art. 59(1)(l): one statement per clause of Decree-Law Art. 48 among the reverse-charge lines.
	const rcKeys = $derived(
		isQuote ? [] : [...new Set(invoice.lines.filter((l) => l.tax_category === 'AE').map((l) => (l.rc_goods_type?.startsWith('DL8.48.3.') ? 'p.rc.3' : 'p.rc.8') as Key))]
	);
	const foreign = $derived(invoice.currency !== 'AED');
	// UAE Human Readability Format v1.0 (IBT-040, IBT-055, IBT-080): always show the country code, including AE.
	const addr = (a?: Address) =>
		a ? [a.building, a.street, a.additional, a.city, a.region, a.po_box ? `P.O. Box ${a.po_box}` : '', a.country?.trim()].filter(Boolean).join(', ') : '';
	const rateLabel = (c: string) => (c === 'S' || c === 'AE' ? '5%' : c === 'Z' ? '0%' : tc('tax', c));
	const vatMeta = (c: string) => (c === 'S' ? '5% (S)' : c === 'Z' ? '0% (Z)' : c === 'AE' ? '5% RC (AE)' : `${tc('tax', c)} (${c})`);
	const lineTotalAed = (lt?: { net_aed?: string; tax_aed?: string }) => (lt ? fmtCents(cents(lt.net_aed ?? '0') + cents(lt.tax_aed ?? '0')) : '0.00');
	const principal = $derived(invoice.principal);
	// Written off as a bad debt (docs/TAX-FILING.md "Bad debt relief"): what is neither paid nor still due.
	const cents = (v: string) => {
		const d = parseDec(v) ?? { v: 0n, s: 2 };
		return d.v * 10n ** BigInt(Math.max(0, 2 - d.s));
	};
	// AED as the UAE Dirham sign when the company shows it (`dirham_sign`); never both (CBUAE guidelines).
	const mark = (code: string) => (seller.dirham_sign && code === 'AED' ? '\u20C3' : code);
	// Retention withheld upfront and not released (docs/SALES-ORDERS.md "Retention"): billed, not due yet.
	const held = $derived(invoice.totals.retention_held ? cents(invoice.totals.retention_held) : 0n);
	const writtenOff = $derived.by(() => {
		// Retention written off (never asked for) shows here too, as on the PDF.
		if ((!invoice.write_offs?.length && !invoice.retention_events?.some((e) => e.kind === 'write_off')) || invoice.deemed) return 0n;
		const left = cents(invoice.totals.tax_inclusive) - cents(invoice.totals.paid) - cents(invoice.totals.due) - held;
		return left > 0n ? left : 0n;
	});
</script>

{#snippet L(key: Key)}
	{@const b = bi(key)}
	<span class="bi"><span>{b.en}</span><span lang="ar" dir="rtl">{b.ar}</span></span>
{/snippet}

<article class="paper" dir="ltr" lang="en" style="--accent: {seller.brand_color || '#0e7c66'}">
	{#if invoice.status === 'draft' && !isQuote}<div class="watermark" aria-hidden="true">{bi('p.draft').en} · {bi('p.draft').ar}</div>{/if}

	<header class="head">
		<div class="seller">
			{#if logo && !selfBilled}<img src={logo} alt="" class="logo" />{/if}
			<div>
				<div class="sname">{issuer.legal_name}</div>
				{#if issuer.legal_name_ar}<div class="sname" lang="ar" dir="rtl">{issuer.legal_name_ar}</div>{/if}
				<div class="muted">{addr(issuer.address)}</div>
				<div class="muted">{emirateBoth(issuer.address?.emirate)}</div>
				{#if issuer.trn}<div>{@render L('p.trn')}: <strong class="mono">{issuer.trn}</strong></div>{/if}
				{#if issuer.phone || issuer.email}<div class="muted">{[issuer.phone, issuer.email].filter(Boolean).join(' · ')}</div>{/if}
			</div>
		</div>
		<div class="title">
			<h1>{title.en}</h1>
			<h1 lang="ar" dir="rtl">{title.ar}</h1>
			{#if proforma && isQuote}
				<p class="strong">{bi('p.not_tax_invoice').en}</p>
				<p class="strong" lang="ar" dir="rtl">{bi('p.not_tax_invoice').ar}</p>
			{/if}
		</div>
	</header>

	<section class="meta">
		<div class="box">
			<div class="cap">{@render L('p.buyer')}</div>
			{#if buyer}
				<div class="strong">{buyer.legal_name || buyer.name}</div>
				{#if buyer.legal_name_ar}<div lang="ar" dir="rtl">{buyer.legal_name_ar}</div>{/if}
				<div class="muted">{addr(buyer.address)}</div>
				{#if buyer.address?.emirate}<div class="muted">{emirateBoth(buyer.address.emirate)}</div>{/if}
				{#if buyer.trn}<div>{@render L('p.trn')}: <strong class="mono">{buyer.trn}</strong></div>{/if}
			{/if}
			{#if delivery}
				<div class="cap deliver">{@render L('p.deliver_to')}</div>
				{#if delivery.party_name}<div class="strong">{delivery.party_name}</div>{/if}
				{#if delivery.address}
					<div class="muted">{addr(delivery.address)}</div>
					{#if delivery.address.emirate}<div class="muted">{emirateBoth(delivery.address.emirate)}</div>{/if}
				{/if}
				{#if delivery.party_id}<div class="mono">{delivery.party_id}</div>{/if}
			{/if}
		</div>
		<dl class="box facts">
			<dt>{@render L('p.number')}</dt><dd class="mono strong">{invoice.number ?? '—'}</dd>
			<dt>{@render L('p.date')}</dt><dd>{day(invoice.issue_date)}</dd>
			{#if !isQuote && invoice.type_code}<dt>{@render L('view.type_code')}</dt><dd class="mono">{invoice.type_code}</dd>{/if}
			<dt>{@render L('ed.currency')}</dt><dd class="mono">{invoice.currency}</dd>
			{#if invoice.due_date}<dt>{@render L(isOrder ? 'p.deliver_by' : isQuote ? 'p.valid_until' : 'p.due_date')}</dt><dd>{day(invoice.due_date)}</dd>{/if}
			{#if invoice.supply_date || invoice.supply_dropped}<dt>{@render L('p.supply_date')}</dt><dd>{day(invoice.supply_date || invoice.supply_dropped!)}</dd>{/if}
			{#if invoice.purchase_order}<dt>{@render L('p.po')}</dt><dd class="mono">{invoice.purchase_order}</dd>{/if}
			{#if invoice.delivery?.date}<dt>{@render L('p.delivered')}</dt><dd>{day(invoice.delivery.date)}</dd>{/if}
			{#if beneficiary}<dt>{@render L('p.beneficiary')}</dt><dd>{[beneficiary.name, beneficiary.id].filter(Boolean).join(' · ')}</dd>{/if}
			{#if ref?.original_number}
				<!-- A credit note for several invoices names each (MoF e-invoicing guidelines §12.2(3)). -->
				<dt>{@render L(ref.references?.length ? 'p.original_invoices' : 'p.original_invoice')}</dt>
				<dd class="mono">
					{ref.original_number} {day(ref.original_issue_date)}
					{#each ref.references ?? [] as r, k (k)}<br />{r.number} {day(r.issue_date)}{/each}
				</dd>
			{/if}
			{#if invoice.advances?.length}
				<dt>{@render L('p.advance_invoices')}</dt>
				<dd class="mono">{#each invoice.advances as a, k (k)}{#if k}<br />{/if}{a.number} {day(a.issue_date)}{/each}</dd>
			{/if}
			{#if ref}
				<dt>{@render L('p.reason')}</dt>
				<dd>{en[`cr.${ref.reason_code}` as keyof typeof en]} / <span lang="ar">{ar[`cr.${ref.reason_code}` as keyof typeof en]}</span>{#if ref.reason}<br />{ref.reason}{/if}</dd>
			{/if}
			{#if foreign}
				<dt>{@render L('p.exchange_rate')}</dt>
				<!-- The Central Bank's publication the rate is (Decree-Law Art. 69), when it is one (docs/FX-RATES.md). -->
				<dd class="mono">1 {invoice.currency} = {invoice.exchange_rate} AED{#if invoice.fx_source}{' · '}CBUAE {day(invoice.fx_source.date)}{/if}</dd>
			{/if}
			{#each printed as f, i (i)}
				<dt><span class="bi"><span>{f.name}</span>{#if f.name_ar}<span lang="ar" dir="rtl">{f.name_ar}</span>{/if}</span></dt>
				<dd dir="auto">{f.value}</dd>
			{/each}
		</dl>
	</section>

	<div class="table-wrap">
		<table class="lines">
			<thead>
				<tr>
					<th>#</th>
					<th class="desc">{@render L('p.description')}</th>
					<th class="n">{@render L('p.qty')}</th>
					<th class="n">{@render L('p.unit_price')}</th>
					<th class="n">{@render L('p.discount')}</th>
					{#if margin}
						<th class="n">{@render L('p.vat_rate')}</th>
						<th class="n"><span class="bi"><span>{bi('p.net').en} ({mark(invoice.currency)})</span><span lang="ar" dir="rtl">{bi('p.net').ar}</span></span></th>
					{:else}
						<th class="n"><span class="bi"><span>{bi('io.field.net_amount').en} ({mark(invoice.currency)})</span><span lang="ar" dir="rtl">{bi('io.field.net_amount').ar}</span></span></th>
						<th class="n"><span class="bi"><span>{bi('p.vat_rate').en} ({mark('AED')})</span><span lang="ar" dir="rtl">{bi('p.vat_rate').ar}</span></span></th>
						<th class="n"><span class="bi"><span>{bi('p.total_margin').en} ({mark('AED')})</span><span lang="ar" dir="rtl">{bi('p.total_margin').ar}</span></span></th>
					{/if}
				</tr>
			</thead>
			<tbody>
				{#each invoice.lines as l, i (i)}
					{@const lt = invoice.totals.lines[i]}
					<tr>
						<td>{i + 1}</td>
						<td class="desc">
							{l.description}
							{#if l.hs_code}<div class="muted small">HS {l.hs_code}</div>{/if}
							{#each l.attributes ?? [] as a, k (k)}<div class="muted small" dir="auto">{a.name}: {a.value}</div>{/each}
						</td>
						<td class="n">{nq.format(Number(l.quantity))} {en[`unit.${l.unit_code}` as keyof typeof en] ?? l.unit_code}</td>
						<td class="n">{printedPrice(l.unit_price)}</td>
						<td class="n">{l.discount_percent ? `${l.discount_percent}%` : '—'}</td>
						{#if margin}
							<td class="n">{rateLabel(l.tax_category)}</td>
							<td class="n">{amt(lt?.net)}</td>
						{:else}
							<td class="n">{amt(lt?.net)}</td>
							<td class="n">
								<div>{amt(lt?.tax_aed)}</div>
								<div class="muted small">{vatMeta(l.tax_category)}</div>
							</td>
							<td class="n">{amt(lineTotalAed(lt))}</td>
						{/if}
					</tr>
				{/each}
			</tbody>
		</table>
	</div>

	<section class="bottom">
		<div class="notes">
			{#each rcKeys as k (k)}
				{@const b = bi(k)}
				<p class="rc strong">{b.en}<br /><span lang="ar" dir="rtl">{b.ar}</span></p>
			{/each}
			{#if margin && !isQuote}
				{@const b = bi('p.margin')}
				<p class="rc strong">{b.en}<br /><span lang="ar" dir="rtl">{b.ar}</span></p>
			{/if}
			{#if principal}
				{@const b = bi('p.agent')}
				<p class="rc"><span>{b.en} <strong>{principal.legal_name || principal.name}</strong>{principal.trn ? `, TRN ${principal.trn}` : ''}</span><span lang="ar" dir="rtl">{b.ar} <strong>{principal.legal_name || principal.name}</strong></span></p>
			{/if}
			{#if deemed && !isQuote}
				{@const b = bi('p.deemed_note')}
				<p class="rc strong">{b.en}<br /><span lang="ar" dir="rtl">{b.ar}</span></p>
			{/if}
			{#if seller.bank?.iban && !selfBilled && !deemed}
				<div class="cap">{@render L('p.bank')}</div>
				<div>{seller.bank.bank_name ?? ''} {seller.bank.account_name ? `· ${seller.bank.account_name}` : ''}</div>
				<div class="mono">IBAN {seller.bank.iban}{seller.bank.swift ? ` · SWIFT ${seller.bank.swift}` : ''}</div>
			{/if}
			{#if invoice.notes}
				<div class="cap" style="margin-top: 10px">{@render L('p.notes')}</div>
				<div class="pre">{invoice.notes}</div>
			{/if}
			{#if invoice.terms}<div class="pre" style="margin-top: 6px">{invoice.terms}</div>{/if}
			{#if invoice.online_payment?.active && Number(invoice.totals.due) > 0}
				<div class="cap" style="margin-top: 10px">{@render L('p.pay_online')}</div>
				<div class="mono link">{invoice.online_payment.url}</div>
			{/if}
		</div>
		<dl class="sums">
			{#if margin}
				<dt class="grand">{@render L('p.total_margin')}</dt><dd class="grand">{mark(invoice.currency)} {amt(invoice.totals.tax_inclusive)}</dd>
			{:else}
				{#if invoice.adjustments?.length}
					<!-- Discounts and charges on the whole document, between the lines and the total before VAT. -->
					<dt>{@render L('p.lines_total')}</dt><dd>{amt(invoice.totals.line_total)}</dd>
					{#each invoice.adjustments as a, k (k)}
						<dt class="small">{@render L(a.charge ? 'p.doc_charge' : 'p.doc_discount')}{a.percent ? ` ${a.percent}%` : ''}{a.reason ? ` · ${a.reason}` : ''}</dt>
						<dd class="small">{a.charge ? '' : '−'}{amt(invoice.totals.adjustments?.[k]?.amount)}</dd>
					{/each}
				{/if}
				<dt>{@render L('p.subtotal')}</dt><dd>{amt(invoice.totals.tax_exclusive)}</dd>
				{#each invoice.totals.breakdown as b (b.category + b.rate)}
					<dt class="muted small"><bdi>{tc('tax', b.category)}</bdi>{b.category === 'AE' && b.rate ? ` ${b.rate}%` : ''} ({b.category}) · {amt(b.taxable)}</dt><dd class="muted small">{amt(categoryVat(b, invoice.totals.vat_rounding))}</dd>
				{/each}
				{#if invoice.totals.vat_rounding}<dt class="muted small">{@render L('p.vat_rounding')}</dt><dd class="muted small">{amt(invoice.totals.vat_rounding)}</dd>{/if}
				<dt>{@render L('p.vat')}</dt><dd>{amt(invoice.totals.tax_total)}</dd>
				<dt class="grand">{@render L('p.total')}</dt><dd class="grand">{mark(invoice.currency)} {amt(invoice.totals.tax_inclusive)}</dd>
			{/if}
			{#if foreign && margin}
				<dt>{@render L('p.total_aed')}</dt><dd>{mark('AED')} {amt(invoice.totals.tax_inclusive_aed)}</dd>
			{:else if foreign}
				<dt>{@render L('p.vat_aed')}</dt><dd>{mark('AED')} {amt(invoice.totals.tax_total_aed)}</dd>
				<dt>{@render L('p.total_aed')}</dt><dd>{mark('AED')} {amt(invoice.totals.tax_inclusive_aed)}</dd>
			{/if}
			{#if invoice.kind === 'invoice' && (Number(invoice.totals.paid) > 0 || writtenOff > 0n || held > 0n)}
				{#if Number(invoice.totals.paid) > 0}<dt>{@render L('p.paid')}</dt><dd>{amt(invoice.totals.paid)}</dd>{/if}
				{#if writtenOff > 0n}<dt>{@render L('p.written_off')}</dt><dd>{amt(fmtCents(writtenOff))}</dd>{/if}
				{#if held > 0n}<dt>{@render L('p.retention_held')}</dt><dd>−{amt(fmtCents(held))}</dd>{/if}
				<dt class="strong">{@render L('p.due')}</dt><dd class="strong">{amt(invoice.totals.due)}</dd>
			{/if}
		</dl>
	</section>

	<!-- A progress certificate of a sales order (docs/SALES-ORDERS.md "Progress billing"), as the PDF prints it. -->
	{#if invoice.certificate && invoice.kind === 'invoice'}
		{@const c = invoice.certificate}
		{@const pct = (x: string) => (Number(c.contract) ? ` (${Math.round((Number(x) * 10000) / Number(c.contract)) / 100}%)` : '')}
		<section class="words">
			<div class="cap">{@render L('p.certificate')} {c.number} · {c.order_number}</div>
			<dl class="cert small">
				<dt>{@render L('p.contract_value')}</dt><dd>{amt(c.contract)}</dd>
				<dt>{@render L('p.certified_to_date')}</dt><dd class="strong">{amt(c.to_date)}{pct(c.to_date)}</dd>
				<dt>{@render L('p.certified_before')}</dt><dd>{amt(c.previous)}{pct(c.previous)}</dd>
				<dt>{@render L('p.this_certificate')}</dt><dd class="strong">{amt(fmtCents(cents(c.to_date) - cents(c.previous)))}</dd>
			</dl>
		</section>
	{/if}

	<!-- The total in words, as the PDF prints it (docs/SALES.md "Amount in words"). -->
	{#if seller.amount_in_words && invoice.totals.words}
		<section class="words">
			<div class="cap">{@render L('p.in_words')}</div>
			<p class="strong">{invoice.totals.words.en}</p>
			<p class="strong ar" dir="rtl">{invoice.totals.words.ar}</p>
		</section>
	{/if}

	<footer class="foot">
		{#if seller.invoice_footer && !selfBilled}<p class="pre">{seller.invoice_footer}</p>{/if}
		{#if invoice.uuid}<p class="mono small muted">UUID {invoice.uuid}</p>{/if}
	</footer>
</article>

<style>
	.cert {
		display: grid;
		grid-template-columns: auto auto;
		justify-content: start;
		gap: 2px 24px;
		margin: 4px 0 0;
	}
	.cert dd {
		margin: 0;
		text-align: end;
	}
	.words {
		margin-top: 12px;
	}
	.words p {
		margin: 2px 0;
	}
	.words .ar {
		text-align: right;
	}
	.deliver {
		margin-top: 10px;
	}
	.link {
		overflow-wrap: anywhere;
	}
	.rc {
		margin: 0 0 10px;
	}
	.rc span {
		display: block;
	}
	.paper {
		position: relative;
		background: white;
		color: #18181b;
		border-radius: var(--radius-lg);
		padding: clamp(16px, 4vw, 40px);
		font-size: 12.5px;
		line-height: 1.45;
		overflow: hidden;
		font-family: var(--font), var(--font-ar);
	}
	.muted {
		color: #71717a;
	}
	.small {
		font-size: 11px;
	}
	.strong {
		font-weight: 650;
	}
	.mono {
		font-family: var(--mono);
	}
	.pre {
		white-space: pre-wrap;
	}
	.watermark {
		position: absolute;
		top: 38%;
		left: -10%;
		right: -10%;
		text-align: center;
		transform: rotate(-24deg);
		font-size: 64px;
		font-weight: 800;
		color: rgb(220 38 38 / 0.08);
		pointer-events: none;
		white-space: nowrap;
	}
	.head {
		display: flex;
		justify-content: space-between;
		gap: 24px;
		flex-wrap: wrap;
		padding-bottom: 16px;
		border-bottom: 2px solid var(--accent);
	}
	.seller {
		display: flex;
		gap: 14px;
		align-items: flex-start;
	}
	.logo {
		max-width: 96px;
		max-height: 72px;
		object-fit: contain;
	}
	.sname {
		font-size: 15px;
		font-weight: 700;
	}
	.title {
		text-align: right;
	}
	.title h1 {
		font-size: 20px;
		color: var(--accent);
		letter-spacing: 0.02em;
	}
	.title p {
		margin: 4px 0 0;
		font-size: 12px;
	}
	.meta {
		display: grid;
		grid-template-columns: 1fr 1fr;
		gap: 16px;
		margin: 18px 0;
	}
	@media (max-width: 560px) {
		.meta {
			grid-template-columns: 1fr;
		}
	}
	.box {
		border: 1px solid #e4e4e7;
		border-radius: 8px;
		padding: 10px 12px;
	}
	.cap {
		font-size: 10.5px;
		font-weight: 700;
		color: #52525b;
		margin-bottom: 4px;
	}
	.bi {
		display: inline-flex;
		gap: 6px;
		flex-wrap: wrap;
	}
	.bi > span[lang='ar'] {
		font-family: var(--font-ar);
	}
	.facts {
		display: grid;
		grid-template-columns: auto 1fr;
		gap: 4px 12px;
		margin: 0;
	}
	.facts dt {
		color: #52525b;
		font-size: 11px;
	}
	.facts dd {
		margin: 0;
		text-align: right;
	}
	.table-wrap {
		overflow-x: auto;
		max-width: 100%;
	}
	.lines {
		width: 100%;
		border-collapse: collapse;
	}
	.lines th {
		background: #f4f4f5;
		font-size: 10.5px;
		font-weight: 650;
		color: #3f3f46;
		text-align: left;
		padding: 6px 6px;
	}
	.lines th .bi {
		flex-direction: column;
		gap: 0;
	}
	.lines td {
		padding: 8px 6px;
		border-bottom: 1px solid #e4e4e7;
		vertical-align: top;
	}
	.n {
		text-align: right !important;
		white-space: nowrap;
		font-variant-numeric: tabular-nums;
	}
	.desc {
		width: 30%;
	}
	.bottom {
		display: grid;
		grid-template-columns: 1fr minmax(240px, 0.9fr);
		gap: 24px;
		margin-top: 16px;
	}
	@media (max-width: 560px) {
		.bottom {
			grid-template-columns: 1fr;
		}
		.lines th:nth-child(5),
		.lines td:nth-child(5) {
			display: none;
		}
	}
	.sums {
		display: grid;
		grid-template-columns: 1fr auto;
		gap: 4px 12px;
		margin: 0;
	}
	.sums dd {
		margin: 0;
		text-align: right;
		font-variant-numeric: tabular-nums;
	}
	.grand .bi {
		flex-direction: column;
		gap: 0;
	}
	.grand {
		font-size: 14px;
		font-weight: 750;
		border-top: 1px solid #18181b;
		padding-top: 6px;
	}
	.foot {
		margin-top: 24px;
		padding-top: 10px;
		border-top: 1px solid #e4e4e7;
		text-align: center;
		color: #52525b;
	}
	@media print {
		@page {
			size: A4;
			margin: 14mm;
		}
		.paper {
			border: 0;
			border-radius: 0;
			padding: 0;
			font-size: 11px;
			overflow: visible;
			-webkit-print-color-adjust: exact;
			print-color-adjust: exact;
		}
		.table-wrap {
			overflow: visible;
		}
		.lines {
			table-layout: fixed;
			width: 100%;
			font-size: 10px;
		}
		.lines th,
		.lines td {
			padding: 5px 3px;
		}
		.lines .n {
			white-space: normal;
			overflow-wrap: anywhere;
		}
		.lines .desc {
			width: 24%;
		}
		.lines th:first-child,
		.lines td:first-child {
			width: 4%;
		}
		.lines tr {
			break-inside: avoid;
		}
	}
</style>
