<script lang="ts">
	// A document's exchange rate (AED per unit), filled in for its date from the rates service
	// (docs/FX-RATES.md): the Central Bank of the UAE's on tax documents (`vat`), the company's provider
	// elsewhere. It fills an empty field, or one still holding what it filled; a typed rate is kept, and on a
	// tax document a rate other than the Central Bank's shows why it matters (Decree-Law 8/2017 Art. 69).
	import { untrack } from 'svelte';
	import { get } from '#lib/api.ts';
	import { date as fmtDate } from '#lib/format.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { errorText } from '#lib/state.svelte.ts';
	import { isDate } from '#lib/validators.ts';
	import Field from './Field.svelte';

	type Quote = { provider: string; short: string; rate: string; rate_date: string; date: string; vat: boolean };

	let {
		cid,
		id,
		label,
		currency,
		date,
		value = $bindable(),
		vat = true,
		error,
		disabled = false
	}: {
		cid: string;
		id: string;
		label: string;
		currency: string;
		/** The document's date (of supply); today when empty. */
		date?: string | null;
		value: string | null | undefined;
		vat?: boolean;
		error?: string | null;
		disabled?: boolean;
	} = $props();

	let quote = $state<Quote | null>(null);
	let problem = $state('');
	let loading = $state(false);
	// What this field filled in last: cleared and replaced when the date or currency changes, unlike a typed rate.
	let filled = '';

	$effect(() => {
		const cur = currency;
		const day = date && isDate(date) ? date : '';
		quote = null;
		problem = '';
		loading = false;
		// The rate filled for the previous currency or date is not this one's, even while (or if) the new one fails.
		if (filled && untrack(() => String(value ?? '').trim()) === filled) value = filled = '';
		if (!/^[A-Z]{3}$/.test(cur) || cur === 'AED' || disabled) return;
		let stale = false;
		loading = true;
		const q = new URLSearchParams({ currency: cur, purpose: vat ? 'vat' : 'books', ...(day ? { date: day } : {}) });
		get<Quote>(`/api/companies/${cid}/fx?${q}`)
			.then((r) => {
				if (stale) return;
				quote = r;
				const now = untrack(() => String(value ?? '').trim());
				// A saved rate equal to the quote counts as filled too, so it goes with its currency or date.
				if (!now || now === filled || Number(now) === Number(r.rate)) value = filled = r.rate;
			})
			.catch((e) => {
				if (!stale) problem = errorText(e);
			})
			.finally(() => {
				if (!stale) loading = false;
			});
		return () => {
			stale = true;
		};
	});

	const typed = $derived(String(value ?? '').trim());
	const differs = $derived(!!quote && !!typed && Number(typed) !== Number(quote.rate));
	// Each part isolated (FSI…PDI), so a Latin name and dates keep their order in Arabic.
	const [fsi, pdi] = [String.fromCharCode(0x2068), String.fromCharCode(0x2069)];
	const iso = (s: string) => fsi + s + pdi;
	const source = $derived(
		quote
			? quote.rate_date === quote.date
				? t('fx.from', { source: iso(quote.short), date: iso(fmtDate(quote.rate_date)) })
				: t('fx.from_earlier', { source: iso(quote.short), date: iso(fmtDate(quote.rate_date)), asked: iso(fmtDate(quote.date)) })
			: ''
	);
</script>

<div class="fx stack tight">
	<!-- Saved while the rate of a new date was on its way: once it is here, nothing is missing. -->
	<Field {id} {label} bind:value inputmode="decimal" dir="ltr" error={error === 'required' && typed ? null : error} {disabled} hint={loading ? t('fx.fetching') : quote && !differs ? source : problem || undefined} />
	{#if differs && quote}
		<p class="small row note">
			<span class="muted">{source}</span>
			<button type="button" class="btn ghost sm" onclick={() => (value = filled = quote!.rate)}>{t('fx.use', { rate: quote.rate })}</button>
		</p>
		{#if vat}<p class="small warn" role="note">{t('fx.vat_note')}</p>{/if}
	{/if}
</div>

<style>
	.note {
		gap: 6px;
		flex-wrap: wrap;
		align-items: center;
		margin: 0;
	}
	.warn {
		margin: 0;
		color: var(--warn);
	}
</style>
