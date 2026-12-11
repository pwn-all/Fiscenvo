<script lang="ts">
	// One total per group of a custom report, as columns or a line (same marks, colours and tooltip as the
	// dashboard chart). Groups run in reading order, so right to left in Arabic; a hidden table carries the values.
	import { i18n, intlLocale, t } from '#lib/i18n/index.svelte.ts';
	import { niceTicks } from '#lib/chart.ts';

	type Point = { label: string; value: number; text: string };
	let { points, kind, label }: { points: Point[]; kind: 'bar' | 'line'; label: string } = $props();

	let width = $state(600);
	const H = 220;
	const TOP = 12;
	const BOTTOM = 28;
	const AXIS = 48;
	const rtl = $derived(i18n.locale === 'ar');
	const values = $derived(points.map((p) => p.value));
	const ticks = $derived(niceTicks(Math.min(0, ...values), Math.max(0, ...values)));
	const lo = $derived(ticks[0]!);
	const top = $derived(ticks[ticks.length - 1]!);
	const plotW = $derived(Math.max(width - AXIS, 10));
	const band = $derived(plotW / Math.max(points.length, 1));
	const bar = $derived(Math.max(4, Math.min(32, band * 0.6)));
	const y = (v: number) => TOP + (H - TOP - BOTTOM) * ((top - v) / (top - lo || 1));
	const bandX = (i: number) => (rtl ? width - AXIS - (i + 1) * band : AXIS + i * band);
	const mid = (i: number) => bandX(i) + band / 2;
	// Labels only where they fit: every n-th one on narrow bands.
	const every = $derived(Math.max(1, Math.ceil(64 / band)));
	const short = (s: string) => (s.length > 12 ? `${s.slice(0, 11)}…` : s);
	let hover = $state<number | null>(null);

	const tick = (v: number) =>
		new Intl.NumberFormat(intlLocale(), Math.abs(v) >= 10_000 ? { notation: 'compact', maximumFractionDigits: 1 } : {}).format(v);

	function column(i: number) {
		const x = mid(i) - bar / 2;
		const y0 = y(0);
		const end = y(values[i]!);
		const h = Math.abs(y0 - end);
		if (h === 0) return '';
		const r = Math.min(4, h, bar / 2) * Math.sign(y0 - end);
		return `M${x},${y0}V${end + r}Q${x},${end} ${x + Math.abs(r)},${end}H${x + bar - Math.abs(r)}Q${x + bar},${end} ${x + bar},${end + r}V${y0}Z`;
	}
	const line = $derived(points.map((_, i) => `${i ? 'L' : 'M'}${mid(i)},${y(values[i]!)}`).join(''));
</script>

{#if !points.length}
	<p class="empty small">{t('chart.empty')}</p>
{:else}
	<div class="wrap" bind:clientWidth={width}>
		<svg viewBox="0 0 {width} {H}" {width} height={H} role="img" aria-label={label}>
			{#each ticks as v (v)}
				<line x1={rtl ? 0 : AXIS} x2={rtl ? width - AXIS : width} y1={y(v)} y2={y(v)} class="grid" class:base={v === 0} />
				<text x={rtl ? width - 4 : 0} y={y(v) + 4} text-anchor={rtl ? 'end' : 'start'} class="tick">{tick(v)}</text>
			{/each}
			{#if kind === 'line'}
				<path d={line} class="line" />
			{/if}
			{#each points as p, i (i)}
				{#if kind === 'bar'}
					<path d={column(i)} class="col" class:dim={hover !== null && hover !== i} class:neg={values[i]! < 0} style="--i: {i}" />
				{:else}
					<circle cx={mid(i)} cy={y(values[i]!)} r={hover === i ? 5 : 3.5} class="dot" />
				{/if}
				{#if i % every === 0}
					<text x={mid(i)} y={H - 8} text-anchor="middle" class="tick" class:on={hover === i}>{short(p.label)}</text>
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
					aria-label="{p.label}: {p.text}"
					onpointerenter={() => (hover = i)}
					onpointerleave={() => (hover = null)}
					onfocus={() => (hover = i)}
					onblur={() => (hover = null)}
				/>
			{/each}
		</svg>
		{#if hover !== null}
			{@const p = points[hover]!}
			<div class="tip" style="inset-inline-start: {Math.min(Math.max(rtl ? width - mid(hover) : mid(hover), 80), width - 80)}px">
				<div class="small muted">{p.label}</div>
				<strong>{p.text}</strong>
			</div>
		{/if}
	</div>
	<table class="sr-only">
		<caption>{label}</caption>
		<tbody>
			{#each points as p, i (i)}<tr><th>{p.label}</th><td>{p.text}</td></tr>{/each}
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
	.grid.base {
		stroke: var(--muted);
	}
	.tick {
		font-size: 11px;
		fill: var(--muted);
		font-variant-numeric: tabular-nums;
	}
	.tick.on {
		fill: var(--text);
	}
	.col {
		fill: var(--series-revenue);
		transform-box: fill-box;
		transform-origin: bottom;
		animation: grow 0.8s var(--ease) both;
		animation-delay: calc(var(--i) * 30ms);
		transition: opacity 0.2s var(--ease);
	}
	.col.neg {
		transform-origin: top;
	}
	.col.dim {
		opacity: 0.35;
	}
	.line {
		fill: none;
		stroke: var(--series-revenue);
		stroke-width: 2;
		stroke-linejoin: round;
	}
	.dot {
		fill: var(--series-revenue);
		transition: r 0.15s var(--ease);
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
	@media (prefers-reduced-motion: reduce) {
		.col {
			animation: none;
		}
	}
	.tip {
		position: absolute;
		top: -8px;
		transform: translate(-50%, -100%);
		min-width: 140px;
		padding: 10px 14px;
		border-radius: 16px;
		background: var(--surface-3);
		box-shadow: 0 16px 32px -16px rgb(0 0 0 / 0.6);
		pointer-events: none;
		z-index: 2;
	}
	:global([dir='rtl']) .tip {
		transform: translate(50%, -100%);
	}
	.empty {
		padding: var(--s4);
		text-align: center;
		color: var(--muted);
	}
</style>
