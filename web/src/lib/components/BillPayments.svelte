<script lang="ts">
	// A bill's payments (docs/PURCHASING.md "Bills and payments"): what is still owed and since when it is due, each
	// payment and credit applied, a payment recorded by hand and an open credit note or advance of the supplier applied.
	// Payments a bank line or a payment batch recorded are undone where they were made.
	import { del, downloadBlob, get, getBlob, post } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { askDuplicate } from '#lib/duplicate.ts';
	import { canWrite, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { dateIsRight } from '#lib/datecheck.ts';
	import { date, money, today } from '#lib/format.ts';
	import { decimalInput, sumAmounts } from '#lib/calc.ts';
	import { isDate, isDecimal } from '#lib/validators.ts';
	import { fold } from '#lib/suppliers.ts';
	import type { BillPayment, Expense } from '#lib/types.ts';
	import Field from './Field.svelte';
	import FxRate from './FxRate.svelte';
	import Icon from './Icon.svelte';

	let { cid, expense, onchange }: { cid: string; expense: Expense; onchange: (e: Expense) => void } = $props();
	// Every purchase, whatever the page's list is filtered to: the supplier's credit may be of any date.
	let others = $state<Expense[] | null>(null);

	const base = $derived(`/api/companies/${cid}/expenses/${expense.id}`);
	const advance = $derived(expense.category === 'supplier_advance');
	const isBill = $derived(!expense.credit_note && !advance);
	const open = $derived(Number(expense.open_balance ?? 0));
	const sameSupplier = (o: Expense) =>
		o.supplier_id && expense.supplier_id
			? o.supplier_id === expense.supplier_id
			: o.supplier_trn && expense.supplier_trn
				? o.supplier_trn === expense.supplier_trn
				: fold(o.supplier_name) === fold(expense.supplier_name);
	// Loaded again with each change of the bill: a credit just applied has less left.
	$effect(() => {
		if (!(canWrite() && isBill && open > 0) && !expense.payments?.some((p) => p.applied_with)) return;
		void expense.updated_at;
		get<Expense[]>(`/api/companies/${cid}/expenses`).then((l) => (others = l), toastError);
	});
	// Open supplier credit notes and advances of this supplier, in this currency.
	const credits = $derived(
		(others ?? []).filter(
			(o) =>
				o.id !== expense.id &&
				!o.approval &&
				!o.reversal &&
				o.currency === expense.currency &&
				Number(o.open_balance ?? 0) > 0 &&
				((o.credit_note && !!o.due_date) || o.category === 'supplier_advance') &&
				sameSupplier(o)
		)
	);
	const METHODS = ['bank_transfer', 'cheque', 'cash', 'card'] as const;
	// svelte-ignore state_referenced_locally
	let form = $state({ date: today(), amount: expense.open_balance ?? '', method: 'bank_transfer', reference: '', rate: '' });
	let pick = $state('');
	let errors = $state<Record<string, string>>({});
	let busy = $state('');

	async function record(e: SubmitEvent) {
		e.preventDefault();
		const amount = decimalInput(form.amount).trim();
		errors = {};
		if (!isDate(form.date)) errors.date = 'invalid_date';
		if (!isDecimal(amount, 2) || Number(amount) <= 0) errors.amount = 'invalid_decimal';
		else if (Number(amount) > open) errors.amount = 'amount_exceeds_due';
		if (Object.keys(errors).length) return;
		if (!(await dateIsRight(form.date))) return;
		busy = 'record';
		try {
			const body = {
				date: form.date,
				amount,
				method: form.method,
				reference: form.reference.trim() || undefined,
				// What the payment was worth in AED (docs/FX-RATES.md "Exchange differences"): unsaid, the day's rate.
				rate: expense.currency !== 'AED' && form.rate ? decimalInput(form.rate).trim() : undefined
			};
			const saved = await askDuplicate((allow_duplicate) => post<Expense>(`${base}/payments`, { ...body, allow_duplicate }), t('pay.duplicate'));
			if (!saved) return;
			toast(t('pay.saved'));
			form = { date: today(), amount: saved.open_balance ?? '', method: form.method, reference: '', rate: '' };
			onchange(saved);
		} catch (err) {
			errors = fieldErrors(err);
			if (!Object.keys(errors).length) toastError(err);
		} finally {
			busy = '';
		}
	}

	// Retention held back from a subcontractor (docs/PURCHASING.md "Retention"): payable once released.
	const held = $derived(Number(expense.retention_held ?? 0));
	let retain = $state('10');
	async function retention(release: boolean) {
		busy = release ? 'release' : 'retain';
		errors = {};
		try {
			const body = release ? {} : { percent: decimalInput(retain).trim() };
			onchange(await post<Expense>(`${base}/retention${release ? '/release' : ''}`, body));
			toast(t(release ? 'bret.released_toast' : 'bret.held_toast'));
		} catch (err) {
			errors = fieldErrors(err);
			if (!Object.keys(errors).length) toastError(err);
		} finally {
			busy = '';
		}
	}

	async function apply() {
		if (!pick) return;
		busy = 'apply';
		try {
			const saved = await post<Expense>(`${base}/apply-credit`, { credit_note_id: pick });
			toast(t('pay.applied_toast'));
			pick = '';
			onchange(saved);
		} catch (err) {
			toastError(err);
		} finally {
			busy = '';
		}
	}

	async function remove(p: BillPayment) {
		if (!(await ask({ title: t('pay.delete_title'), body: t('pay.delete_body'), confirm: t('pay.delete'), danger: true }))) return;
		try {
			onchange(await del<Expense>(`${base}/payments/${p.id}`));
			toast(t('pay.deleted'));
		} catch (err) {
			toastError(err);
		}
	}

	/** The payment voucher of a payment (a supplier's refund: a receipt voucher), numbered the first time (docs/SALES.md). */
	async function voucher(p: BillPayment) {
		try {
			downloadBlob(await getBlob(`${base}/voucher?payment_id=${p.id}`), `${p.voucher ?? 'payment-voucher'}.pdf`);
			if (!p.voucher) onchange(await get<Expense>(base));
		} catch (err) {
			toastError(err);
		}
	}
	const MONEY = ['bank_transfer', 'cheque', 'cash', 'card'];

	const payments = $derived(expense.payments ?? []);
	const label = (p: BillPayment) => others?.find((o) => o.id === p.applied_with)?.document_number;

	// Input VAT the bill gives back while unpaid and recovers when paid (Executive Regulation Art. 54(2); a supplier's
	// write-off notice, Decree-Law Art. 64(2)), each change in the VAT return of its day.
	const changes = $derived(expense.input_vat_changes ?? []);
	const notice = $derived(expense.bad_debt_notice ?? null);
	// svelte-ignore state_referenced_locally
	let note = $state({ date: today(), amount: expense.open_balance ?? '' });
	let noteErrors = $state<Record<string, string>>({});

	async function recordNotice(e: SubmitEvent) {
		e.preventDefault();
		const amount = decimalInput(note.amount).trim();
		noteErrors = {};
		if (!isDate(note.date)) noteErrors.date = 'invalid_date';
		if (!isDecimal(amount, 2) || Number(amount) <= 0) noteErrors.amount = 'invalid_decimal';
		if (Object.keys(noteErrors).length) return;
		if (!(await dateIsRight(note.date))) return;
		busy = 'notice';
		try {
			onchange(await post<Expense>(`${base}/bad-debt-notice`, { date: note.date, amount }));
			toast(t('ivat.notice_saved'));
		} catch (err) {
			noteErrors = fieldErrors(err);
			if (!Object.keys(noteErrors).length) toastError(err);
		} finally {
			busy = '';
		}
	}

	async function removeNotice() {
		if (!(await ask({ title: t('ivat.notice_remove'), body: t('ivat.notice_remove_body'), confirm: t('common.delete'), danger: true }))) return;
		try {
			onchange(await del<Expense>(`${base}/bad-debt-notice`));
		} catch (err) {
			toastError(err);
		}
	}
</script>

<section class="card stack" aria-labelledby="pay-title-{expense.id}">
	<div class="row between wrap">
		<h3 id="pay-title-{expense.id}">{t('pay.title')}</h3>
		<div class="row wrap badges">
			{#if open > 0}
				<span class="badge {expense.overdue ? 'danger' : 'warn'}">
					{advance ? t('pay.open_advance') : expense.credit_note ? t('pay.open_credit') : t('pay.open')}: {money(expense.open_balance, expense.currency)}
				</span>
				{#if expense.due_date && isBill}<span class="badge {expense.overdue ? 'danger' : ''}">{expense.overdue ? t('pay.overdue') : t('pay.due', { date: date(expense.due_date) })}</span>{/if}
			{:else}
				<span class="badge ok">{t('pay.settled')}</span>
			{/if}
		</div>
	</div>
	{#if payments.length}
		<ul class="list">
			{#each payments as p (p.id)}
				<li class="row between wrap pay">
					<span class="stack tight">
						<span class="strong">{tc('pay.method', p.method)}</span>
						<span class="small muted">{date(p.date)}{#if p.reference ?? label(p)}{' · '}{p.reference ?? label(p)}{/if}{#if p.cheque}{' · '}<a href="/c/{cid}/bank?view=cheques&cheque={p.cheque}">{Number(p.amount) < 0 ? t('chq.returned_entry') : p.cleared ? t('chq.paid_by_bank', { date: date(p.cleared.date) }) : t('chq.outstanding_entry')}</a>{:else if p.by}{' · '}{p.method === 'set_off' ? t('pay.by_batch') : t('pay.by_line')}{/if}{#if p.voucher}{' · '}<span class="mono">{p.voucher}</span>{/if}</span>
					</span>
					<span class="row">
						<span class="num strong">{money(p.amount, expense.currency)}</span>
						{#if MONEY.includes(p.method) && Number(p.amount) > 0 && (p.voucher || canWrite())}
							<button type="button" class="btn sm ghost icon" aria-label={expense.credit_note ? t('vch.receipt') : t('vch.payment')} title={expense.credit_note ? t('vch.receipt') : t('vch.payment')} onclick={() => voucher(p)}><Icon name="receipt" size={16} /></button>
						{/if}
						{#if canWrite() && !p.by && p.method !== 'marketplace'}
							<button type="button" class="btn sm ghost icon" aria-label={t('pay.delete')} title={t('pay.delete')} onclick={() => remove(p)}><Icon name="trash" size={16} /></button>
						{/if}
					</span>
				</li>
			{/each}
		</ul>
	{:else}
		<p class="small muted">{t('pay.none')}</p>
	{/if}
	{#if isBill && (held > 0 || (canWrite() && open > 0))}
		<div class="stack tight">
			<strong>{t('bret.title')}</strong>
			{#if held > 0}
				<div class="row between wrap">
					<span class="badge info">{t('bret.held', { amount: money(expense.retention_held, expense.currency) })}</span>
					{#if canWrite()}<button type="button" class="btn sm" disabled={!!busy} onclick={() => retention(true)}>{busy === 'release' ? t('common.loading') : t('bret.release')}</button>{/if}
				</div>
			{:else}
				<p class="small muted">{t('bret.hint')}</p>
				<div class="row wrap apply">
					<Field id="bret-percent" label={t('bret.percent')} bind:value={retain} inputmode="decimal" dir="ltr" error={errors.percent ?? (busy ? undefined : errors.amount)} />
					<button type="button" class="btn sm" disabled={!!busy || !retain.trim()} onclick={() => retention(false)}>{busy === 'retain' ? t('common.loading') : t('bret.hold')}</button>
				</div>
			{/if}
		</div>
	{/if}
	{#if canWrite() && isBill && open > 0}
		<form class="stack tight" onsubmit={record} novalidate>
			<strong>{t('pay.record')}</strong>
			<div class="grid c2">
				<Field id="pay-date" label={t('pay.date')} type="date" bind:value={form.date} error={errors.date} />
				<Field id="pay-amount" label={t('pay.amount')} bind:value={form.amount} inputmode="decimal" dir="ltr" error={errors.amount} />
				<Field id="pay-method" label={t('pay.method')} bind:value={form.method} options={METHODS.map((m) => ({ value: m, label: t(`pay.method.${m}`) }))} />
				<Field id="pay-ref" label={t('pay.reference')} bind:value={form.reference} optional dir="ltr" error={errors.reference} />
				{#if expense.currency !== 'AED'}
					<FxRate {cid} id="pay-rate" label={t('mny.rate', { currency: expense.currency })} currency={expense.currency} date={form.date} vat={false} bind:value={form.rate} error={errors.rate} />
				{/if}
			</div>
			{#if expense.currency !== 'AED'}<p class="small muted">{t('mny.rate_hint')}</p>{/if}
			<div class="row end"><button class="btn primary" type="submit" disabled={!!busy}>{busy === 'record' ? t('common.loading') : t('pay.record')}</button></div>
		</form>
		<div class="stack tight">
			<strong>{t('pay.apply')}</strong>
			{#if credits.length}
				<div class="row wrap apply">
					<div class="grow">
						<Field
							id="pay-credit"
							label={t('pay.apply_pick')}
							bind:value={pick}
							options={[
								{ value: '', label: t('common.select') },
								...credits.map((c) => ({
									value: c.id,
									label: `${c.category === 'supplier_advance' ? t('cat.supplier_advance') : t('exp.doc.credit_note')} ${c.document_number ?? date(c.date)} · ${money(c.open_balance, c.currency)}`
								}))
							]}
						/>
					</div>
					<button type="button" class="btn" disabled={!pick || !!busy} onclick={apply}>{t('pay.apply_btn')}</button>
				</div>
			{:else if others}
				<p class="small muted">{t('pay.apply_none')}</p>
			{/if}
		</div>
	{/if}
	{#if isBill && (changes.length || notice || (canWrite() && open > 0))}
		<div class="stack tight">
			<strong>{t('ivat.title')}</strong>
			{#if changes.length}
				<ul class="list">
					{#each changes as c}
						<li class="row between wrap pay">
							<span class="small">{date(c.date)} · {tc('ivat.reason', c.reason)}</span>
							<span class="num small strong">{money(sumAmounts([c.box9, c.box10]))}</span>
						</li>
					{/each}
				</ul>
			{/if}
			{#if notice}
				<div class="row between wrap">
					<span class="small">{t('ivat.notice_on', { date: date(notice.date), amount: money(notice.amount, expense.currency) })}</span>
					{#if canWrite()}<button type="button" class="btn sm ghost" onclick={removeNotice}>{t('ivat.notice_remove')}</button>{/if}
				</div>
			{:else if canWrite() && open > 0}
				<details>
					<summary class="small">{t('ivat.notice_record')}</summary>
					<form class="stack tight" onsubmit={recordNotice} novalidate>
						<p class="hint">{t('ivat.notice_hint')}</p>
						<div class="grid c2">
							<Field id="notice-date" label={t('ivat.notice_date')} type="date" bind:value={note.date} error={noteErrors.date} />
							<Field id="notice-amount" label={t('ivat.notice_amount')} bind:value={note.amount} inputmode="decimal" dir="ltr" error={noteErrors.amount} />
						</div>
						<div class="row end"><button class="btn" type="submit" disabled={!!busy}>{busy === 'notice' ? t('common.loading') : t('ivat.notice_save')}</button></div>
					</form>
				</details>
			{/if}
			<span class="hint">{t('ivat.hint')}</span>
		</div>
	{/if}
</section>

<style>
	.pay {
		padding-block: var(--s1);
		gap: var(--s1) var(--s2);
	}
	.apply {
		align-items: end;
	}
	.grow {
		flex: 1 1 14rem;
	}
	.end {
		justify-content: flex-end;
	}
	h3 {
		margin: 0;
	}
</style>
