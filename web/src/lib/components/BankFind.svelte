<script lang="ts">
	// Find and match (docs/BANK.md "Find and match"): every open document of the line's direction, searchable, several
	// at once with their amounts; what they leave of the line can be written off to an account (bank charges, a
	// discount), with no VAT effect.
	import { onMount } from 'svelte';
	import { get, post } from '#lib/api.ts';
	import { latest } from '#lib/latest.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money } from '#lib/format.ts';
	import { decimalInput, sumAmounts } from '#lib/calc.ts';
	import { trueUpNotes, trueUpShare } from '#lib/ct.ts';
	import type { TrueUp } from '#lib/types.ts';
	import type { BankAccount, BankSuggestion, BankTx, LedgerAccount } from '#lib/bank.ts';
	import { accountName } from '#lib/ledger.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';
	import Amount from './Amount.svelte';

	let {
		cid,
		tx,
		account,
		ledger,
		onmatched,
		oncancel
	}: { cid: string; tx: BankTx; account: BankAccount; ledger: LedgerAccount[]; onmatched: (tx: BankTx) => void; oncancel: () => void } = $props();

	const base = $derived(`/api/companies/${cid}/bank/transactions/${tx.id}`);
	const incoming = $derived(Number(tx.amount) > 0);
	const line = $derived(Math.abs(Number(tx.amount)).toFixed(2));
	let q = $state('');
	let kind = $state('');
	let found = $state<BankSuggestion[] | null>(null);
	let busy = $state(false);
	/** Chosen documents by key, with the amount each takes. */
	let chosen = $state<Record<string, { c: BankSuggestion; amount: string }>>({});
	// What the documents leave goes to bank charges unless chosen otherwise: never VAT, a control account, income (4xxx)
	// or a bank-module account (1001–1099, 2020–2049), as the server refuses them.
	let writeOff = $state('7100');
	const bankCode = (c: string) => (c >= '1001' && c <= '1099') || (c >= '2020' && c <= '2049');
	const offAccounts = $derived(
		ledger
			.filter((a) => !bankCode(a.code) && !a.code.startsWith('4') && !['1100', '1160', '2000', '1300', '1310', '2100'].includes(a.code))
			.map((a) => ({ value: a.code, label: `${a.code} · ${accountName(a)}` }))
	);
	const KINDS = $derived(incoming ? ['invoice', 'payment', 'expense', 'facility'] : ['expense', 'claim', 'batch', 'payment', 'facility']);
	// A guarantee waits for its margin and its commission: one facility, two parts.
	const key = (c: BankSuggestion) => `${c.kind}:${c.id}:${c.payment_id ?? ''}:${c.part ?? ''}`;
	/** A facility's movement posts the whole line itself (a loan's principal and interest): nothing is left over. */
	const facility = $derived(Object.values(chosen).find((x) => x.c.kind === 'facility')?.c);
	/** A loan instalment's interest as the bank's statement shows it; empty: the schedule's, for exactly its next instalment. */
	let interest = $state('');
	/** The bank's final settlement of the loan, with its interest. */
	let payoff = $state(false);
	/** Refused as leaving principal with an instalment still to come: the user may confirm the gap is the bank's figure. */
	let gapAsked = $state(false);
	let bookGap = $state(false);
	const facilityId = $derived(facility?.id);
	// A confirmation holds for the loan, interest and settlement it was given on: any change asks again.
	$effect(() => {
		void [facilityId, interest, payoff];
		gapAsked = false;
		bookGap = false;
	});
	/** What the final settlement leaves of the principal the app shows (its principal is the line less its interest): the
	 * amount the confirmation shows and sends, which the server books only while it is still the gap. */
	const gap = $derived(facility?.outstanding && interest.trim() ? sumAmounts([facility.outstanding, `-${line}`, decimalInput(interest)]) : '0.00');
	/** A document in another currency: the line pays its amount whole, which makes the rate. */
	const foreign = $derived(Object.values(chosen).find((x) => x.c.currency)?.c);
	const total = $derived(facility || foreign ? line : sumAmounts(Object.values(chosen).map((x) => decimalInput(x.amount))));
	// Signed as it moves the bank: less arrived (or more left) than the documents settle is negative.
	const difference = $derived((Number(line) - Number(total)).toFixed(2));
	const editable = (c: BankSuggestion) => c.kind === 'invoice' || c.kind === 'expense';
	const isDay = (s: string) => /^\d{4}-\d{2}-\d{2}$/.test(s);

	onMount(() => search());

	const last = latest();
	async function search() {
		const qs = new URLSearchParams();
		if (q.trim()) qs.set('q', q.trim());
		if (kind) qs.set('kind', kind);
		try {
			found = await last(get<BankSuggestion[]>(`${base}/candidates?${qs}`));
		} catch (e) {
			found = [];
			toastError(e);
		}
	}

	function toggle(c: BankSuggestion) {
		const k = key(c);
		if (chosen[k]) {
			delete chosen[k];
			return;
		}
		// It is matched alone: what was chosen before gives way.
		if (c.currency || foreign) chosen = {};
		const left = Math.max(0, Number(line) - Number(total));
		const amount = c.currency ? c.amount : editable(c) && left > 0 ? Math.min(left, Number(c.amount)).toFixed(2) : c.amount;
		chosen[k] = { c, amount };
	}

	async function submit(e: SubmitEvent) {
		e.preventDefault();
		const links = Object.values(chosen).map(({ c, amount }) => ({
			kind: c.kind,
			id: c.id,
			payment_id: c.payment_id,
			part: c.part,
			amount: editable(c) ? decimalInput(amount) : undefined,
			interest: c.kind === 'facility' && c.part === 'instalment' && interest.trim() ? decimalInput(interest) : undefined,
			payoff: c.kind === 'facility' && c.part === 'instalment' && payoff ? true : undefined,
			book_gap: c.kind === 'facility' && c.part === 'instalment' && payoff && gapAsked && bookGap ? gap : undefined
		}));
		const off = Number(difference) !== 0;
		busy = true;
		try {
			type Trued = Pick<TrueUp, 'amount' | 'status' | 'periods'> & { code: string };
			const r = await post<BankTx & { warnings?: Trued[] }>(`${base}/match`, { links, difference: off ? { account: writeOff, amount: Math.abs(Number(difference)).toFixed(2) } : undefined });
			// The true-up lands in this period, as the server booked it; each earlier period's share is the user's to check.
			const trued = r.warnings?.find((w) => w.code === 'interest_trued_up');
			const shares = trued?.periods.map((p) => `${date(p.start)}: ${money(p.amount)} (${t(trueUpShare(p))})`).join(', ');
			const body = trued && [t('tr.trued_up', { amount: money(trued.amount), periods: shares ?? '' }), ...trueUpNotes([trued]).map((k) => t(k))].join(' ');
			onmatched(r);
			if (body) await ask({ title: t('tr.trued_up_title'), body, confirm: t('common.close') });
		} catch (err) {
			// Say which allocation is wrong (`links: …`, `difference: …`) rather than only that something is.
			const fields = fieldErrors(err);
			if (fields.links === 'principal_left') {
				// The gap from the loan's principal as it is now, not as the list was read.
				await search();
				for (const k of Object.keys(chosen)) {
					const now = found?.find((x) => key(x) === k);
					if (now) chosen[k].c = now;
				}
				gapAsked = true;
				bookGap = false;
			}
			const f = Object.values(fields);
			if (f.length) toast(tc('v', f[0]), 'err');
			else toastError(err);
		} finally {
			busy = false;
		}
	}
