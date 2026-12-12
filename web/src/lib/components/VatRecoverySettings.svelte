<script lang="ts">
	// Partial exemption, step by step: exempt supplies or not, an FTA-approved percentage, review
	// (docs/TAX-FILING.md "Partial exemption"). Admins edit; everyone else reads the status.
	import { onMount } from 'svelte';
	import { get, put } from '#lib/api.ts';
	import { fieldErrors, isAdmin, level, toast, toastError } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { date } from '#lib/format.ts';
	import { isDate } from '#lib/validators.ts';
	import type { VatRecoverySettings } from '#lib/types.ts';
	import Field from './Field.svelte';
	import Picker from './Picker.svelte';
	import SetupCard from './SetupCard.svelte';
	import Stepper from './Stepper.svelte';

	let { cid }: { cid: string } = $props();

	const STEPS = ['vr.step_supplies', 'vr.step_approval', 'vr.step_review'] as const;
	let saved = $state<VatRecoverySettings | null>(null);
	let open = $state(false);
	let step = $state(1);
	let busy = $state(false);
	let errs = $state<Record<string, string>>({});
	let form = $state({ exempt: 'no', kind: 'none', reference: '', percent: '', from: '', until: '' });

	function reset(s: VatRecoverySettings) {
		form = {
			exempt: s.exempt_supplies ? 'yes' : 'no',
			kind: s.special?.kind ?? 'none',
			reference: s.special?.reference ?? '',
			percent: s.special?.percent ?? '',
			from: s.special?.from ?? '',
			until: s.special?.until ?? ''
		};
	}

	onMount(async () => {
		try {
			saved = await get<VatRecoverySettings>(`/api/companies/${cid}/tax-settings/recovery`);
			reset(saved);
		} catch {
			saved = null; // without access to the tax area the card stays hidden
		}
	});

	const status = $derived(
		!saved
			? ''
			: saved.special
				? t('vr.status_special', { percent: saved.special.percent, from: date(saved.special.from), reference: saved.special.reference })
				: saved.exempt_supplies
					? t('vr.status_on')
					: t('vr.status_off')
	);
	const exemptOptions = $derived([
		{ value: 'no', label: t('vr.exempt_no') },
		{ value: 'yes', label: t('vr.exempt_yes') }
	]);
	const kindOptions = $derived([
		{ value: 'none', label: t('vr.special_none') },
		{ value: 'specified', label: t('vr.special_specified'), hint: t('vr.special_specified_hint') },
		{ value: 'alternative', label: t('vr.special_alternative'), hint: t('vr.special_alternative_hint') }
	]);
	const special = $derived(form.exempt === 'yes' && form.kind !== 'none');

	function check(n: number) {
		const e: Record<string, string> = {};
		if (n === 2 && special) {
			if (!form.reference.trim()) e['special.reference'] = 'required';
			if (!/^\d{1,3}$/.test(form.percent.trim()) || Number(form.percent) > 100) e['special.percent'] = 'out_of_range';
			if (!isDate(form.from)) e['special.from'] = form.from ? 'invalid_date' : 'required';
			else if (!form.from.endsWith('-01')) e['special.from'] = 'invalid';
			if (form.until && (!isDate(form.until) || form.until < form.from)) e['special.until'] = 'out_of_range';
		}
		errs = e;
		return !Object.keys(e).length;
	}

	function next() {
		if (!check(step)) return;
		// Only taxable supplies: there is nothing to approve.
		step = form.exempt === 'yes' ? step + 1 : STEPS.length;
	}

	function jump(n: number) {
		if (n < step || check(step)) step = n;
	}

	async function save() {
		busy = true;
		try {
			const body: VatRecoverySettings = {
				exempt_supplies: form.exempt === 'yes',
				special: special
					? { kind: form.kind as 'specified' | 'alternative', reference: form.reference.trim(), percent: form.percent.trim(), from: form.from, until: form.until || null }
					: null
			};
			saved = await put<VatRecoverySettings>(`/api/companies/${cid}/tax-settings/recovery`, body);
			reset(saved);
			toast(t('vr.saved'));
			open = false;
			step = 1;
		} catch (e) {
			errs = fieldErrors(e);
			toastError(e);
			if (Object.keys(errs).some((k) => k.startsWith('special.'))) step = 2;
		} finally {
			busy = false;
		}
	}
</script>

{#if saved}
	<SetupCard id="vat-recovery" icon="receipt" title={t('vr.title')} {status} done={saved.exempt_supplies} bind:open>
		{#if !isAdmin() || level('tax') !== 'full'}
			<p class="muted small">{status}</p>
		{:else}
			<Stepper steps={STEPS.map((k, i) => ({ label: t(k), done: i + 1 < step, disabled: form.exempt !== 'yes' && i === 1 }))} current={step} onpick={jump} />
			<form
				class="stack"
				novalidate
				onsubmit={(e) => {
					e.preventDefault();
					if (step < STEPS.length) next();
					else save();
				}}
			>
				{#if step === 1}
					<Picker id="vr-exempt" label={t('vr.q_exempt')} bind:value={form.exempt} options={exemptOptions} hint={t('vr.q_exempt_hint')} />
					<p class="small muted">{t('vr.how')}</p>
				{:else if step === 2}
					<Picker id="vr-kind" label={t('vr.q_special')} bind:value={form.kind} options={kindOptions} />
					{#if special}
						<div class="grid c2">
							<Field id="vr-ref" label={t('vr.reference')} bind:value={form.reference} dir="ltr" maxlength={100} error={errs['special.reference']} />
							<Field id="vr-pct" label={t('vr.percent')} bind:value={form.percent} inputmode="numeric" dir="ltr" maxlength={3} error={errs['special.percent']} />
							<Field id="vr-from" label={t('vr.from')} type="date" bind:value={form.from} hint={t('vr.from_hint')} error={errs['special.from']} />
							<Field id="vr-until" label={t('vr.until')} type="date" bind:value={form.until} optional hint={t('vr.until_hint')} error={errs['special.until']} />
						</div>
					{/if}
				{:else}
					<dl class="review">
						<dt>{t('vr.q_exempt')}</dt>
						<dd>{form.exempt === 'yes' ? t('vr.exempt_yes') : t('vr.exempt_no')}</dd>
						{#if form.exempt === 'yes'}
							<dt>{t('vr.q_special')}</dt>
							<dd>{kindOptions.find((o) => o.value === form.kind)?.label}</dd>
							{#if special}
								<dt>{t('vr.reference')}</dt>
								<dd class="mono" dir="ltr">{form.reference}</dd>
								<dt>{t('vr.percent')}</dt>
								<dd>{form.percent}%</dd>
								<dt>{t('vr.from')}</dt>
								<dd>{date(form.from)}{#if form.until} – {date(form.until)}{/if}</dd>
							{/if}
						{/if}
					</dl>
				{/if}
				<div class="row end">
					{#if step > 1}<button type="button" class="btn" onclick={() => (step = form.exempt === 'yes' ? step - 1 : 1)}>{t('common.back')}</button>{/if}
					<button type="submit" class="btn primary" disabled={busy}>{step < STEPS.length ? t('common.next') : busy ? t('common.loading') : t('common.save')}</button>
				</div>
			</form>
		{/if}
	</SetupCard>
{/if}

<style>
	.review {
		display: grid;
		grid-template-columns: minmax(0, 1fr) minmax(0, 1.4fr);
		gap: var(--s1) var(--s2);
		margin: 0;
	}
	.review dt {
		color: var(--muted);
	}
	.review dd {
		margin: 0;
	}
</style>
