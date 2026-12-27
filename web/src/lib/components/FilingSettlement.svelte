<script lang="ts">
	// A filed return after its figures (docs/TAX-FILING.md "FTA account"): what it owes the FTA and its payment, its
	// voluntary disclosures, the archive of its files, and for Corporate Tax the offer to close the books for its year.
	import { onMount } from 'svelte';
	import { downloadBlob, get, getBlob, post, put } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { errorText, fieldErrors, isAdmin, canWrite, toast, toastError } from '#lib/state.svelte.ts';
	import { decimalInput } from '#lib/calc.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { dateIsRight } from '#lib/datecheck.ts';
	import { date, money } from '#lib/format.ts';
	import { uaeToday } from '#lib/dates.ts';
	import type { Disclosure, Filing, TaxAccount } from '#lib/types.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';

	let { cid, kind, start, f, onchange }: { cid: string; kind: string; start: string; f: Filing; onchange: () => void } = $props();
	let acc = $state<TaxAccount | null>(null);
	let vds = $state<Disclosure[]>([]);
	let pay = $state({ amount: '', on_date: uaeToday(), reference: '' });
	let errors = $state<Record<string, string>>({});
	let busy = $state('');
	let failed = $state('');
	const ACCOUNT: Record<string, string> = { vat: '2100', excise: '2150', ct: '2600' };

	onMount(load);
	async function load() {
		failed = '';
		acc = await get<TaxAccount>(`/api/companies/${cid}/tax-account`).catch((e) => ((failed = errorText(e)), null));
		vds = await get<Disclosure[]>(`/api/companies/${cid}/filings/${kind}/${start}/disclosures`).catch(() => []);
	}
	const o = $derived(acc?.obligations.find((x) => x.kind === kind && x.period_start === start && !x.disclosure_id));

	async function record() {
		if (!(await dateIsRight(pay.on_date))) return;
		busy = 'pay';
		errors = {};
		try {
			acc = await post<TaxAccount>(`/api/companies/${cid}/tax-account/entries`, {
				entry: 'payment', kind, period_start: start, amount: decimalInput(pay.amount.trim() || '0').trim(), on_date: pay.on_date, reference: pay.reference.trim() || undefined
			});
			pay = { amount: '', on_date: uaeToday(), reference: '' };
			toast(t('fa.recorded'));
		} catch (e) {
			errors = fieldErrors(e);
			if (!Object.keys(errors).length) toastError(e);
		} finally {
			busy = '';
		}
	}

	async function refundDocs() {
		try {
			downloadBlob(await getBlob(`/api/companies/${cid}/filings/vat/${start}/refund-documents?format=xlsx`), `VAT311-support-${start}.xlsx`);
		} catch (e) {
			toastError(e);
		}
	}

	async function archive() {
		busy = 'archive';
		try {
			await post(`/api/companies/${cid}/filings/${kind}/${start}/archive`);
			toast(t('fa.archived'));
		} catch (e) {
			toastError(e);
		} finally {
			busy = '';
		}
	}

	async function closeBooks(until: string) {
		if (!(await ask({ title: t('ctc.title'), body: t('ctc.body', { date: date(until) }), confirm: t('ctc.close', { date: date(until) }) }))) return;
		busy = 'close';
		try {
			await put(`/api/companies/${cid}/ledger/settings`, { books_closed_until: until });
			toast(t('ctc.closed'));
			onchange();
		} catch (e) {
			toastError(e);
		} finally {
			busy = '';
		}
	}
	const tone = { paid: 'ok', unpaid: 'warn', overdue: 'danger' } as const;
</script>

