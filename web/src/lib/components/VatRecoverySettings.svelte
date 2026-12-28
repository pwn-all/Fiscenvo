<script lang="ts">
	// Partial exemption, step by step: exempt supplies or not, an FTA-approved percentage, tax years that end early
	// and the actual use of a year, review (docs/TAX-FILING.md "Partial exemption"). Admins edit; everyone else reads
	// the status.
	import { decimalInput } from '#lib/calc.ts';
	import { onMount } from 'svelte';
	import { get, put } from '#lib/api.ts';
	import { fieldErrors, isAdmin, level, toast, toastError } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { date, money } from '#lib/format.ts';
	import { isDate } from '#lib/validators.ts';
	import type { ActualUseMethod, VatRecoverySettings, VatYearEndReason } from '#lib/types.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';
	import Picker from './Picker.svelte';
	import SetupCard from './SetupCard.svelte';
	import Stepper from './Stepper.svelte';

	let { cid }: { cid: string } = $props();

	const STEPS = ['vr.step_supplies', 'vr.step_approval', 'vr.step_years', 'vr.step_review'] as const;
	const REASONS: VatYearEndReason[] = ['deregistration', 'tax_group_joined', 'tax_group_left', 'business_transfer', 'fta'];
	const METHODS: ActualUseMethod[] = ['outputs', 'transaction_count', 'floorspace', 'sectoral'];
	let saved = $state<VatRecoverySettings | null>(null);
	let open = $state(false);
	let step = $state(1);
	let busy = $state(false);
	let errs = $state<Record<string, string>>({});
	let form = $state({ exempt: 'no', kind: 'none', reference: '', percent: '', from: '', until: '' });
	let years = $state<NonNullable<VatRecoverySettings['ecommerce']>>([]);
	let yearEnds = $state<VatRecoverySettings['year_ends']>([]);
	// The approvals before the one in the form, each with the days it held: a new one starts after them.
	let earlier = $state<NonNullable<VatRecoverySettings['earlier_special']>>([]);
	let actualUse = $state<{ year_end: string; method: ActualUseMethod; percent: string }[]>([]);

	function reset(s: VatRecoverySettings) {
		form = {
			exempt: s.exempt_supplies ? 'yes' : 'no',
			kind: s.special?.kind ?? 'none',
			reference: s.special?.reference ?? '',
			percent: s.special?.percent ?? '',
			from: s.special?.from ?? '',
			until: s.special?.until ?? ''
		};
		earlier = (s.earlier_special ?? []).map((x) => ({ ...x }));
		years = (s.ecommerce ?? []).map((y) => ({ ...y }));
		yearEnds = s.year_ends.map((y) => ({ ...y }));
		actualUse = s.actual_use.map((a) => ({ ...a, percent: a.percent ?? '' }));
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
		if (n === 3) {
			yearEnds.forEach((y, i) => {
				if (!isDate(y.date)) e[`year_ends.${i}.date`] = y.date ? 'invalid_date' : 'required';
			});
			if (form.exempt === 'yes')
				actualUse.forEach((a, i) => {
					if (!isDate(a.year_end)) e[`actual_use.${i}.year_end`] = a.year_end ? 'invalid_date' : 'required';
					if (a.percent.trim() ? !/^\d{1,3}$/.test(a.percent.trim()) || Number(a.percent) > 100 : a.method !== 'outputs') e[`actual_use.${i}.percent`] = a.percent.trim() ? 'out_of_range' : 'required';
				});
		}
		errs = e;
		return !Object.keys(e).length;
	}

	function next() {
		if (!check(step)) return;
		// Only taxable supplies: there is nothing to approve.
		step = form.exempt !== 'yes' && step === 1 ? 3 : step + 1;
	}

	function jump(n: number) {
		if (n < step || check(step)) step = n;
	}

	async function save() {
		busy = true;
		try {
			const body: VatRecoverySettings = {
				exempt_supplies: form.exempt === 'yes',
				ecommerce: years.map((y) => ({ ...y, taxable: decimalInput(y.taxable) })),
				special: special
					? { kind: form.kind as 'specified' | 'alternative', reference: form.reference.trim(), percent: form.percent.trim(), from: form.from, until: form.until || null }
					: null,
				earlier_special: earlier,
				year_ends: yearEnds,
				// Actual use only adjusts the recovery of a company with exempt supplies.
				actual_use: form.exempt === 'yes' ? actualUse.map((a) => ({ ...a, percent: a.percent.trim() || null })) : []
			};
			saved = await put<VatRecoverySettings>(`/api/companies/${cid}/tax-settings/recovery`, body);
			reset(saved);
			toast(t('vr.saved'));
			open = false;
			step = 1;
		} catch (e) {
			errs = fieldErrors(e);
			toastError(e);
			if (Object.keys(errs).some((k) => k.startsWith('ecommerce'))) step = 1;
			else if (Object.keys(errs).some((k) => k.startsWith('special.'))) step = 2;
			else if (Object.keys(errs).some((k) => k.startsWith('year_ends') || k.startsWith('actual_use'))) step = 3;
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
					<h3>{t('vg.online')}</h3>
					<p class="small muted">{t('vg.question')}</p>
					{#each years as y, i (i)}
						<fieldset class="stack tight">
							<div class="grid c2">
								<Field id="ec-date-{i}" type="date" label={t('vg.exceeded')} bind:value={y.exceeded_on} error={errs['ecommerce.exceeded_on']} />
								<Field id="ec-value-{i}" label={t('vg.amount')} inputmode="decimal" dir="ltr" bind:value={y.taxable} error={errs['ecommerce.taxable']} />
							</div>
							<label class="check"><input type="checkbox" bind:checked={y.qualifying} /><span>{t('vg.qualify')}</span></label>
							<div><button class="btn sm" type="button" onclick={() => years.splice(i, 1)}>{t('common.delete')}</button></div>
						</fieldset>
					{/each}
					<div><button type="button" class="btn" onclick={() => years.push({ exceeded_on: '', taxable: '', qualifying: false })}>{t('vg.year')}</button></div>
				{:else if step === 2}
					<Picker id="vr-kind" label={t('vr.q_special')} bind:value={form.kind} options={kindOptions} />
					{#if special}
						<div class="grid c2">
							<Field id="vr-ref" label={t('vr.reference')} bind:value={form.reference} dir="ltr" maxlength={100} error={errs['special.reference']} />
							<Field id="vr-pct" field="special.percent" label={t('vr.percent')} bind:value={form.percent} inputmode="numeric" dir="ltr" maxlength={3} error={errs['special.percent']} />
							<Field id="vr-from" label={t('vr.from')} type="date" bind:value={form.from} hint={t('vr.from_hint')} error={errs['special.from']} />
							<Field id="vr-until" label={t('vr.until')} type="date" bind:value={form.until} optional hint={t('vr.until_hint')} error={errs['special.until']} />
						</div>
						{#if saved?.special}<p class="small muted">{t('vr.renew_hint')}</p>{/if}
					{/if}
					{#if earlier.length}
						<h3>{t('vr.earlier')}</h3>
						{#each earlier as x, i (x.from)}
							<div class="row line">
								<span class="grow">{x.percent}% · {date(x.from)} – {x.until ? date(x.until) : ''} · <span dir="ltr">{x.reference}</span></span>
								<button type="button" class="btn ghost icon" aria-label={t('common.delete')} onclick={() => (earlier = earlier.filter((_, n) => n !== i))}><Icon name="trash" size={18} /></button>
							</div>
						{/each}
					{/if}
				{:else if step === 3}
					<p class="small muted">{t('vr.years_how')}</p>
					<h3>{t('vr.year_ends')}</h3>
					{#each yearEnds as y, i (i)}
						<div class="row line">
							<Field id="vr-ye-{i}" label={t('vr.year_end_date')} type="date" bind:value={y.date} error={errs[`year_ends.${i}.date`]} />
							<Field id="vr-yr-{i}" field={`year_ends.${i}.reason`} label={t('vr.year_end_reason')} bind:value={y.reason} options={REASONS.map((r) => ({ value: r, label: t(`vr.reason.${r}`) }))} error={errs[`year_ends.${i}.reason`]} />
							<button type="button" class="btn ghost icon" aria-label={t('common.delete')} onclick={() => (yearEnds = yearEnds.filter((_, n) => n !== i))}><Icon name="trash" size={18} /></button>
						</div>
					{/each}
					<div><button type="button" class="btn" onclick={() => yearEnds.push({ date: '', reason: 'deregistration' })}><Icon name="plus" size={18} />{t('vr.add_year_end')}</button></div>
					{#if form.exempt === 'yes'}
						<h3>{t('vr.au_title')}</h3>
						<p class="small muted">{t('vr.au_how')}</p>
						{#each actualUse as a, i (i)}
							<div class="row line">
								<Field id="vr-au-{i}" field={`actual_use.${i}.year_end`} label={t('vr.au_year_end')} type="date" bind:value={a.year_end} error={errs[`actual_use.${i}.year_end`]} />
								<Field id="vr-am-{i}" field={`actual_use.${i}.method`} label={t('vr.au_method')} bind:value={a.method} options={METHODS.map((m) => ({ value: m, label: t(`vr.au.${m}`) }))} error={errs[`actual_use.${i}.method`]} />
								<Field id="vr-ap-{i}" field={`actual_use.${i}.percent`} label={t('vr.au_percent')} bind:value={a.percent} inputmode="numeric" dir="ltr" maxlength={3} optional={a.method === 'outputs'} error={errs[`actual_use.${i}.percent`]} />
								<button type="button" class="btn ghost icon" aria-label={t('common.delete')} onclick={() => (actualUse = actualUse.filter((_, n) => n !== i))}><Icon name="trash" size={18} /></button>
							</div>
						{/each}
						<div><button type="button" class="btn" onclick={() => actualUse.push({ year_end: '', method: 'outputs', percent: '' })}><Icon name="plus" size={18} />{t('vr.au_add')}</button></div>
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
								<dd>{date(form.from)}{#if form.until}{' – '}{date(form.until)}{/if}</dd>
							{/if}
						{/if}
						{#each yearEnds as y, i (i)}
							<dt>{t('vr.year_ends')}</dt>
							<dd>{date(y.date)} · {t(`vr.reason.${y.reason}`)}</dd>
						{/each}
						{#if form.exempt === 'yes'}
							{#each actualUse as a, i (i)}
								<dt>{t('vr.au_title')}</dt>
								<dd>{date(a.year_end)} · {t(`vr.au.${a.method}`)}{#if a.percent.trim()}{' · '}{a.percent.trim()}%{/if}</dd>
							{/each}
						{/if}
						{#each years as y, i (i)}
							<dt>{t('vg.online')}</dt>
							<dd>{date(y.exceeded_on)} · {money(decimalInput(y.taxable))}{#if y.qualifying}{' · '}{t('vg.qualifying')}{/if}</dd>
						{/each}
					</dl>
				{/if}
				<div class="row end">
					{#if step > 1}<button type="button" class="btn" onclick={() => (step = form.exempt !== 'yes' && step === 3 ? 1 : step - 1)}>{t('common.back')}</button>{/if}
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
	h3 {
		margin: 0;
		font-size: 1rem;
	}
	.line {
		align-items: flex-end;
		flex-wrap: wrap;
	}
</style>
