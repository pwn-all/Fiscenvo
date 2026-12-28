<script lang="ts">
	// The checks of one purchase before its input tax is deducted (FTA Decision 13/2026 Art. 4 and 6; docs/SUPPLIERS.md
	// "Verification"): whether it needs them, whether its supplier's check covers it, and the supply's own checklist.
	// Never blocks the purchase: the VAT return warns about input tax that is not verified.
	import { untrack } from 'svelte';
	import { get, put } from '#lib/api.ts';
	import { latest } from '#lib/latest.ts';
	import { canWrite, errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { dateTime, money } from '#lib/format.ts';
	import { ibanOutcome, type PurchaseVerification, type SupplyCheck } from '#lib/suppliers.ts';
	import type { Expense } from '#lib/types.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';
	import Picker from './Picker.svelte';

	let { cid, expense }: { cid: string; expense: Expense } = $props();

	let v = $state<PurchaseVerification | null>(null);
	let error = $state('');
	let busy = $state(false);
	let errs = $state<Record<string, string>>({});
	let kind = $state<'goods' | 'services'>('services');
	const empty = (): SupplyCheck => ({ commercial_reason: '', unusual_payment: false, payment_explanation: '', cash: false, cash_reason: '', market_price: false, licensed_activity: false, goods_origin: null, intermediary: false, intermediary_explanation: '', notes: '' });
	let form = $state<SupplyCheck>(empty());

	function reset(x: PurchaseVerification) {
		const c = x.supply_check;
		form = c ? { ...empty(), ...c } : { ...empty(), unusual_payment: x.facts.foreign_account, cash: x.facts.cash };
		for (const k of ['commercial_reason', 'payment_explanation', 'cash_reason', 'intermediary_explanation', 'notes'] as const) form[k] ??= '';
		kind = c?.goods_origin === null || c?.goods_origin === undefined ? 'services' : 'goods';
	}

	const last = latest();
	$effect(() => {
		const path = `/api/companies/${cid}/expenses/${expense.id}/verification`;
		untrack(async () => {
			try {
				v = await last(get<PurchaseVerification>(path));
				reset(v);
			} catch (e) {
				error = errorText(e);
			}
		});
	});

	async function save(e: SubmitEvent) {
		e.preventDefault();
		const text = (s: string | null | undefined) => s?.trim() || null;
		const x = $state.snapshot(form);
		errs = {};
		if (!text(x.commercial_reason)) errs.commercial_reason = 'required';
		if ((x.unusual_payment || v?.facts.foreign_account) && !text(x.payment_explanation)) errs.payment_explanation = 'required';
		if ((x.cash || v?.facts.cash) && !text(x.cash_reason)) errs.cash_reason = 'required';
		if (x.intermediary && !text(x.intermediary_explanation)) errs.intermediary_explanation = 'required';
		if (Object.keys(errs).length) return;
		busy = true;
		try {
			v = await put<PurchaseVerification>(`/api/companies/${cid}/expenses/${expense.id}/verification`, {
				commercial_reason: text(x.commercial_reason),
				unusual_payment: x.unusual_payment,
				payment_explanation: text(x.payment_explanation),
				cash: x.cash,
				cash_reason: text(x.cash_reason),
				market_price: x.market_price,
				licensed_activity: x.licensed_activity,
				goods_origin: kind === 'goods' ? !!x.goods_origin : null,
				intermediary: x.intermediary,
				intermediary_explanation: text(x.intermediary_explanation),
				notes: text(x.notes)
			});
			reset(v);
			toast(t('vf.supply_saved'));
		} catch (err) {
			errs = fieldErrors(err);
			if (!Object.keys(errs).length) toastError(err);
		} finally {
			busy = false;
		}
	}

	const write = $derived(canWrite() && !expense.reversal);
	const needed = $derived(!!v && v.need !== 'none');
</script>

{#if error}
	<p class="small err" role="alert">{error}</p>
{:else if v}
	<details class="card supply" open={v.at_risk || !!v.supplier?.iban_check?.warn}>
		<summary class="row wrap">
			<Icon name="shield" size={18} />
			<span class="strong grow">{t('vf.supply_title')}</span>
			{#if !needed}
				<span class="badge">{t('vf.not_needed')}</span>
			{:else if v.supplier_ok && v.supply_ok}
				<span class="badge ok">{t('vf.verified')}</span>
			{:else}
				<span class="badge warn">{t('vf.to_verify')}</span>
			{/if}
		</summary>
		<div class="stack tight body">
			<p class="small">{t(`vf.reason.${v.reason}`)}</p>
			{#if v.reason === 'small_supply' || needed}
				<p class="small muted">{t('vf.volumes', { v1: money(v.previous), v2: money(String(Math.max(Number(v.next), Number(v.expected ?? 0)))) })}</p>
			{/if}
			{#if needed}
				<ul class="small status">
					<li>
						<span class="badge {v.supplier_ok ? 'ok' : 'warn'}">{v.supplier_ok ? t('common.yes') : t('common.no')}</span>
						{t(v.need === 'enhanced' ? 'vf.supplier_enhanced' : 'vf.supplier_standard')}
						{#if !v.supplier_ok}
							{#if v.supplier}<a href="/c/{cid}/suppliers/{v.supplier.id}">{t('vf.open_supplier')}: {v.supplier.name}</a>{:else}<span class="muted">{t('vf.no_profile')}</span>{/if}
						{/if}
					</li>
					<li><span class="badge {v.supply_ok ? 'ok' : 'warn'}">{v.supply_ok ? t('common.yes') : t('common.no')}</span> {t('vf.supply_checked')}</li>
				</ul>
				{#if v.at_risk && Number(v.vat)}<p class="alert warn small">{t('vf.vat_at_risk', { amount: money(v.vat) })}</p>{/if}
			{/if}
			{#if v.supplier?.iban_check?.warn}
				<p class="alert warn small">
					{t('ibc.purchase_warn', { result: t(`ibc.result.${ibanOutcome(v.supplier.iban_check).key}`), date: dateTime(v.supplier.iban_check.checked_at) })}
					<a href="/c/{cid}/suppliers/{v.supplier.id}">{t('vf.open_supplier')}</a>
				</p>
			{/if}
			{#if needed || v.supply_check}
				<form class="stack tight" onsubmit={save} novalidate>
					<fieldset class="stack tight" disabled={!write}>
						<Field id="sc-reason" label={t('vf.commercial_reason')} type="textarea" rows={2} bind:value={form.commercial_reason as string} hint={t('vf.commercial_reason_hint')} error={errs.commercial_reason} />
						<label class="check"><input type="checkbox" bind:checked={form.market_price} /><span>{t('vf.market_price_q')}</span></label>
						<label class="check"><input type="checkbox" bind:checked={form.licensed_activity} /><span>{t('vf.licensed_activity_q')}</span></label>
						<Picker id="sc-kind" label={t('vf.kind')} bind:value={kind} options={[{ value: 'services', label: t('vf.kind.services') }, { value: 'goods', label: t('vf.kind.goods') }]} />
						{#if kind === 'goods'}
							<label class="check"><input type="checkbox" checked={!!form.goods_origin} onchange={(e) => (form.goods_origin = e.currentTarget.checked)} /><span>{t('vf.goods_origin_q')}</span></label>
						{/if}
						<label class="check"><input type="checkbox" bind:checked={form.unusual_payment} /><span>{t('vf.unusual_payment_q')}</span></label>
						{#if v.facts.foreign_account}<p class="small muted">{t('vf.foreign_account')}</p>{/if}
						{#if form.unusual_payment || v.facts.foreign_account}
							<Field id="sc-pay" label={t('vf.payment_explanation')} type="textarea" rows={2} bind:value={form.payment_explanation as string} error={errs.payment_explanation} />
						{/if}
						<label class="check"><input type="checkbox" bind:checked={form.cash} /><span>{t('vf.cash_q')}</span></label>
						{#if form.cash || v.facts.cash}
							<Field id="sc-cash" label={t('vf.cash_reason')} type="textarea" rows={2} bind:value={form.cash_reason as string} hint={v.facts.cash ? t('vf.cash_known') : undefined} error={errs.cash_reason} />
						{/if}
						<label class="check"><input type="checkbox" bind:checked={form.intermediary} /><span>{t('vf.intermediary_q')}</span></label>
						{#if form.intermediary}
							<Field id="sc-mid" field="intermediary_explanation" label={t('vf.intermediary_explanation')} type="textarea" rows={2} bind:value={form.intermediary_explanation as string} error={errs.intermediary_explanation} />
						{/if}
						<Field id="sc-notes" label={t('vf.notes')} type="textarea" rows={2} bind:value={form.notes as string} optional />
					</fieldset>
					<div class="row between wrap">
						<span class="small muted">{#if v.supply_check?.by_name}{t('vf.recorded_by', { name: v.supply_check.by_name, date: dateTime(v.supply_check.at ?? '') })}{/if}</span>
						{#if write}<button type="submit" class="btn primary" disabled={busy}>{busy ? t('common.loading') : t('vf.supply_save')}</button>{/if}
					</div>
				</form>
			{/if}
		</div>
	</details>
{/if}

<style>
	summary {
		cursor: pointer;
		gap: 8px;
		align-items: center;
	}
	.wrap {
		flex-wrap: wrap;
	}
	.body {
		margin-block-start: var(--s2);
	}
	.status {
		list-style: none;
		margin: 0;
		padding: 0;
		display: grid;
		gap: 6px;
	}
	fieldset {
		border: 0;
		margin: 0;
		padding: 0;
		min-inline-size: 0;
	}
	.err {
		color: var(--danger);
	}
</style>
