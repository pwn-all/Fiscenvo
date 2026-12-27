<script lang="ts">
	// The R&D Tax Credit of a Corporate Tax return (Cabinet Decision 215/2025, Ministerial Decision 24/2026;
	// docs/CORPORATE-TAX.md "R&D tax credit"): one line per pre-approved project, the books' figures to start from,
	// the average R&D Staff, and the credit as the server works it out. Amounts save with the return's Save button.
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { decimalInput } from '#lib/calc.ts';
	import { date, money } from '#lib/format.ts';
	import { RD_CATEGORIES, type RdClaim, type RdFigures } from '#lib/ct.ts';
	import Field from './Field.svelte';

	let {
		cid,
		rd,
		qfzp,
		editable,
		errors,
		claim = $bindable()
	}: { cid: string; rd: RdFigures; qfzp: boolean; editable: boolean; errors: Record<string, string>; claim: RdClaim } = $props();

	const line = (id: string) => rd.lines.find((l) => l.project_id === id);
	const project = (id: string) => rd.projects.find((p) => p.id === id);
	const percent = (rate: string) => `${Math.round(Number(rate) * 100)}%`;
	const fromBooks = (i: number) => {
		const b = project(claim.projects[i].project_id)?.books;
		if (!b) return;
		claim.projects[i] = { ...claim.projects[i], staff_costs: b.staff_costs, consumables: b.consumables, subcontracting: b.subcontracting };
	};
</script>

<section class="card stack">
	<div class="stack tight">
		<h2>{t('rd.title')}</h2>
		<p class="small muted">{t('rd.hint')}</p>
	</div>

	{#if Number(rd.clawback)}
		<div class="alert danger" role="alert">{t('rd.clawback', { amount: money(rd.clawback) })}</div>
	{/if}
	{#if rd.blockers.length && rd.lines.some((l) => Number(l.spend_total))}
		<div class="alert warn">{t('rd.blocked')} {rd.blockers.map((b) => tc('rd.blocker', b)).join(' · ')}</div>
	{/if}

	<Field
		id="rd-staff"
		label={t('rd.staff')}
		hint={t('rd.staff_hint')}
		bind:value={claim.staff}
		inputmode="decimal"
		dir="ltr"
		readonly={!editable}
		error={errors['ct.rd.staff']}
	/>
	{#if qfzp}
		<label class="check"><input type="checkbox" bind:checked={claim.qfzp_taxed} disabled={!editable} /><span>{t('rd.qfzp_taxed')}</span></label>
	{/if}
	{#if rd.blockers.includes('claimed_after_due_date') || claim.accepted_late}
		<label class="check"><input type="checkbox" bind:checked={claim.accepted_late} disabled={!editable} /><span>{t('rd.accepted_late')}</span></label>
	{/if}

	{#each claim.projects as p, i (p.project_id)}
		{@const info = project(p.project_id)}
		{@const l = line(p.project_id)}
		<div class="stack tight project">
			<div class="row between wrap">
				<span class="strong"><a href="/c/{cid}/projects/{p.project_id}">{info?.name ?? '—'}</a></span>
				{#if l && Number(l.spend_total)}
					<span class="badge {l.meets_minimum ? 'ok' : 'warn'}">{l.meets_minimum ? t('rd.minimum_met') : t('rd.minimum_not_met')}</span>
				{/if}
			</div>
			{#if info}
				<p class="small muted">{t('rd.approval', { ref: info.rd.council_ref, date: date(info.rd.approved_on) })}</p>
				<p class="small">
					{t('rd.books', { staff: money(info.books.staff_costs), consumables: money(info.books.consumables), subcontracting: money(info.books.subcontracting) })}
					{#if Number(info.books.other)}<span class="muted"> · {t('rd.books_other', { amount: money(info.books.other) })}</span>{/if}
				</p>
				{#if editable && [info.books.staff_costs, info.books.consumables, info.books.subcontracting].some((x) => Number(x))}
					<div><button type="button" class="btn sm" onclick={() => fromBooks(i)}>{t('rd.use_books')}</button></div>
				{/if}
			{/if}
			<div class="grid c2">
				{#each RD_CATEGORIES as k (k)}
					<Field id="rd-{i}-{k}" label={tc('rd.cat', k)} bind:value={p[k]} inputmode="decimal" dir="ltr" readonly={!editable} optional error={errors[`ct.rd.projects.${i}.${k}`]} />
				{/each}
			</div>
			{#if p.cost_contribution?.trim() && Number(decimalInput(p.cost_contribution))}
				<p class="small muted">{t('rd.arrangement_hint')}</p>
				<div class="grid c2">
					<Field id="rd-{i}-ref" label={t('rd.arrangement_ref')} bind:value={p.arrangement_ref} maxlength={100} readonly={!editable} optional error={errors[`ct.rd.projects.${i}.arrangement_ref`]} />
					<Field id="rd-{i}-shared" label={t('rd.arrangement_staff')} bind:value={p.arrangement_staff} inputmode="decimal" dir="ltr" readonly={!editable} optional error={errors[`ct.rd.projects.${i}.arrangement_staff`]} />
				</div>
			{/if}
			{#if l && Number(l.uplift)}<p class="small muted">{t('rd.uplift', { spend: money(l.spend_total), uplift: money(l.uplift) })}</p>{/if}
		</div>
	{:else}
		<p class="small muted">{t('rd.no_projects')}</p>
	{/each}

	<dl class="rd">
		<dt>{t('rd.expenditure')}</dt><dd class="num">{money(rd.expenditure)}</dd>
		{#each rd.tiers as x, i (i)}
			<dt class="muted">{t('rd.tier', { rate: percent(x.rate), portion: money(x.portion) })}</dt><dd class="num muted">{money(x.credit)}</dd>
		{/each}
		<dt>{t('rd.credit')}</dt><dd class="num">{money(rd.credit)}</dd>
		{#if Number(rd.brought_forward)}<dt>{t('rd.brought_forward')}</dt><dd class="num">{money(rd.brought_forward)}</dd>{/if}
		{#if Number(rd.forfeited)}<dt>{t('rd.forfeited')}</dt><dd class="num over">− {money(rd.forfeited)}</dd>{/if}
		<dt class="strong">{t('rd.used')}</dt><dd class="num strong">{money(rd.used)}</dd>
		<dt>{t('rd.carried_forward')}</dt><dd class="num">{money(rd.carried_forward)}</dd>
	</dl>
	<p class="small muted">{t('rd.order')}</p>
</section>

<style>
	.project {
		padding-block: var(--s2);
		border-block-start: 1px solid var(--border);
	}
	.wrap {
		flex-wrap: wrap;
		gap: 8px;
	}
	.rd {
		display: grid;
		grid-template-columns: 1fr auto;
		gap: 8px var(--s2);
		margin: 0;
		padding: var(--s2);
		border-radius: var(--radius);
		background: var(--surface-2);
	}
	.rd :global(dd) {
		margin: 0;
	}
	.over {
		color: var(--warn);
	}
</style>