</script>

<form class="stack tight find" onsubmit={submit}>
	<div class="row search">
		<input type="search" class="grow" placeholder={t('tr.find_placeholder')} aria-label={t('tr.find_placeholder')} bind:value={q} onkeydown={(e) => e.key === 'Enter' && (e.preventDefault(), search())} />
		<select aria-label={t('tr.find_kind')} bind:value={kind} onchange={search}>
			<option value="">{t('tr.find_all')}</option>
			{#each KINDS as k (k)}<option value={k}>{tc('tr.find_kinds', k)}</option>{/each}
		</select>
		<button type="button" class="btn" onclick={search}><Icon name="search" size={16} />{t('tr.find_go')}</button>
	</div>
	{#if !found}
		<div class="skeleton" style="height: 120px"></div>
	{:else if !found.length}
		<p class="muted small">{t('tr.find_none')}</p>
	{:else}
		<ul class="list results">
			{#each found as c (key(c))}
				{@const on = !!chosen[key(c)]}
				<li class="row">
					<label class="check grow">
						<input type="checkbox" checked={on} onchange={() => toggle(c)} />
						<span class="stack tight">
							<span class="strong">{c.label}</span>
							<span class="small muted">
								{c.kind === 'facility' ? tc('tr.part', c.part ?? '') : tc('tr.find_kinds', c.kind)} · {isDay(c.detail) ? date(c.detail) : c.detail}{#if c.reasons.includes('amount')}{' · '}{tc('bank.reason', 'amount')}{/if}
							</span>
						</span>
					</label>
					{#if on && editable(c)}
						<input class="amt" inputmode="decimal" dir="ltr" aria-label="{t('tr.amount')}{c.currency ? ` ${c.currency}` : ''}" bind:value={chosen[key(c)].amount} />
						{#if c.currency}<span class="small muted">{c.currency}</span>{/if}
					{:else}
						<span class="num small"><Amount value={c.amount} currency={c.currency ?? account.currency} /></span>
					{/if}
				</li>
			{/each}
		</ul>
	{/if}
	<div class="totals stack tight">
		<span class="row between small"><span>{t('tr.find_line')}</span><Amount value={line} currency={account.currency} /></span>
		<span class="row between small"><span>{t('tr.find_chosen')}</span><Amount value={total} currency={account.currency} /></span>
		{#if facility?.part === 'instalment'}
			<Field id="bf-interest" label={t('tr.find_interest')} bind:value={interest} optional={!facility.interest_required} inputmode="decimal" dir="ltr" hint={t('tr.find_interest_hint')} />
			<label class="check small"><input type="checkbox" bind:checked={payoff} /><span class="stack tight"><span>{t('tr.find_payoff')}</span><span class="muted">{t('tr.find_payoff_hint')}</span></span></label>
			{#if payoff && gapAsked && Number(gap) > 1}
				<label class="check small"><input type="checkbox" bind:checked={bookGap} /><span class="stack tight"><span>{t('tr.find_book_gap', { amount: money(gap) })}</span><span class="muted">{t('tr.find_book_gap_hint')}</span></span></label>
			{/if}
		{/if}
		{#if Object.keys(chosen).length && Number(difference) !== 0}
			<span class="row between small strong"><span>{t('tr.find_difference')}</span><Amount value={difference} currency={account.currency} /></span>
			<Field id="bf-off" label={t('tr.write_off_to')} bind:value={writeOff} options={offAccounts} hint={t('tr.write_off_hint')} />
		{/if}
	</div>
	<div class="row end">
		<button type="button" class="btn ghost" onclick={oncancel}>{t('common.cancel')}</button>
		<button type="submit" class="btn primary" disabled={busy || !Object.keys(chosen).length}>{t('tr.find_match', { n: Object.keys(chosen).length })}</button>
	</div>
</form>

<style>
	.find {
		padding: var(--s2);
		border-radius: var(--radius);
		border: 1px solid var(--border);
	}
	.search {
		gap: 8px;
		flex-wrap: wrap;
	}
	.search input {
		flex: 1 1 220px;
		width: auto;
	}
	.search select {
		flex: 0 1 220px;
		width: auto;
	}
	.results {
		max-height: 320px;
		overflow-y: auto;
	}
	.results li {
		gap: 10px;
		padding: 8px 0;
		flex-wrap: nowrap;
	}
	.amt {
		width: 120px;
		text-align: end;
	}
	.totals {
		padding-block-start: var(--s1);
		border-block-start: 1px solid var(--border);
	}
	@media (max-width: 639px) {
		.results li {
			flex-wrap: wrap;
		}
	}
</style>
