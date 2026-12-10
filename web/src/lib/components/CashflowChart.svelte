<script lang="ts">
	// Revenue vs expenses per month (both net of VAT, AED): grouped columns on one axis.
	// Marks ≤24px with 4px rounded tops and a 2px gap; per-group hover/focus tooltip; table view.
	import { i18n, t } from '#lib/i18n/index.svelte.ts';
	import { money, monthLabel } from '#lib/format.ts';

	type Month = { month: string; revenue: string; expenses: string };
	let { data }: { data: Month[] } = $props();

	let width = $state(600);
	const H = 240;
	const TOP = 12;
	const BOTTOM = 28;
	const AXIS = 48;
	const rtl = $derived(i18n.locale === 'ar');
	const rev = $derived(data.map((d) => Number(d.revenue)));
	const exp = $derived(data.map((d) => Number(d.expenses)));
	const ticks = $derived(niceTicks(Math.max(0, ...rev, ...exp)));
	const top = $derived(ticks[ticks.length - 1] || 1);
	const plotW = $derived(Math.max(width - AXIS, 10));
	const band = $derived(plotW / Math.max(data.length, 1));
	const bar = $derived(Math.max(4, Math.min(24, (band * 0.62 - 2) / 2)));
	const y = (v: number) => TOP + (H - TOP - BOTTOM) * (1 - Math.max(0, v) / top);
	// Time reads with the text: newest month on the right in LTR, on the left in RTL; the axis sits at the start.
	const bandX = (i: number) => (rtl ? width - AXIS - (i + 1) * band : AXIS + i * band);
	const showLabel = (i: number) => band >= 44 || (data.length - 1 - i) % 2 === 0;
	let hover = $state<number | null>(null);

	function niceTicks(max: number): number[] {
		if (max <= 0) return [0];
		const raw = max / 4;
		const mag = 10 ** Math.floor(Math.log10(raw));
		const step = ([1, 2, 2.5, 5, 10].find((m) => m * mag >= raw) ?? 10) * mag;
		return Array.from({ length: Math.ceil(max / step) + 1 }, (_, i) => i * step);
	}
	const tick = (v: number) =>
		v >= 10_000 ? new Intl.NumberFormat(undefined, { notation: 'compact', maximumFractionDigits: 1 }).format(v) : new Intl.NumberFormat().format(v);

	/** Column with a 4px rounded data end, square at the baseline. */
	function column(x: number, v: number) {
		const y0 = H - BOTTOM;
		const h = Math.max(0, y0 - y(v));
		if (h <= 0) return '';
		const r = Math.min(4, h, bar / 2);
		return `M${x},${y0}V${y0 - h + r}Q${x},${y0 - h} ${x + r},${y0 - h}H${x + bar - r}Q${x + bar},${y0 - h} ${x + bar},${y0 - h + r}V${y0}Z`;
	}
	const pair = (i: number) => {
		const mid = bandX(i) + band / 2;
		// Revenue first in reading order.
		return rtl ? { r: mid + 1, e: mid - 1 - bar } : { r: mid - 1 - bar, e: mid + 1 };
	};
	const hasData = $derived(rev.some((v) => v !== 0) || exp.some((v) => v !== 0));
</script>

<div class="legend small" aria-hidden="true">
	<span><i style="background: var(--series-revenue)"></i>{t('dash.revenue')}</span>
	<span><i style="background: var(--series-expenses)"></i>{t('dash.expenses')}</span>
</div>

