<script lang="ts">
	// Evidence of an export of goods (Executive Regulation Art. 30; docs/TAX-FILING.md "Exports"): the goods leave the
	// State within 90 days of the supply (or an extension the FTA allowed) and the exporter keeps one accepted pair of
	// documents; otherwise the supply is taxed at 5%. Recorded after issue: it changes no figure of the invoice.
	import { goto } from '$app/navigation';
	import { ApiError, post, put } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { canWrite, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { date, today } from '#lib/format.ts';
	import { problemsText } from '#lib/problems.ts';
	import type { ExportEvidence, Invoice } from '#lib/types.ts';
	import Field from './Field.svelte';
	import Modal from './Modal.svelte';

	let { cid, inv, onchange }: { cid: string; inv: Invoice; onchange: (inv: Invoice) => void } = $props();

	const ev = $derived(inv.export_evidence ?? null);
	/** One of the pairs Art. 30(1)(b) accepts, and the day the goods left (as the server's `complete`). */
	const complete = (e: ExportEvidence | null) =>
		!!e?.exported_on && (e.suspension ? !!e.customs_declaration : !!e.transport_document && (!!e.customs_declaration || !!e.official_evidence));
	const deadline = $derived(inv.export_deadline ?? null);
	// Goods that left after the deadline are taxed all the same (Art. 30(9)), as the server's `export_evidenced`.
	const done = $derived(complete(ev) && (!deadline || ev!.exported_on! <= deadline));
	const late = $derived(!done && !!deadline && today() > deadline);

	let open = $state(false);
	let form = $state<Required<Omit<ExportEvidence, 'files' | 'excise_deducted'>>>({
		kind: 'direct',
		exported_on: '',
		customs_declaration: '',
		transport_document: '',
		official_evidence: '',
		suspension: false,
		extension_until: '',
		note: ''
	});
	let errors = $state<Record<string, string>>({});
	let busy = $state(false);

	function edit() {
		const e = ev ?? ({ kind: 'direct' } as ExportEvidence);
		form = {
			kind: e.kind ?? 'direct',
			exported_on: e.exported_on ?? '',
			customs_declaration: e.customs_declaration ?? inv.customs_declaration ?? '',
			transport_document: e.transport_document ?? '',
			official_evidence: e.official_evidence ?? '',
			suspension: !!e.suspension,
			extension_until: e.extension_until ?? '',
			note: e.note ?? ''
		};
		errors = {};
		open = true;
	}

	async function save(e: SubmitEvent) {
		e.preventDefault();
		busy = true;
		try {
			const body = Object.fromEntries(Object.entries(form).map(([k, v]) => [k, typeof v === 'string' ? v.trim() || undefined : v]));
			onchange(await put<Invoice>(`/api/companies/${cid}/invoices/${inv.id}/export-evidence`, { ...body, files: ev?.files ?? [] }));
			toast(t('xp.saved'));
			open = false;
		} catch (err) {
			errors = fieldErrors(err);
			toastError(err);
		} finally {
			busy = false;
		}
	}

	/** Taxed after all (Art. 30(9)): a credit note takes the zero-rated goods back and a debit note charges them with 5%,
	 * both issued now; the customer owes the VAT more. */
	async function charge() {
		if (!(await ask({ title: t('xp.charge_title'), body: t('xp.charge_body'), confirm: t('xp.charge') }))) return;
		busy = true;
		try {
			const { invoice, refused } = await post<{ invoice: Invoice; refused?: { error: string; message: string } }>(`/api/companies/${cid}/invoices/${inv.id}/charge-vat`);
			// Still a draft: the export stays open until it is issued.
			if (refused) toastError(new ApiError(409, refused.error, refused.message));
			await goto(`/c/${cid}/invoices/${invoice.id}`);
		} catch (err) {
			toast(problemsText(err), 'err');
		} finally {
			busy = false;
		}
	}
	const kinds = $derived([
		{ value: 'direct', label: t('xp.kind.direct') },
		{ value: 'indirect', label: t('xp.kind.indirect') }
	]);
</script>

<section class="card stack tight">
	<div class="row between">
		<h2>{t('xp.title')}</h2>
		<span class="badge {done ? 'ok' : late ? 'danger' : 'warn'}">{t(done ? 'xp.status.evidenced' : late ? 'xp.status.overdue' : 'xp.status.open')}</span>
	</div>
	{#if deadline && !done}<p class="small {late ? 'err' : 'muted'}">{t(late ? 'xp.late' : 'xp.by', { date: date(deadline) })}</p>{/if}
	{#if ev}
		<dl class="kv small">
			{#if ev.exported_on}<dt>{t('xp.exported_on')}</dt><dd>{date(ev.exported_on)}</dd>{/if}
			{#if ev.customs_declaration}<dt>{t('xp.customs_declaration')}</dt><dd class="mono" dir="ltr">{ev.customs_declaration}</dd>{/if}
			{#if ev.transport_document}<dt>{t('xp.transport_document')}</dt><dd class="mono" dir="ltr">{ev.transport_document}</dd>{/if}
			{#if ev.official_evidence}<dt>{t('xp.official_evidence')}</dt><dd class="mono" dir="ltr">{ev.official_evidence}</dd>{/if}
			{#if ev.extension_until}<dt>{t('xp.extension_until')}</dt><dd>{date(ev.extension_until)}</dd>{/if}
		</dl>
	{:else}
		<p class="small muted">{t('xp.none')}</p>
	{/if}
	{#if canWrite()}
		<div class="row wrap">
			<button class="btn sm" onclick={edit}>{t(ev ? 'xp.edit' : 'xp.add')}</button>
			{#if late && inv.reissued_as}
				<a class="btn sm ghost" href="/c/{cid}/invoices/{inv.reissued_as}">{t('urs.open_charge')}</a>
			{:else if late}
				<button class="btn sm ghost" onclick={charge} disabled={busy}>{t('xp.charge')}</button>
			{/if}
		</div>
	{/if}
</section>

<Modal bind:open title={t('xp.title')}>
	<form class="stack" onsubmit={save} novalidate>
		<p class="small muted">{t('xp.intro')}</p>
		<Field id="xp-kind" label={t('xp.kind')} bind:value={form.kind} options={kinds} error={errors.kind} />
		<div class="grid c2">
			<Field id="xp-on" label={t('xp.exported_on')} type="date" bind:value={form.exported_on} optional error={errors.exported_on} />
			<Field id="xp-cd" field="customs_declaration" label={t('xp.customs_declaration')} bind:value={form.customs_declaration} optional dir="ltr" maxlength={100} error={errors.customs_declaration} />
			<Field id="xp-td" field="transport_document" label={t('xp.transport_document')} bind:value={form.transport_document} optional dir="ltr" maxlength={100} hint={t('xp.transport_hint')} error={errors.transport_document} />
			<Field id="xp-oe" field="official_evidence" label={t('xp.official_evidence')} bind:value={form.official_evidence} optional dir="ltr" maxlength={100} hint={t('xp.official_hint')} error={errors.official_evidence} />
			<Field id="xp-ext" label={t('xp.extension_until')} type="date" bind:value={form.extension_until} optional hint={t('xp.extension_hint')} error={errors.extension_until} />
		</div>
		<label class="check"><input type="checkbox" bind:checked={form.suspension} /><span>{t('xp.suspension')}</span></label>
		<Field id="xp-note" label={t('xp.note')} type="textarea" rows={2} bind:value={form.note} optional maxlength={1000} error={errors.note} />
		<p class="small" class:muted={!complete(form)}>{t(complete(form) ? 'xp.complete' : 'xp.incomplete')}</p>
		<div class="row end">
			<button type="button" class="btn" onclick={() => (open = false)}>{t('common.cancel')}</button>
			<button type="submit" class="btn primary" disabled={busy}>{t('common.save')}</button>
		</div>
	</form>
</Modal>

<style>
	.kv {
		margin: 0;
	}
	.kv dt {
		color: var(--muted);
	}
	.kv dd {
		margin: 2px 0 8px;
		overflow-wrap: anywhere;
	}
</style>
