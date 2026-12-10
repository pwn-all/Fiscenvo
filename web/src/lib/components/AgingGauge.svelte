<script lang="ts">
	// Outstanding receivables split by days past due, as a half-ring with a legend of amounts.
	// Ordinal colours (not due = blue; overdue = one hue, darker the later), validated per theme.
	import { t } from '#lib/i18n/index.svelte.ts';
	import { money } from '#lib/format.ts';
	import Amount from './Amount.svelte';

	type Aging = { current: string; days_1_30: string; days_31_60: string; days_61_plus: string };
	let { aging }: { aging: Aging } = $props();

	const R = 100;
	const W = 18;
	const CX = 120;
	const CY = 116;
	const GAP = 2.2; // degrees of surface between segments
	const buckets = $derived([
		{ key: 'current', label: t('aging.current'), value: Number(aging.current), color: 'var(--age-0)' },
		{ key: '1_30', label: t('aging.d1_30'), value: Number(aging.days_1_30), color: 'var(--age-1)' },
		{ key: '31_60', label: t('aging.d31_60'), value: Number(aging.days_31_60), color: 'var(--age-2)' },
		{ key: '61', label: t('aging.d61'), value: Number(aging.days_61_plus), color: 'var(--age-3)' }
	]);
	const total = $derived(buckets.reduce((s, b) => s + Math.max(0, b.value), 0));

	const point = (deg: number) => {
		const a = (deg * Math.PI) / 180;
		return `${(CX - R * Math.cos(a)).toFixed(2)},${(CY - R * Math.sin(a)).toFixed(2)}`;
	};
	const arc = (from: number, to: number) => `M${point(from)}A${R},${R} 0 0 1 ${point(to)}`;

	const segments = $derived.by(() => {
		const shown = buckets.filter((b) => b.value > 0);
		const usable = 180 - GAP * Math.max(shown.length - 1, 0);
		let at = 0;
		return shown.map((b) => {
			const sweep = (usable * b.value) / total;
			const seg = { ...b, d: arc(at, at + sweep) };
			at += sweep + GAP;
			return seg;
		});
	});
	const pct = (v: number) => (total > 0 ? Math.round((Math.max(0, v) / total) * 100) : 0);
</script>

<div class="gauge">
	<svg viewBox="0 0 240 128" role="img" aria-label={t('aging.label', { amount: money(String(total)) })}>
		{#if !segments.length}<path d={arc(0, 180)} class="track" />{/if}
		{#each segments as s, i (s.key)}
			<path d={s.d} stroke={s.color} class="seg" pathLength="100" style="--i: {i}"><title>{s.label}: {money(String(s.value))}</title></path>
		{/each}
	</svg>
	<div class="center">
		<span class="value"><Amount value={total} animate /></span>
	</div>
</div>
<ul class="legend">
	{#each buckets as b (b.key)}
		<li>
			<i style="background: {b.color}"></i>
			<span class="grow">{b.label}</span>
			<span class="muted">{money(String(b.value))}</span>
			<span class="pct">{pct(b.value)}%</span>
		</li>
	{/each}
</ul>

<style>
	.gauge {
		position: relative;
		max-width: 300px;
		margin-inline: auto;
	}
	svg {
		display: block;
		width: 100%;
		overflow: visible;
	}
	.track {
		fill: none;
		stroke: var(--surface-2);
		stroke-width: 18;
		stroke-linecap: round;
	}
	.seg {
		fill: none;
		stroke-width: 18;
		stroke-linecap: butt;
		stroke-dasharray: 100;
		animation: draw 0.9s var(--ease) both;
		animation-delay: calc(0.15s + var(--i) * 0.18s);
	}
	@keyframes draw {
		from {
			stroke-dashoffset: 100;
		}
		to {
			stroke-dashoffset: 0;
		}
	}
	.center {
		position: absolute;
		inset-inline: 0;
		bottom: 4px;
		text-align: center;
	}
	.value {
		font-size: clamp(1.5rem, 1rem + 1.4vw, 2.1rem);
	}
	.legend {
		list-style: none;
		margin: var(--s2) 0 0;
		padding: 0;
		display: grid;
		gap: 8px;
		font-size: 0.88rem;
	}
	.legend li {
		display: flex;
		align-items: center;
		gap: 10px;
	}
	.legend i {
		width: 10px;
		height: 10px;
		border-radius: 50%;
		flex: none;
	}
	.pct {
		min-width: 3ch;
		text-align: end;
		font-variant-numeric: tabular-nums;
	}
</style>