{#if !hasData}
	<p class="empty small">{t('chart.empty')}</p>
{:else}
	<div class="wrap" bind:clientWidth={width}>
		<svg viewBox="0 0 {width} {H}" width={width} height={H} role="img" aria-label={t('dash.cashflow_label')}>
			{#each ticks as v (v)}
				<line x1={rtl ? 0 : AXIS} x2={rtl ? width - AXIS : width} y1={y(v)} y2={y(v)} class="grid" />
				<text x={rtl ? width - 4 : 0} y={y(v) + 4} text-anchor={rtl ? 'end' : 'start'} class="tick">{tick(v)}</text>
			{/each}
			{#each data as d, i (d.month)}
				{@const p = pair(i)}
				<g class="group" class:dim={hover !== null && hover !== i} style="--i: {i}">
					<path d={column(p.r, rev[i]!)} fill="var(--series-revenue)" />
					<path d={column(p.e, exp[i]!)} fill="var(--series-expenses)" />
				</g>
				{#if showLabel(i)}
					<text x={bandX(i) + band / 2} y={H - 8} text-anchor="middle" class="tick" class:on={hover === i}>{monthLabel(d.month)}</text>
				{/if}
				<!-- svelte-ignore a11y_no_noninteractive_tabindex (focus shows the same tooltip as hover; values are also in the table) -->
				<rect
					x={bandX(i)}
					y={TOP}
					width={band}
					height={H - TOP - BOTTOM + 4}
					fill="transparent"
					tabindex="0"
					role="img"
					aria-label="{monthLabel(d.month)}: {t('dash.revenue')} {money(d.revenue)}, {t('dash.expenses')} {money(d.expenses)}"
					onpointerenter={() => (hover = i)}
					onpointerleave={() => (hover = null)}
					onfocus={() => (hover = i)}
					onblur={() => (hover = null)}
				/>
			{/each}
		</svg>
		{#if hover !== null}
			{@const d = data[hover]!}
			<div class="tip" style="inset-inline-start: {Math.min(Math.max((rtl ? width - bandX(hover) - band : bandX(hover)) + band / 2, 90), width - 90)}px">
				<div class="small muted">{monthLabel(d.month)}</div>
				<div class="tip-row"><i style="background: var(--series-revenue)"></i><strong>{money(d.revenue)}</strong><span class="muted">{t('dash.revenue')}</span></div>
				<div class="tip-row"><i style="background: var(--series-expenses)"></i><strong>{money(d.expenses)}</strong><span class="muted">{t('dash.expenses')}</span></div>
			</div>
		{/if}
	</div>
	<table class="sr-only">
		<caption>{t('dash.cashflow')}</caption>
		<thead><tr><th>{t('dash.month')}</th><th>{t('dash.revenue')}</th><th>{t('dash.expenses')}</th></tr></thead>
		<tbody>
			{#each data as d (d.month)}<tr><th>{monthLabel(d.month)}</th><td>{money(d.revenue)}</td><td>{money(d.expenses)}</td></tr>{/each}
		</tbody>
	</table>
{/if}

<style>
	.wrap {
		position: relative;
		width: 100%;
	}
	svg {
		display: block;
		overflow: visible;
	}
	.grid {
		stroke: var(--border);
		stroke-width: 1;
	}
	.tick {
		font-size: 11px;
		fill: var(--muted);
		font-variant-numeric: tabular-nums;
	}
	.tick.on {
		fill: var(--text);
	}
	.group path {
		transform-box: fill-box;
		transform-origin: bottom;
		animation: grow 0.8s var(--ease) both;
		animation-delay: calc(var(--i) * 45ms);
		transition: opacity 0.2s var(--ease);
	}
	.group.dim path {
		opacity: 0.35;
	}
	rect:focus {
		outline: none;
	}
	rect:focus-visible {
		outline: 2px solid var(--accent);
		outline-offset: -2px;
	}
	@keyframes grow {
		from {
			transform: scaleY(0);
		}
	}
	.legend {
		display: flex;
		gap: 16px;
		color: var(--muted);
	}
	.legend span,
	.tip-row {
		display: inline-flex;
		align-items: center;
		gap: 8px;
	}
	.legend i {
		width: 10px;
		height: 10px;
		border-radius: 3px;
	}
	.tip {
		position: absolute;
		top: -8px;
		transform: translate(-50%, -100%);
		min-width: 170px;
		padding: 10px 14px;
		border-radius: 16px;
		background: var(--surface-3);
		box-shadow: 0 16px 32px -16px rgb(0 0 0 / 0.6);
		pointer-events: none;
		z-index: 2;
		animation: fade 0.15s var(--ease);
	}
	:global([dir='rtl']) .tip {
		transform: translate(50%, -100%);
	}
	.tip-row i {
		width: 12px;
		height: 2px;
		border-radius: 1px;
	}
	.tip-row strong {
		font-weight: 600;
	}
	.empty {
		padding: var(--s4);
		text-align: center;
	}
</style>
