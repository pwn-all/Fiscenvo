<script lang="ts">
	// Retention a customer holds back on this invoice (docs/SALES-ORDERS.md "Retention"). Upfront: billed and taxed in
	// full, the part held is not due until released (Dr 1100 / Cr 1105). On release: left off this tax invoice, so a
	// release drafts a tax invoice of its own with VAT. Either can be written off (bad debts).
	import { goto } from '$app/navigation';
	import { del, post } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { canWrite, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { dateIsRight } from '#lib/datecheck.ts';
	import { date, money, num, today } from '#lib/format.ts';
	import { decimalInput } from '#lib/calc.ts';
	import type { Invoice } from '#lib/types.ts';
	import Field from './Field.svelte';
	import Modal from './Modal.svelte';

	let { cid, inv, onchange }: { cid: string; inv: Invoice; onchange: (inv: Invoice) => void } = $props();

	const base = $derived(`/api/companies/${cid}/invoices/${inv.id}/retention`);
	const r = $derived(inv.retention!);
	const upfront = $derived(r.vat === 'upfront');
	const withheld = $derived(inv.retention_totals?.withheld ?? '0');

	let open = $state<'release' | 'write_off' | null>(null);
	let form = $state({ amount: '', date: today(), reason: '' });
	let errors = $state<Record<string, string>>({});
	let busy = $state(false);

	function start(kind: 'release' | 'write_off') {
		form = { amount: upfront ? (inv.retention_totals?.held ?? '') : '', date: today(), reason: '' };
		errors = {};
		open = kind;
	}

	async function submit(e: SubmitEvent) {
		e.preventDefault();
		const kind = open;
		if (!(await dateIsRight(upfront || kind === 'write_off' ? form.date : null))) return;
		busy = true;
		try {
			const body = { amount: decimalInput(form.amount).trim() || undefined, date: upfront || kind === 'write_off' ? form.date : undefined, reason: form.reason.trim() || undefined };
			const out = await post<Invoice & { invoice_id?: string }>(`${base}/${kind === 'release' ? 'release' : 'write-off'}`, body);
			open = null;
			if (out.invoice_id) {
				toast(t('ret.release_drafted'));
				await goto(`/c/${cid}/invoices/${out.invoice_id}`);
				return;
			}
			toast(t(kind === 'write_off' ? 'ret.written_toast' : 'ret.released_toast'));
			onchange(out);
		} catch (err) {
			errors = fieldErrors(err);
			if (!Object.keys(errors).length) toastError(err);
		} finally {
			busy = false;
		}
	}

	async function cancel(id: string) {
		if (!(await ask({ title: t('ret.cancel_title'), body: t('ret.cancel_body'), confirm: t('ret.cancel'), danger: true }))) return;
		try {
			onchange(await del<Invoice>(`${base}/${id}`));
		} catch (e) {
			toastError(e);
		}
	}
</script>

<section class="card stack tight">
	<h2>{t('ret.card_title', { percent: num(r.percent, 2) })}</h2>
	<p class="small muted">{t(upfront ? 'ret.card_upfront' : 'ret.card_on_release')}</p>
	<dl class="facts">
		<dt class="muted">{t('ret.withheld')}</dt><dd class="num">{money(withheld, inv.currency)}</dd>
		{#if upfront || inv.retention_totals?.releasable !== undefined}<dt class="muted">{t('ret.held')}</dt><dd class="num strong">{money(inv.retention_totals?.held ?? '0', inv.currency)}</dd>{/if}
		{#if Number(inv.retention_totals?.being_invoiced ?? 0) > 0}<dt class="muted">{t('ret.being_invoiced')}</dt><dd class="num">{money(inv.retention_totals!.being_invoiced!, inv.currency)}</dd>{/if}
		{#each r.schedule ?? [] as d}
			<dt class="muted">{t('ret.due_on', { date: date(d.date) })}</dt><dd class="num">{num(d.percent, 2)}%</dd>
		{/each}
	</dl>
	{#if inv.retention_events?.length}
		<ul class="mini">
			{#each inv.retention_events as e (e.id)}
				<li>
					<span class="badge {e.kind === 'release' ? 'ok' : 'warn'}">{t(e.kind === 'release' ? 'ret.released' : 'ret.written_off')}</span>
					<span class="small">{date(e.date)}</span>
					<span class="num small">{money(e.amount, inv.currency)}</span>
					{#if canWrite()}<button class="btn sm ghost" onclick={() => cancel(e.id)}>{t('ret.cancel')}</button>{/if}
				</li>
			{/each}
		</ul>
	{/if}
	<!-- Only on the server's word (`retention::with_state`): an answer without it offers nothing it may refuse. -->
	{#if canWrite() && inv.retention_totals?.releasable === true}
		<div class="row wrap">
			<button class="btn sm primary" onclick={() => start('release')}>{t(upfront ? 'ret.release' : 'ret.release_invoice')}</button>
			<button class="btn sm ghost" onclick={() => start('write_off')}>{t('ret.write_off')}</button>
		</div>
	{/if}
	<a class="small" href="/c/{cid}/reports/retention">{t('ret.report_link')}</a>
</section>

<Modal open={!!open} onclose={() => (open = null)} title={t(open === 'write_off' ? 'ret.write_off' : upfront ? 'ret.release' : 'ret.release_invoice')}>
	<form class="stack" onsubmit={submit} novalidate>
		<p class="small muted">{t(open === 'write_off' ? (upfront ? 'ret.write_off_upfront' : 'ret.write_off_on_release') : upfront ? 'ret.release_upfront' : 'ret.release_on_release')}</p>
		<Field id="ret-amount" label={t('ret.amount', { currency: inv.currency })} bind:value={form.amount} inputmode="decimal" dir="ltr" optional={open === 'release'} hint={t('ret.amount_hint')} error={errors.amount} />
		{#if upfront || open === 'write_off'}
			<Field id="ret-date" label={t('ret.date')} type="date" bind:value={form.date} error={errors.date} />
		{/if}
		{#if open === 'write_off' || upfront}
			<Field id="ret-reason" label={t('ret.reason')} bind:value={form.reason} optional maxlength={500} error={errors.reason} />
		{/if}
		<div class="row end">
			<button type="button" class="btn ghost" onclick={() => (open = null)}>{t('common.cancel')}</button>
			<button class="btn primary" disabled={busy}>{busy ? t('common.loading') : t('common.confirm')}</button>
		</div>
	</form>
</Modal>

<style>
	.facts {
		display: grid;
		grid-template-columns: 1fr auto;
		gap: 4px 12px;
		margin: 0;
	}
	.facts dd {
		margin: 0;
	}
	.mini {
		list-style: none;
		margin: 0;
		padding: 0;
		display: grid;
		gap: 6px;
	}
	.mini li {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 6px 10px;
	}
	.end {
		justify-content: flex-end;
	}
</style>
