<script lang="ts">
	// Exchange revaluation (docs/FX-RATES.md "Revaluation"): at a period end the open foreign-currency invoices, bills
	// and account balances are restated at the closing rate (7310), reversed the next day. Accountants run and undo runs;
	// a rate left empty is the Central Bank of the UAE's for that day. The server checks closed periods.
	import { untrack } from 'svelte';
	import { del, get, post } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { canWrite, errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { date, money, today } from '#lib/format.ts';
	import { CURRENCIES } from '#lib/types.ts';
	import { decimalInput } from '#lib/calc.ts';
	import Field from '#lib/components/Field.svelte';
	import Icon from '#lib/components/Icon.svelte';

	type Run = { id: string; date: string; rates: Record<string, string>; effect: Record<string, string> };
	let { cid }: { cid: string } = $props();
	let runs = $state<Run[] | null>(null);
	// The last day of the previous month: where a month-end revaluation usually goes.
	const monthEnd = () => {
		const d = new Date(`${today().slice(0, 7)}-01T00:00:00Z`);
		d.setUTCDate(0);
		return d.toISOString().slice(0, 10);
	};
	let day = $state(monthEnd());
	let rates = $state<{ currency: string; rate: string }[]>([]);
	let errors = $state<Record<string, string>>({});
	let busy = $state(false);

	async function load(id: string) {
		try {
			runs = await get<Run[]>(`/api/companies/${id}/ledger/fx-revaluations`);
		} catch (e) {
			runs = [];
			toastError(e);
		}
	}
	$effect(() => {
		const id = cid;
		untrack(() => load(id));
	});

	async function run(e: SubmitEvent) {
		e.preventDefault();
		errors = Object.fromEntries(rates.filter((r) => !r.rate.trim()).map((r) => [`rates.${r.currency}`, 'required']));
		if (Object.keys(errors).length) return;
		busy = true;
		try {
			const given = Object.fromEntries(rates.map((r) => [r.currency, decimalInput(r.rate).trim()]));
			await post(`/api/companies/${cid}/ledger/fx-revaluations`, { date: day, rates: given });
			toast(t('mny.fx_done', { date: date(day) }));
			rates = [];
			load(cid);
		} catch (err) {
			errors = fieldErrors(err);
			// A currency the Central Bank could not give: offer its rate field.
			for (const k of Object.keys(errors).filter((k) => k.startsWith('rates.'))) {
				const currency = k.slice(6);
				if (!rates.some((r) => r.currency === currency)) rates.push({ currency, rate: '' });
			}
			if (!Object.keys(errors).length) toastError(err);
		} finally {
			busy = false;
		}
	}

	async function undo(r: Run) {
		if (!(await ask({ title: t('mny.fx_undo_title'), body: t('mny.fx_undo_body'), confirm: t('mny.fx_undo'), danger: true }))) return;
		try {
			await del(`/api/companies/${cid}/ledger/fx-revaluations/${r.id}`);
			toast(t('mny.fx_undone'));
			load(cid);
		} catch (e) {
			toast(errorText(e));
		}
	}
</script>

<section class="card stack">
	<h2>{t('mny.fx_title')}</h2>
	<p class="small muted">{t('mny.fx_intro')}</p>
	{#if canWrite()}
		<form class="stack" onsubmit={run} novalidate>
			<div class="grid c2">
				<Field id="fx-run-date" type="date" label={t('mny.fx_date')} bind:value={day} max={today()} error={errors.date} />
			</div>
			<div class="stack tight">
				<span class="label">{t('mny.fx_rates')}</span>
				<p class="small muted">{t('mny.fx_rates_hint')}</p>
				{#each rates as r, i (i)}
					<div class="row wrap rate-row">
						<Field id="fx-run-cur-{i}" label={t('mny.fx_currency')} bind:value={r.currency} options={CURRENCIES.filter((c) => c !== 'AED').map((c) => ({ value: c, label: c }))} />
						<Field id="fx-run-rate-{i}" label={t('bank.rate', { currency: r.currency || '…' })} bind:value={r.rate} inputmode="decimal" dir="ltr" error={errors[`rates.${r.currency}`]} />
						<button type="button" class="btn ghost icon sm" aria-label={t('common.delete')} onclick={() => rates.splice(i, 1)}><Icon name="trash" size={16} /></button>
					</div>
				{/each}
				<div class="row"><button type="button" class="btn sm ghost" onclick={() => rates.push({ currency: 'USD', rate: '' })}><Icon name="plus" size={16} />{t('mny.fx_add_rate')}</button></div>
			</div>
			<div class="row end"><button class="btn primary" disabled={busy || !day}>{t('mny.fx_run')}</button></div>
		</form>
	{/if}
	{#if runs === null}
		<div class="skeleton" style="height: 48px"></div>
	{:else if !runs.length}
		<p class="small muted">{t('mny.fx_none')}</p>
	{:else}
		<ul class="list">
			{#each runs as r (r.id)}
				<li class="row wrap between">
					<span class="stack tight">
						<span class="strong">{date(r.date)}</span>
						<span class="small muted" dir="auto">
							{Object.entries(r.rates).map(([c, v]) => t('mny.fx_rate_of', { currency: c, rate: v })).join(' · ') || t('mny.fx_nothing')}
						</span>
					</span>
					<span class="row wrap">
						{#each Object.entries(r.effect) as [c, v] (c)}
							<span class="badge {Number(v) >= 0 ? 'ok' : 'warn'}"><span class="num">{c} · {money(v)}</span></span>
						{/each}
						{#if canWrite()}<button class="btn sm ghost" onclick={() => undo(r)}>{t('mny.fx_undo')}</button>{/if}
					</span>
				</li>
			{/each}
		</ul>
	{/if}
</section>

<style>
	.rate-row {
		align-items: flex-end;
	}
</style>