{#if f.offer_close_books && isAdmin()}
	<section class="card stack offer">
		<h2>{t('ctc.title')}</h2>
		<p>{t('ctc.body', { date: date(f.offer_close_books) })}</p>
		<div><button class="btn primary" onclick={() => closeBooks(f.offer_close_books!)} disabled={!!busy}><Icon name="lock" size={18} />{t('ctc.close', { date: date(f.offer_close_books) })}</button></div>
	</section>
{/if}

<section class="card stack">
	<div class="row between wrap">
		<h2>{t('fa.pay_title')}</h2>
		{#if o}<span class="badge {tone[o.state]}">{tc('fa.state', o.state)}</span>{/if}
	</div>
	{#if failed}
		<div class="alert danger row between wrap" role="alert">{failed}<button class="btn sm" onclick={load}>{t('common.retry')}</button></div>
	{:else if !acc}
		<div class="skeleton" style="height: 60px"></div>
	{:else if !o}
		<p class="small muted">{t('fa.not_tracked')}</p>
	{:else}
		<dl class="facts">
			<dt>{t('fa.assessed')}</dt><dd class="num">{money(o.assessed)}</dd>
			{#if Number(o.offset)}<dt>{t('fa.offset')}</dt><dd class="num">{money(o.offset)}</dd>{/if}
			<dt>{t('fa.paid')}</dt><dd class="num">{money(o.paid)}</dd>
			{#if Number(o.penalties)}<dt>{t('fa.penalties')}</dt><dd class="num">{money(o.penalties)}</dd>{/if}
			<dt class="strong">{t('fa.outstanding')}</dt><dd class="num strong">{money(o.outstanding)}</dd>
			{#if o.penalty_estimate !== null && Number(o.penalty_estimate)}<dt title={t('fa.estimate_hint')}>{t('fa.estimate')}</dt><dd class="num">{money(o.penalty_estimate)}</dd>{/if}
		</dl>
		{#if Number(o.outstanding) > 0}
			<p class="small muted">{t('fa.pay_hint', { account: ACCOUNT[kind] })}</p>
			{#if isAdmin()}
				<div class="grid c3">
					<Field id="pay-amount" label={t('fa.amount')} bind:value={pay.amount} inputmode="decimal" placeholder={o.outstanding} error={errors.amount} />
					<Field id="pay-date" label={t('fa.date')} type="date" bind:value={pay.on_date} error={errors.on_date} />
					<Field id="pay-ref" label={t('fa.reference')} bind:value={pay.reference} optional maxlength={60} dir="ltr" error={errors.reference} />
				</div>
				<div class="row end"><button class="btn primary" onclick={record} disabled={!!busy}>{busy === 'pay' ? t('common.loading') : t('fa.record')}</button></div>
			{/if}
		{/if}
	{/if}
	<div class="row end wrap">
		<a class="btn ghost" href="/c/{cid}/tax?tab=account">{t('fa.title')}</a>
		{#if kind === 'vat' && o && Number(o.assessed) < 0}
			<button class="btn ghost" onclick={refundDocs}><Icon name="download" size={16} />{t('fa.refund_docs')}</button>
		{/if}
		{#if isAdmin() && kind !== 'ct'}<button class="btn ghost" onclick={archive} disabled={!!busy}>{busy === 'archive' ? t('common.loading') : t('fa.archive')}</button>{/if}
	</div>
</section>

<section class="card stack">
	<div class="row between wrap">
		<div class="stack tight grow">
			<h2>{t('vd.title')}</h2>
			<p class="small muted">{f.ct?.qfzp?.tax != null ? t('vd.qfzp') : t('vd.hint')}</p>
		</div>
		{#if canWrite() && f.ct?.qfzp?.tax == null}
			<a class="btn" href="/c/{cid}/tax/disclosures/new?kind={kind}&start={start}">{t('vd.prepare')}</a>
		{/if}
	</div>
	{#if vds.length}
		<ul class="list">
			{#each vds as d (d.id)}
				<li>
					<a class="list-item row" href="/c/{cid}/tax/disclosures/{d.id}">
						<span class="grow">{t('vd.difference')}: {money(d.difference)} · {d.status === 'submitted' ? date(d.submitted_on ?? '') : `${t('vd.deadline')} ${date(d.deadline)}`}</span>
						<span class="badge {d.status === 'submitted' ? 'ok' : ''}">{tc('vd.st', d.status)}</span>
					</a>
				</li>
			{/each}
		</ul>
	{/if}
</section>

<style>
	.facts {
		display: grid;
		grid-template-columns: minmax(0, 1fr) auto;
		gap: 6px var(--s2);
		margin: 0;
	}
	.facts dd {
		margin: 0;
	}
	.offer {
		border-inline-start: 4px solid var(--warn);
	}
	.wrap {
		flex-wrap: wrap;
		gap: var(--s1);
	}
	a.list-item {
		gap: var(--s2);
		color: inherit;
		text-decoration: none;
	}
</style>
