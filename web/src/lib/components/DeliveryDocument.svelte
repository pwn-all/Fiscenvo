<script lang="ts">
	// Bilingual (EN + AR) delivery note for print and the customer's link: goods and quantities, no prices. Not a
	// tax invoice: the tax invoice follows within 14 days of the delivery (Decree-Law Art. 67(1)).
	import { bi, type Key } from '#lib/i18n/index.svelte.ts';
	import type { Address, CompanyProfile } from '#lib/types.ts';
	import type { Delivery } from '#lib/orders.ts';
	import { en } from '#lib/i18n/en.ts';

	let {
		note,
		seller,
		logo = null,
		location = null,
		proofUrl = null,
		names = {},
		fields = []
	}: {
		note: Delivery;
		seller: CompanyProfile;
		logo?: string | null;
		location?: string | null;
		proofUrl?: string | null;
		/** Item names by id: a kit's components. */
		names?: Record<string, string>;
		/** Custom fields marked "print", with the document facts. */
		fields?: { name: string; name_ar?: string | null; value: string }[];
	} = $props();

	const nq = new Intl.NumberFormat('en-AE', { maximumFractionDigits: 4 });
	const day = (v?: string | null) => (v ? v.slice(0, 10).split('-').reverse().join('/') : '');
	const addr = (a?: Address) =>
		a ? [a.building, a.street, a.additional, a.city, a.region, a.po_box ? `P.O. Box ${a.po_box}` : '', a.country !== 'AE' ? a.country : ''].filter(Boolean).join(', ') : '';
	const title = bi('p.delivery_note');
	const statement = bi('p.not_tax_invoice');
	const buyer = $derived(note.customer);
	const lotText = (l: Delivery['lines'][number]) =>
		(l.lots ?? []).filter((x) => x.lot).map((x) => (Number(x.quantity) === 1 ? x.lot : `${x.lot} × ${nq.format(Number(x.quantity))}`)).join(', ');
	const binText = (l: Delivery['lines'][number]) => [...new Set((l.lots ?? []).map((x) => x.bin).filter(Boolean))].join(', ');
</script>

