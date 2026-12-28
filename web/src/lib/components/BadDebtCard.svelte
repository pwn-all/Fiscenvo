<script lang="ts">
	// Bad debts (Decree-Law Art. 64; docs/TAX-FILING.md "Bad debt relief"): an issued invoice still unpaid six months
	// after its date of supply can be written off once the customer is told, which claims its VAT back in the return of
	// the write-off's period. Two steps: tell the customer (a notice kept in Files, emailed if asked), then write off.
	import { del, post } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { canWrite, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { dateIsRight } from '#lib/datecheck.ts';
	import { date, money, today } from '#lib/format.ts';
	import { decimalInput } from '#lib/calc.ts';
	import { addDays } from '#lib/dates.ts';
	import type { Invoice } from '#lib/types.ts';
	import Field from './Field.svelte';
	import Modal from './Modal.svelte';

	let { cid, inv, onchange }: { cid: string; inv: Invoice; onchange: (inv: Invoice) => void } = $props();

	const base = $derived(`/api/companies/${cid}/invoices/${inv.id}`);
	const due = $derived(Number(inv.totals.due));
	/** The first day a write-off is taken: more than six months have passed the day after `relief_from`. */
	const from = $derived(inv.relief_from ? addDays(inv.relief_from, 1) : null);
	const eligible = $derived(!!from && today() >= from);
	const vatOf = (id: string) => inv.bad_debts?.find((e) => e.id === id)?.vat;
	const recovered = $derived((inv.bad_debts ?? []).filter((e) => !e.written_off));

	let noticeOpen = $state(false);
	let notice = $state({ amount: '', email: false });
	let sent = $state<{ file_id: string; notified_on: string; amount: string; emailed: boolean } | null>(null);
	let offOpen = $state(false);
	let form = $state({ date: today(), amount: '', notified_on: '', reason: '', previous_return_settled: false });
	let errors = $state<Record<string, string>>({});
	let busy = $state(false);

	function openNotice() {
		notice = { amount: inv.totals.due, email: !!inv.customer?.email };
		errors = {};
		noticeOpen = true;
	}

	async function sendNotice(e: SubmitEvent) {
		e.preventDefault();
		busy = true;
		try {
			sent = await post(`${base}/bad-debt-notice`, { amount: decimalInput(notice.amount) || undefined, email: notice.email });
			toast(t(sent!.emailed ? 'bd.notice_emailed' : 'bd.notice_kept'));
			noticeOpen = false;
		} catch (err) {
			errors = fieldErrors(err);
			toastError(err);
		} finally {
			busy = false;
		}
	}

	function openOff() {
		form = { date: today(), amount: sent?.amount ?? inv.totals.due, notified_on: sent?.notified_on ?? '', reason: '', previous_return_settled: false };
		errors = {};
		offOpen = true;
	}

	async function writeOff(e: SubmitEvent) {
		e.preventDefault();
		if (!(await dateIsRight(form.date))) return;
		busy = true;
		try {
			const body = { ...form, amount: decimalInput(form.amount) || undefined, reason: form.reason.trim() || undefined, notice_file_id: sent?.file_id };
			onchange(await post<Invoice>(`${base}/write-offs`, body));
			toast(t('bd.written_off_toast'));
			offOpen = false;
		} catch (err) {
			errors = fieldErrors(err);
			toastError(err);
		} finally {
			busy = false;
		}
	}

	async function cancel(id: string) {
		if (!(await ask({ title: t('bd.cancel_title'), body: t('bd.cancel_body'), confirm: t('bd.cancel'), danger: true }))) return;
		try {
			onchange(await del<Invoice>(`${base}/write-offs/${id}`));
			toast(t('bd.cancelled'));
		} catch (err) {
			toastError(err);
		}
	}
</script>

<section class="card stack tight">
	<h2>{t('bd.title')}</h2>
	{#each inv.write_offs ?? [] as w (w.id)}
		<div class="row between entry">
			<span class="stack tight">
				<span class="strong">{money(w.amount, inv.currency)}</span>
				<span class="small muted">
					{date(w.date)} · {#if w.no_relief}{t('bd.no_relief')}{:else}{t('bd.vat_relieved', { amount: money(vatOf(w.id) ?? '0') })}{/if} · {t('bd.notified', { date: date(w.notified_on) })}
				</span>
			</span>
			{#if canWrite()}
				<button class="btn ghost sm" onclick={() => cancel(w.id)} aria-label={t('bd.cancel')}>{t('bd.cancel')}</button>
			{/if}
		</div>
	{/each}
	{#each recovered as r (r.id)}
		<p class="small">{t('bd.recovered', { date: date(r.date), amount: money(r.aed), vat: money(r.vat) })}</p>
	{/each}
	{#if due > 0}
		{#if eligible && inv.relief_ended}
			<p class="small muted">{t('bd.no_relief')}</p>
		{:else if eligible}
			<p class="small muted">{t('bd.eligible', { date: date(from!) })}</p>
		{:else if inv.relief_from}
			<p class="small muted">{t('bd.not_yet', { date: date(from!) })}</p>
		{/if}
		{#if sent}<p class="alert info small" role="status">{t('bd.notice_done', { date: date(sent.notified_on), amount: money(sent.amount, inv.currency) })}</p>{/if}
		{#if canWrite()}
			<div class="steps">
				<button class="btn sm" onclick={openNotice}>{t('bd.step_notice')}</button>
				<button class="btn sm" onclick={openOff} disabled={!eligible}>{t('bd.step_write_off')}</button>
			</div>
		{/if}
	{/if}
</section>

<Modal bind:open={noticeOpen} title={t('bd.notice_title')}>
	<form class="stack" onsubmit={sendNotice} novalidate>
		<p class="small muted">{t('bd.notice_intro')}</p>
		<Field id="bd-n-amount" label={t('bd.amount')} bind:value={notice.amount} inputmode="decimal" dir="ltr" error={errors.amount} />
		<label class="check"><input type="checkbox" bind:checked={notice.email} disabled={!inv.customer?.email} /><span>{t('bd.email', { email: inv.customer?.email ?? '—' })}</span></label>
		{#if errors.to}<p class="small err" role="alert">{t('bd.no_email')}</p>{/if}
		<div class="row end">
			<button type="button" class="btn" onclick={() => (noticeOpen = false)}>{t('common.cancel')}</button>
			<button type="submit" class="btn primary" disabled={busy}>{t('bd.notice_send')}</button>
		</div>
	</form>
</Modal>

<Modal bind:open={offOpen} title={t('bd.write_off_title')}>
	<form class="stack" onsubmit={writeOff} novalidate>
		<p class="small muted">{t(inv.relief_ended ? 'bd.no_relief' : 'bd.write_off_intro')}</p>
		<div class="grid c2">
			<Field id="bd-date" label={t('bd.date')} type="date" bind:value={form.date} error={errors.date} hint={t('bd.date_hint')} />
			<Field id="bd-amount" label={t('bd.amount')} bind:value={form.amount} inputmode="decimal" dir="ltr" error={errors.amount} />
			<Field id="bd-notified" label={t('bd.notified_on')} type="date" bind:value={form.notified_on} error={errors.notified_on} hint={t('bd.notified_hint')} />
			<Field id="bd-reason" label={t('bd.reason')} bind:value={form.reason} optional maxlength={500} error={errors.reason} />
		</div>
		{#if errors.previous_return_settled || form.previous_return_settled}
			<label class="check"><input type="checkbox" bind:checked={form.previous_return_settled} /><span>{t('bd.previous_return')}</span></label>
		{/if}
		<div class="row end">
			<button type="button" class="btn" onclick={() => (offOpen = false)}>{t('common.cancel')}</button>
			<button type="submit" class="btn primary" disabled={busy}>{t('bd.write_off')}</button>
		</div>
	</form>
</Modal>

<style>
	.entry {
		padding-block: 6px;
		border-block-end: 1px solid var(--border);
		gap: var(--s1);
	}
	.steps {
		display: grid;
		gap: 6px;
		justify-items: start;
	}
</style>
