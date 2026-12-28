<script lang="ts">
	// Corporate Tax computation for one Tax Period, step by step (rules: docs/CORPORATE-TAX.md).
	// Toggles (basis, relief, continuity) save at once through `onchange`; amounts use the Save button.
	import { onMount } from 'svelte';
	import { get } from '#lib/api.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money } from '#lib/format.ts';
	import { AUDIT_OPINIONS, CT_ADD_BACKS, CT_ADJUSTMENTS, type CtFigures, type CtInputs, type CtProfile } from '#lib/types.ts';
	import { ctExemptionAdjustment, PARTICIPATION_KINDS, type Participation } from '#lib/ct.ts';
	import Field from './Field.svelte';
	import CountrySelect from './CountrySelect.svelte';
	import Icon from './Icon.svelte';

	let {
		cid,
		ct,
		editable,
		adj = $bindable(),
		adjErrors,
		inputs = $bindable(),
		sbr = $bindable(),
		onchange
	}: {
		cid: string;
		ct: CtFigures;
		editable: boolean;
		adj: Record<string, string>;
		adjErrors: Record<string, string>;
		inputs: CtInputs;
		sbr: boolean;
		onchange: () => void;
	} = $props();

	const LIMIT = 3_000_000;
	const overLimit = $derived(Number(ct.revenue_cash) > LIMIT);
	const autoAddBacks = $derived(
		CT_ADD_BACKS.filter((k) => !['connected_excess', 'pension_excess', 'interest_specific', 'exempt_income_costs', 'other'].includes(k) && Number(ct.add_backs[k] ?? 0) !== 0)
	);
	// The single foreign tax amount of returns before sources: shown only while a return still holds one.
	const adjustments = $derived(CT_ADJUSTMENTS.filter((k) => (!k.startsWith('qfzp_') || ct.qfzp?.tax != null) && (k !== 'foreign_tax_credit' || (!editable && Number(adj[k] ?? 0) !== 0)) && (k !== 'connected_excess_purchases' || Number(adj.connected_excess || 0) !== 0 || !!adj[k])));

	// The profile's participations, for the income lines of this return.
	let held = $state<Participation[]>([]);
	onMount(() => {
		get<CtProfile>(`/api/companies/${cid}/ct-profile`).then((p) => (held = p.participations ?? []), () => {});
	});
	const dividends = $derived(ctExemptionAdjustment(ct.tax_summary, 'uae_dividends', ct.exempt_income));
	const participations = $derived(ctExemptionAdjustment(ct.tax_summary, 'participations', ct.participations?.exempt));
	const tpDecrease = $derived(ct.transfer_pricing?.applied?.downward ?? ct.transfer_pricing?.downward ?? '0');
	const sources = $derived(inputs.foreign_tax ?? []);
	const lines = $derived(inputs.participation_income ?? []);
	const credit = (i: number) => ct.foreign_credits?.[i];
	const result = (i: number) => ct.participations?.lines[i];
	const reason = $derived(ct.warnings.find((w) => ['period_before_ct', 'natural_person_below_threshold', 'exempt_person'].includes(w)));

	// A QFZP's own figure is for the income taxed at 9%: its excluded revenue's (Cabinet Decision 100/2023 Art. 3(1)(d)).
	const adjLabel = (k: string) => (k === 'qfzp_non_qualifying_income' ? t('ct.adj_qfzp_excluded_income') : k === 'connected_excess_purchases' ? t('ctx.excess_purchases') : tc('ct.adj', k));

	function setBasis(b: 'accrual' | 'cash') {
		if (!editable || inputs.basis === b) return;
		inputs.basis = b;
		onchange();
	}
</script>