{#snippet L(key: Key)}
	{@const b = bi(key)}
	<span class="bi"><span>{b.en}</span><span lang="ar" dir="rtl">{b.ar}</span></span>
{/snippet}

<article class="paper" dir="ltr" lang="en" style="--accent: {seller.brand_color || '#0e7c66'}">
	{#if note.status === 'draft'}<div class="watermark" aria-hidden="true">{bi('p.draft').en} · {bi('p.draft').ar}</div>{/if}
	<header class="head">
		<div class="seller">
			{#if logo}<img src={logo} alt="" class="logo" />{/if}
			<div>
				<div class="sname">{seller.legal_name}</div>
				{#if seller.legal_name_ar}<div class="sname" lang="ar" dir="rtl">{seller.legal_name_ar}</div>{/if}
				<div class="muted">{addr(seller.address)}</div>
				{#if seller.trn}<div>{@render L('p.trn')}: <strong class="mono">{seller.trn}</strong></div>{/if}
				{#if seller.phone || seller.email}<div class="muted">{[seller.phone, seller.email].filter(Boolean).join(' · ')}</div>{/if}
			</div>
		</div>
		<div class="title">
			<h1>{title.en}</h1>
			<h1 lang="ar" dir="rtl">{title.ar}</h1>
		</div>
	</header>

	<section class="meta">
		<div class="box">
			<div class="cap">{@render L('p.deliver_to')}</div>
			{#if buyer}
				<div class="strong">{buyer.legal_name || buyer.name}</div>
				{#if buyer.legal_name_ar}<div lang="ar" dir="rtl">{buyer.legal_name_ar}</div>{/if}
				<div class="muted">{addr(buyer.address)}</div>
				{#if buyer.trn}<div>{@render L('p.trn')}: <strong class="mono">{buyer.trn}</strong></div>{/if}
			{/if}
		</div>
		<dl class="box facts">
			<dt>{@render L('p.number')}</dt><dd class="mono strong">{note.number}</dd>
			<dt>{@render L('p.delivery_date')}</dt><dd>{day(note.date)}</dd>
			{#if note.order_number}<dt>{@render L('p.sales_order')}</dt><dd class="mono">{note.order_number}</dd>{/if}
			{#if note.purchase_order}<dt>{@render L('p.po')}</dt><dd class="mono">{note.purchase_order}</dd>{/if}
			{#if location}<dt>{@render L('p.ships_from')}</dt><dd>{location}</dd>{/if}
			{#each fields as f (f.name)}
				<dt><span class="bi"><span>{f.name}</span>{#if f.name_ar}<span lang="ar" dir="rtl">{f.name_ar}</span>{/if}</span></dt><dd dir="auto">{f.value}</dd>
			{/each}
		</dl>
	</section>

	<table class="lines">
		<thead>
			<tr>
				<th>#</th>
				<th class="desc">{@render L('p.description')}</th>
				<th class="n">{@render L('p.qty')}</th>
			</tr>
		</thead>
		<tbody>
			{#each note.lines as l, i (i)}
				<tr>
					<td>{i + 1}</td>
					<td class="desc">
						{l.description}
						{#if lotText(l)}<div class="sub">{bi('p.lots').en} · <bdi lang="ar">{bi('p.lots').ar}</bdi>: <span class="mono">{lotText(l)}</span></div>{/if}
						{#if binText(l)}<div class="sub">{bi('p.bin').en} · <bdi lang="ar">{bi('p.bin').ar}</bdi>: <span class="mono">{binText(l)}</span></div>{/if}
						{#if l.components?.length}
							<div class="sub">{bi('p.kit').en} · <bdi lang="ar">{bi('p.kit').ar}</bdi>: {l.components.map((c) => `${nq.format(Number(c.quantity))} × ${names[c.item_id] ?? '…'}`).join(', ')}</div>
						{/if}
					</td>
					<td class="n">{nq.format(Number(l.quantity))} {en[`unit.${l.unit_code}` as keyof typeof en] ?? l.unit_code}</td>
				</tr>
			{/each}
		</tbody>
	</table>

	<section class="bottom">
		<div class="notes">
			<p class="strong statement">{statement.en}<span lang="ar" dir="rtl">{statement.ar}</span></p>
			{#if note.notes}
				<div class="cap notes-cap">{@render L('p.notes')}</div>
				<div class="pre">{note.notes}</div>
			{/if}
		</div>
		<div class="box sign">
			<div class="cap">{@render L('p.received_by')}</div>
			{#if note.proof}
				<div class="strong">{note.proof.received_by}</div>
				<div class="muted">{day(note.proof.received_at)}</div>
				{#if proofUrl}<img src={proofUrl} alt={bi('p.signature').en} class="proof" />{/if}
			{:else}
				<div class="line"></div>
				<div class="cap">{@render L('p.signature')}</div>
				<div class="line"></div>
			{/if}
		</div>
	</section>
</article>

<style>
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
	.meta {
		display: grid;
		grid-template-columns: 1fr 1fr;
		gap: 16px;
		margin: 18px 0;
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
		padding: 6px 8px;
	}
	.lines th .bi {
		flex-direction: column;
		gap: 0;
	}
	.sub {
		font-size: 0.8em;
		color: #555;
		margin-block-start: 2px;
	}
	.lines td {
		padding: 8px;
		border-bottom: 1px solid #e4e4e7;
		vertical-align: top;
	}
	.n {
		text-align: right !important;
		white-space: nowrap;
		font-variant-numeric: tabular-nums;
	}
	.desc {
		width: 70%;
	}
	.bottom {
		display: grid;
		grid-template-columns: 1fr minmax(220px, 0.8fr);
		gap: 24px;
		margin-top: 16px;
	}
	.statement {
		margin: 0 0 12px;
	}
	.statement span {
		display: block;
	}
	.notes-cap {
		margin-top: 10px;
	}
	.line {
		border-bottom: 1px solid #a1a1aa;
		height: 28px;
		margin-bottom: 8px;
	}
	.proof {
		display: block;
		max-width: 100%;
		max-height: 120px;
		margin-top: 8px;
		object-fit: contain;
	}
	@media (max-width: 560px) {
		.meta,
		.bottom {
			grid-template-columns: 1fr;
		}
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
			-webkit-print-color-adjust: exact;
			print-color-adjust: exact;
		}
	}
</style>
