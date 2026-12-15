<script lang="ts">
	// A money figure in the brand style: small currency code, the whole part, dimmed decimals.
	// `animate` counts up from zero on first show (skipped when the user prefers reduced motion).
	import { Tween, prefersReducedMotion } from 'svelte/motion';
	import { cubicOut } from 'svelte/easing';
	import { intlLocale } from '#lib/i18n/index.svelte.ts';

	let {
		value,
		currency = 'AED',
		animate = false,
		signed = false
	}: { value: string | number | null | undefined; currency?: string; animate?: boolean; signed?: boolean } = $props();

	const target = $derived(Number(value ?? 0));
	const tween = new Tween(0, { duration: 1000, easing: cubicOut });
	$effect(() => {
		tween.set(target, { duration: animate && !prefersReducedMotion.current ? 1000 : 0 });
	});

	function parts(n: number) {
		let fmt: Intl.NumberFormat;
		try {
			fmt = new Intl.NumberFormat(intlLocale(), { style: 'currency', currency, minimumFractionDigits: 2, maximumFractionDigits: 2, signDisplay: signed ? 'exceptZero' : 'auto' });
		} catch {
			fmt = new Intl.NumberFormat(intlLocale(), { minimumFractionDigits: 2, maximumFractionDigits: 2 });
		}
		let cur = '';
		let whole = '';
		let frac = '';
		let afterDecimal = false;
		for (const p of fmt.formatToParts(n)) {
			if (p.type === 'currency') cur = p.value;
			else if (p.type === 'literal' && !afterDecimal) continue;
			else if (p.type === 'decimal' || p.type === 'fraction') {
				afterDecimal = true;
				frac += p.value;
			} else if (!afterDecimal) whole += p.value;
		}
		return { cur, whole, frac, text: fmt.format(n) };
	}

	const shown = $derived(parts(animate ? tween.current : target));
	const final = $derived(parts(target).text);
</script>

<span class="amount"><span class="sr-only">{final}</span><span aria-hidden="true"
		>{#if shown.cur}<span class="cur">{shown.cur}</span>{/if}<span dir="ltr"><span class="whole">{shown.whole}</span><span class="frac">{shown.frac}</span></span></span
	></span>

<style>
	.amount {
		white-space: nowrap;
		letter-spacing: -0.03em;
	}
	.cur {
		font-size: 0.42em;
		font-weight: 500;
		letter-spacing: 0.02em;
		opacity: 0.6;
		margin-inline-end: 0.3em;
		vertical-align: 0.55em;
	}
	.frac {
		font-size: 0.62em;
		opacity: 0.5;
	}
</style>