<section class="card stack ctc">
	<div class="card-title">
		<h2>{t('ct.title')}</h2>
		<a class="small" href="/c/{cid}/accounting?tab=reports">{t('ct.open_pl')}</a>
	</div>

	{#if ct.registration_waiver_by}
		<p class="small">{t('ctx.registration_waiver', { date: date(ct.registration_waiver_by) })}</p>
	{/if}
	{#if !ct.taxable_person && reason}
		<div class="alert">{tc('ct.not_taxable', reason)}</div>
	{/if}

	<!-- An Exempt Person's period has no computation: only what it must still keep and file. -->
	{#if reason !== 'exempt_person'}
		<div class="step">
			<span class="label">{t('ct.basis')}</span>
			<div class="tabs seg" role="tablist" aria-label={t('ct.basis')}>
				{#each ['accrual', 'cash'] as const as b (b)}
					<button role="tab" aria-selected={(inputs.basis ?? 'accrual') === b} disabled={!editable || (b === 'cash' && ct.basis_from_group)} onclick={() => setBasis(b)}>{tc('ct.basis', b)}</button>
				{/each}
			</div>
			<p class="small muted">{(inputs.basis ?? 'accrual') === 'cash' ? t('ct.basis_cash_hint') : t('ct.basis_accrual_hint')}</p>
			<p class="small">
				{t('ct.cash_revenue', { amount: money(ct.revenue_cash) })} ·
				<span class:over={overLimit}>{overLimit ? t('ct.cash_over') : t('ct.cash_ok')}</span>
			</p>
			{#if (inputs.basis ?? 'accrual') === 'cash' && overLimit}
				<label class="check"><input type="checkbox" bind:checked={inputs.cash_basis_approved} disabled={!editable} onchange={onchange} /><span>{t('ct.cash_approved')}</span></label>
			{/if}
			{#if ct.basis_change}
				<p class="small">{t('ct.basis_change_hint', { basis: tc('ct.basis', ct.basis_change.from) })}</p>
				{#if ct.basis_change.approval_required}
					<label class="check"><input type="checkbox" bind:checked={inputs.basis_change_approved} disabled={!editable} onchange={onchange} /><span>{t('ct.basis_change_approved')}</span></label>
				{/if}
			{/if}
			{#if ct.basis_from_group}<p class="small">{t('chk.ct_cash_basis_after_group')}</p>
			{:else if ct.basis !== (inputs.basis ?? 'accrual')}<div class="alert warn">{t('ct.basis_forced')}</div>{/if}
		</div>

		<dl class="ct">
			{#if ct.tp_revenue_adjustment}<dt>{t('ctx.market_threshold')}</dt><dd class="num">{money(ct.revenue)}</dd>{/if}
			<dt>{t('ct.pnl_revenue')}</dt><dd class="num">{money(ct.pnl.revenue)}</dd>
			<dt>{t('ct.pnl_cost_of_sales')}</dt><dd class="num">− {money(ct.pnl.cost_of_sales)}</dd>
			<dt>{t('ct.pnl_operating')}</dt><dd class="num">− {money(ct.pnl.operating_expenses)}</dd>
			<dt>{t('ct.pnl_other_income')}</dt><dd class="num">{money(ct.pnl.other_income)}</dd>
			<dt class="strong">{t('ct.accounting_profit')}</dt><dd class="num strong">{money(ct.accounting_profit)}</dd>
		</dl>

		<h3>{t('ct.adjustments')}</h3>
		{#if autoAddBacks.length}
			<dl class="ct">
				{#each autoAddBacks as k (k)}<dt>{tc('ct.ab', k)}</dt><dd class="num">+ {money(ct.add_backs[k])}</dd>{/each}
			</dl>
		{:else}
			<p class="small muted">{t('ct.no_add_backs')}</p>
		{/if}
		{#if Number(ct.add_backs.staff_entertainment) > 0}
			<p class="small muted">{t('ct.staff_entertainment', { amount: money(ct.add_backs.staff_entertainment) })}</p>
		{/if}
		{#if Number(ct.connected_persons_paid) > 0}
			<p class="small muted">{t('ct.connected_paid', { amount: money(ct.connected_persons_paid) })}</p>
		{/if}
		{#if ct.qfzp?.tax != null && editable}
			<p class="small muted">{t('ct.qfzp_allocation_hint')}</p>
		{/if}
		<div class="grid c2">
			{#each adjustments as k (k)}
				{#if editable}
					<Field id="ct-{k}" label={adjLabel(k)} bind:value={adj[k]} inputmode="decimal" dir="ltr" error={adjErrors[k]} optional />
				{:else if Number(adj[k] ?? 0) !== 0 || ((k.startsWith('qfzp_') || k === 'connected_excess_purchases') && adj[k] != null)}
					<div class="stack tight"><span class="label">{adjLabel(k)}</span><span class="num">{money(adj[k])}</span></div>
				{/if}
			{/each}
		</div>
		{#if held.length || lines.length}
			<h3>{t('ctx.part_income')}</h3>
			<p class="small muted">{t('ctx.part_income_hint')}</p>
			{#each lines as l, i (i)}
				<div class="row line">
					<Field id="ctp-pi-p-{i}" label={t('ctx.part_name')} bind:value={l.participation} options={[{ value: '', label: '—' }, ...held.map((p) => ({ value: p.id ?? '', label: p.name }))]} disabled={!editable} error={adjErrors[`ct.participation_income.${i}.participation`]} />
					<Field id="ctp-pi-k-{i}" label={t('ctx.part_kind')} bind:value={l.kind} options={[{ value: '', label: '—' }, ...PARTICIPATION_KINDS.map((k) => ({ value: k, label: tc('ctx.part_kind', k) }))]} disabled={!editable} error={adjErrors[`ct.participation_income.${i}.kind`]} />
					<Field id="ctp-pi-d-{i}" label={t('ctx.part_date')} type="date" bind:value={l.date} readonly={!editable} error={adjErrors[`ct.participation_income.${i}.date`]} />
					<Field id="ctp-pi-a-{i}" label={t('ctx.part_amount')} bind:value={l.amount} inputmode="decimal" dir="ltr" readonly={!editable} error={adjErrors[`ct.participation_income.${i}.amount`]} />
					{#if l.issuer_deduction || (l.kind === 'dividend' && held.find((p) => p.id === l.participation)?.country !== 'AE')}
						<Field id="ctp-pi-ded-{i}" label={t('ctx.part_deductible')} bind:value={l.issuer_deduction} inputmode="decimal" dir="ltr" readonly={!editable} optional error={adjErrors[`ct.participation_income.${i}.issuer_deduction`]} />
					{/if}
					{#if editable}<button type="button" class="btn ghost icon" aria-label={t('common.delete')} onclick={() => (inputs.participation_income = lines.filter((_, j) => j !== i))}><Icon name="trash" size={18} /></button>{/if}
				</div>
				{#if result(i)}
					<p class="small {result(i)!.exempt ? 'ok' : 'over'}">{#if result(i)!.exempt_portion}{money(result(i)!.exempt_portion)}{' · '}{/if}{result(i)!.exempt ? t('ctx.part_exempt', { basis: tc('ctx.part_basis', result(i)!.reason) }) : t('ctx.part_taxed', { reason: tc('ctx.part_fail', result(i)!.reason) })}</p>
					{#if result(i)!.recaptured}<p class="small">{t('ctx.part_recaptured', { amount: money(result(i)!.recaptured) })}</p>{/if}
					{#if result(i)!.election}<p class="small">{t(result(i)!.exempt ? 'ctx.part_election_exempt' : 'ctx.part_election_other')}</p>{/if}
				{/if}
			{/each}
			{#if editable && held.length}
				<div><button type="button" class="btn sm" onclick={() => (inputs.participation_income = [...lines, { participation: '', kind: '', date: '', amount: '' }])}><Icon name="plus" size={16} />{t('ctx.part_income_add')}</button></div>
			{/if}
		{/if}

		<dl class="ct">
			{#if ct.basis_change}<dt>{t('ct.basis_change')}</dt><dd class="num">{money(ct.basis_change.adjustment)}</dd>{/if}
			<dt>{t('ct.total_add_backs')}</dt><dd class="num">+ {money(ct.add_backs.total)}</dd>
			{#if dividends !== '0.00'}<dt>{tc('ct.adj', 'exempt_income')}</dt><dd class="num">{money(dividends)}</dd>{/if}
			{#if participations !== '0.00'}<dt>{t('ctx.part_exempt_total')}</dt><dd class="num">{money(participations)}</dd>{/if}
			{#if ct.realisation && Number(ct.realisation.unrealised)}<dt>{t('ctx.realisation_line')}</dt><dd class="num">− {money(ct.realisation.unrealised)}</dd>{/if}
			{#if Number(tpDecrease)}<dt>{t('ctx.tp_downward_line')}</dt><dd class="num">− {money(tpDecrease)}</dd>{/if}
			{#if Number(ct.other_deductions)}<dt>{tc('ct.adj', 'other_deductions')}</dt><dd class="num">− {money(ct.other_deductions)}</dd>{/if}
			{#if ct.interest_cap && Number(ct.interest_cap.adjustment)}<dt>{t('ctx.interest_line')}</dt><dd class="num">{Number(ct.interest_cap.adjustment) > 0 ? '+' : '−'} {money(String(Math.abs(Number(ct.interest_cap.adjustment))))}</dd>{/if}
			{#if ct.qfzp?.qualifying_income}
				<dt>{t('ct.qualifying_result')}</dt><dd class="num">{money(ct.qfzp.qualifying_income)}</dd>
			{/if}
			<dt class="strong">{t('ct.income_before_losses')}</dt><dd class="num strong">{money(ct.income_before_losses)}</dd>
		</dl>

		{#if ct.interest && (Number(ct.interest.expense) || Number(ct.interest.income))}
			<h3>{t('ct.interest')}</h3>
			<dl class="ct">
				<dt>{t('ct.interest_expense')}</dt><dd class="num">{money(ct.interest.expense)}</dd>
				<dt>{t('ct.interest_income')}</dt><dd class="num">− {money(ct.interest.income)}</dd>
				{#if Number(ct.add_backs.interest_specific)}<dt>{t('ct.interest_specific')}</dt><dd class="num">− {money(ct.add_backs.interest_specific)}</dd>{/if}
				<dt class="strong">{t('ct.interest_net')}</dt><dd class="num strong">{money(ct.interest.net)}</dd>
			</dl>
			<p class="small muted">{ct.interest.excluded ? t('ct.interest_excluded') : t('ct.interest_hint')}</p>
		{/if}
		{#if ct.interest_cap}
			{@const c = ct.interest_cap}
			<h3>{t('ctx.cap_title')}</h3>
			<dl class="ct">
				<dt>{t('ctx.cap_net')}</dt><dd class="num">{money(c.net)}</dd>
				{#if Number(c.brought_forward)}<dt class="muted">{t('ctx.cap_brought')}</dt><dd class="num muted">{money(c.brought_forward)}</dd>{/if}
				<dt>{t('ctx.cap_ebitda')}</dt><dd class="num">{money(c.ebitda)}</dd>
				<dt>{t('ctx.cap_limit')}</dt><dd class="num">{money(c.limit)}</dd>
				<dt>{t('ctx.cap_deductible')}</dt><dd class="num">{money(c.deductible)}</dd>
				{#if Number(c.disallowed)}<dt>{t('ctx.cap_disallowed')}</dt><dd class="num over">{money(c.disallowed)}</dd>{/if}
				{#if Number(c.brought_forward_used)}<dt>{t('ctx.cap_used')}</dt><dd class="num">{money(c.brought_forward_used)}</dd>{/if}
				{#if Number(c.expired)}<dt>{t('ctx.cap_expired')}</dt><dd class="num over">{money(c.expired)}</dd>{/if}
				<dt>{t('ctx.cap_carried')}</dt><dd class="num">{money(c.carried_forward)}</dd>
			</dl>
			<p class="small muted">{c.applies ? t('ctx.cap_applies') : t('ctx.cap_within')}</p>
		{/if}

		<h3>{t('ct.losses')}</h3>
		<dl class="ct">
			<dt>{t('ct.loss.available')}</dt><dd class="num">{money(ct.losses.available)}</dd>
			{#if Number(ct.losses.used)}<dt>{t('ct.loss.used')}</dt><dd class="num">− {money(ct.losses.used)}</dd>{/if}
			{#if Number(ct.losses.created)}<dt>{t('ct.loss.created')}</dt><dd class="num">{money(ct.losses.created)}</dd>{/if}
			{#if Number(ct.losses.forfeited)}<dt>{t('ct.loss.forfeited')}</dt><dd class="num over">{money(ct.losses.forfeited)}</dd>{/if}
			{#if ct.loss_transfers}
				{#if Number(ct.loss_transfers.received_used)}<dt>{t('ctx.lt_received')}</dt><dd class="num">− {money(ct.loss_transfers.received_used)}</dd>{/if}
				{#if Number(ct.loss_transfers.received_unused)}<dt>{t('ctx.lt_unused')}</dt><dd class="num over">{money(ct.loss_transfers.received_unused)}</dd>{/if}
				{#if Number(ct.loss_transfers.transferred)}<dt>{t('ctx.lt_transferred')}</dt><dd class="num">{money(ct.loss_transfers.transferred)}</dd>{/if}
			{/if}
			<dt>{t('ct.loss.carried_forward')}</dt><dd class="num">{money(ct.losses.carried_forward)}</dd>
		</dl>
		{#if ct.loss_transfers}
			<ul class="small plain">
				{#each ct.loss_transfers.lines as x, i (i)}
					<li>{x.direction === 'in' ? t('ctx.lt_from', { name: x.name, amount: money(x.amount) }) : t('ctx.lt_to', { name: x.name, amount: money(x.amount) })}{#if x.trn}{' · '}<bdi>{x.trn}</bdi>{/if}</li>
				{/each}
			</ul>
		{/if}
		{#if ct.loss_continuity?.listed}
			<p class="small muted">{t('ctx.listed_continuity')}</p>
		{:else if ct.entity !== 'natural_person'}
			<label class="check">
				<input type="checkbox" checked={inputs.loss_continuity ?? ct.loss_continuity?.holds ?? true} disabled={!editable} onchange={(e) => ((inputs.loss_continuity = e.currentTarget.checked), onchange())} />
				<span>{t('ct.continuity')}</span>
			</label>
			{#if inputs.loss_continuity == null && ct.loss_continuity?.register}
				<p class="small muted">{t(ct.loss_continuity.holds ? 'reg.ct_kept' : 'reg.ct_changed')}</p>
			{/if}
		{/if}

		<h3>{t('ct.sbr')}</h3>
		{#if ct.mne_member}
			<Field id="ct-mne-prior" label={t('ctx.mne_prior')} hint={t('ctx.mne_prior_hint')} bind:value={inputs.mne_prior_revenue as string} error={adjErrors['ct.mne_prior_revenue']} inputmode="decimal" dir="ltr" readonly={!editable} />
		{/if}
		{#if ct.sbr_eligible}
			<div class="alert">{t('ct.sbr_eligible')}</div>
			<label class="check"><input type="checkbox" bind:checked={sbr} disabled={!editable} onchange={onchange} /><span>{t('ct.sbr_elect')}</span></label>
			{#if ct.tax_without_sbr !== null}<p class="small">{t('ct.sbr_compare', { amount: money(ct.tax_without_sbr) })}</p>{/if}
		{:else}
			<p class="small muted">{t('ct.sbr_blocked')} {ct.sbr_blockers.map((b) => tc('ct.sbrb', b)).join(' · ')}</p>
		{/if}

		{#if ct.entity === 'natural_person' && editable}
			<Field id="ct-turnover" label={t('ct.turnover')} hint={t('ct.turnover_hint') + ' ' + t('ctx.turnover_market')} bind:value={inputs.turnover as string} error={adjErrors['ct.turnover']} inputmode="decimal" dir="ltr" />
		{/if}

		<h3>{t('ctx.ftc_title')}</h3>
		{#if editable && Number(adj.foreign_tax_credit ?? 0) > 0}
			<p class="alert warn">{t('ctx.ftc_previous', { amount: money(adj.foreign_tax_credit) })}</p>
		{/if}
		<p class="small muted">{t('ctx.ftc_hint')}</p>
		{#each sources as x, i (i)}
			<div class="row line">
				<CountrySelect id="ftc-c-{i}" label={t('ctx.ftc_country')} bind:value={x.country} disabled={!editable} error={adjErrors[`ct.foreign_tax.${i}.country`]} />
				<Field id="ftc-i-{i}" label={t('ctx.ftc_income')} bind:value={x.income as string} inputmode="decimal" dir="ltr" readonly={!editable} error={adjErrors[`ct.foreign_tax.${i}.income`]} />
				<Field id="ftc-t-{i}" label={t('ctx.ftc_paid')} bind:value={x.tax_paid} inputmode="decimal" dir="ltr" readonly={!editable} error={adjErrors[`ct.foreign_tax.${i}.tax_paid`]} />
				<Field id="ftc-e-{i}" label={t('ctx.ftc_evidence')} bind:value={x.evidence as string} optional maxlength={200} readonly={!editable} />
				{#if editable}<button type="button" class="btn ghost icon" aria-label={t('common.delete')} onclick={() => (inputs.foreign_tax = sources.filter((_, j) => j !== i))}><Icon name="trash" size={18} /></button>{/if}
			</div>
			{#if credit(i)}<p class="small muted">{t('ctx.ftc_credit', { attributable: money(credit(i)!.attributable), credit: money(credit(i)!.credit) })}{#if credit(i)!.unused != null}{' · '}{t('ctx.ftc_unused', { amount: money(credit(i)!.unused!) })}{/if}</p>{/if}
		{/each}
		{#if editable}
			<div><button type="button" class="btn sm" onclick={() => (inputs.foreign_tax = [...sources, { country: '', income: '', tax_paid: '', evidence: '' }])}><Icon name="plus" size={16} />{t('ctx.ftc_add')}</button></div>
		{/if}

		<h3>{t('ctx.audit_title')}</h3>
		<div class="yn" role="radiogroup" aria-label={t('ctx.audited')}>
			<span>{t('ctx.audited')}</span>
			<span class="row">
				<label class="check"><input type="radio" name="ct-audited" checked={inputs.audited === true} disabled={!editable} onchange={() => (inputs.audited = true)} /><span>{t('common.yes')}</span></label>
				<label class="check"><input type="radio" name="ct-audited" checked={inputs.audited === false} disabled={!editable} onchange={() => (inputs.audited = false)} /><span>{t('common.no')}</span></label>
			</span>
		</div>
		{#if inputs.audited}
			<div class="grid c2">
				<Field id="ct-opinion" label={t('ctx.audit_opinion')} bind:value={inputs.audit_opinion as string} options={[{ value: '', label: '—' }, ...AUDIT_OPINIONS.map((o) => ({ value: o, label: tc('ctx.opinion', o) }))]} disabled={!editable} />
				<Field id="ct-auditor" label={t('ctx.auditor')} bind:value={inputs.auditor as string} optional maxlength={200} readonly={!editable} />
			</div>
		{/if}

		<dl class="ct result">
			<dt>{t('ct.taxable_income')}</dt><dd class="num">{money(ct.taxable_income)}</dd>
			{#if ct.qfzp?.tax == null}<dt>{t('ct.zero_rate_band')}</dt><dd class="num">{money(ct.zero_rate_band)}</dd>{/if}
			<dt>{ct.qfzp?.tax != null ? t('qz.tax') : t('ct.tax_due')}</dt><dd class="num">{money(ct.tax_due)}</dd>
			{#if Number(ct.foreign_tax_credit)}<dt>{t('ct.ftc')}</dt><dd class="num">− {money(ct.foreign_tax_credit)}</dd>{/if}
			{#if ct.rd && Number(ct.rd.used)}<dt>{t('rd.less')}</dt><dd class="num">− {money(ct.rd.used)}</dd>{/if}
			<dt class="strong">{t('ct.payable')}</dt><dd class="num big">{money(ct.payable)}</dd>
		</dl>
	{/if}
	<p class="small muted">{t('fw.disclaimer_ct')}</p>
</section>

<style>
	.step {
		display: flex;
		flex-direction: column;
		gap: 8px;
		padding-block-end: var(--s2);
		border-block-end: 1px solid var(--border);
	}
	.step .tabs {
		margin: 0;
	}
	.ct {
		display: grid;
		grid-template-columns: 1fr auto;
		gap: 8px var(--s2);
		margin: 0;
	}
	.ct :global(dd) {
		margin: 0;
	}
	.result {
		padding: var(--s2);
		border-radius: var(--radius);
		background: var(--surface-2);
	}
	.big {
		font-size: 1.6rem;
		letter-spacing: -0.02em;
	}
	.over {
		color: var(--warn);
	}
	h3 {
		margin-block-start: var(--s1);
	}
	.line {
		align-items: flex-end;
		flex-wrap: wrap;
		gap: var(--s1);
	}
	.line > :global(.field) {
		flex: 1;
		min-inline-size: 130px;
	}
	@media (max-width: 639px) {
		.line > :global(.field) {
			flex-basis: 100%;
		}
	}
	.yn {
		display: flex;
		flex-wrap: wrap;
		justify-content: space-between;
		align-items: center;
		gap: 8px var(--s2);
	}
	.ok {
		color: var(--ok);
	}
	.plain {
		list-style: none;
		margin: 0;
		padding: 0;
	}
</style>
