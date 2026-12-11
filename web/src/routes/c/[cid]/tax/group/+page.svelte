<script lang="ts">
	// Tax Group: a parent and its 95% subsidiaries file one Corporate Tax return (docs/CORPORATE-TAX.md).
	// Defined on one of the user's consolidation groups; needs the Owner role in every member.
	import { untrack } from 'svelte';
	import { del, downloadBlob, get, getBlob, put } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { app, errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money } from '#lib/format.ts';
	import type { Group } from '#lib/reporting.ts';
	import type { TaxGroupDef, TaxGroupReport } from '#lib/ct.ts';
	import { page } from '$app/state';
	import Field from '#lib/components/Field.svelte';
	import Icon from '#lib/components/Icon.svelte';

	const cid = $derived(page.params.cid!);
	let groups = $state<Group[] | null>(null);
	let selected = $state('');
	let start = $state('');
	let report = $state<TaxGroupReport | null>(null);
	let error = $state('');
	let loading = $state(false);
	const group = $derived(groups?.find((g) => g.id === selected) ?? null);
	const companyName = (id: string) => app.me?.companies.find((c) => c.id === id)?.name ?? id;

	async function loadGroups() {
		try {
			groups = await get<Group[]>('/api/groups');
			if (!groups.some((g) => g.id === selected)) selected = (groups.find((g) => g.tax_group) ?? groups[0])?.id ?? '';
		} catch (e) {
			error = errorText(e);
		}
	}
	$effect(() => {
		untrack(loadGroups);
	});

	async function loadReport(id: string, s: string) {
		loading = true;
		error = '';
		try {
			const r = await get<TaxGroupReport>(`/api/groups/${id}/corporate-tax${s ? `?start=${s}` : ''}`);
			if (id === selected) {
				report = r;
				start = r.period.start;
			}
		} catch (e) {
			error = errorText(e);
		} finally {
			loading = false;
		}
	}
	$effect(() => {
		const g = group;
		report = null;
		if (g?.tax_group) untrack(() => loadReport(g.id, ''));
	});

	// --- Setup ------------------------------------------------------------------------------------
	const steps = ['parent', 'ownership', 'period'] as const;
	let step = $state(0);
	let setup = $state(false);
	let draft = $state<TaxGroupDef>({ parent: '', effective_from: '', effective_to: '', ownership: {}, pre_grouping_losses: {} });
	let errs = $state<Record<string, string>>({});
	function openSetup() {
		const g = group!;
		const tg = g.tax_group;
		draft = {
			parent: tg?.parent ?? g.companies[0],
			effective_from: tg?.effective_from ?? '',
			effective_to: tg?.effective_to ?? '',
			ownership: Object.fromEntries(g.companies.map((c) => [c, tg?.ownership[c] ?? ''])),
			pre_grouping_losses: Object.fromEntries(g.companies.map((c) => [c, tg?.pre_grouping_losses[c] ?? '']))
		};
		errs = {};
		step = 0;
		setup = true;
	}
	const subsidiaries = $derived(group?.companies.filter((c) => c !== draft.parent) ?? []);
	const conditionErrors = $derived(
		Object.entries(errs)
			.filter(([k]) => k.startsWith('companies.'))
			.map(([k, v]) => `${companyName(group?.companies[Number(k.split('.')[1])] ?? '')}: ${tc('v', v)}`)
	);
	async function save() {
		if (!group) return;
		errs = {};
		const clean = (m: Record<string, string>) => Object.fromEntries(Object.entries(m).filter(([, v]) => v?.trim()));
		const body = {
			parent: draft.parent,
			effective_from: draft.effective_from,
			effective_to: draft.effective_to || null,
			ownership: clean(draft.ownership),
			pre_grouping_losses: clean(draft.pre_grouping_losses)
		};
		try {
			await put(`/api/groups/${group.id}/tax-group`, body);
			toast(t('tg.saved'));
			setup = false;
			await loadGroups();
		} catch (e) {
			errs = fieldErrors(e);
			const keys = Object.keys(errs);
			step = keys.some((k) => k.includes('ownership') || k.includes('pre_grouping')) ? 1 : keys.some((k) => k.includes('effective')) ? 2 : 0;
			toastError(e);
		}
	}
	async function remove() {
		if (!group || !(await ask({ title: t('tg.remove_confirm'), body: group.name, confirm: t('tg.remove'), danger: true }))) return;
		try {
			await del(`/api/groups/${group.id}/tax-group`);
			toast(t('tg.removed'));
			await loadGroups();
		} catch (e) {
			toastError(e);
		}
	}

	async function exportAs(format: 'csv' | 'xlsx' | 'pdf') {
		if (!report) return;
		try {
			downloadBlob(await getBlob(`/api/groups/${selected}/corporate-tax?start=${start}&format=${format}`), `tax-group-${start}.${format}`);
		} catch (e) {
			toastError(e);
		}
	}
	const adjustments = (m: TaxGroupReport['members'][number]) => String(Number(m.add_backs) - Number(m.exempt_income) - Number(m.other_deductions));
	const removed = (m: TaxGroupReport['members'][number]) => String(Number(m.eliminated_costs) - Number(m.eliminated_income));
	const carried = $derived(String((report?.result.losses_after ?? []).reduce((s, l) => s + Number(l.amount), 0)));
</script>

<svelte:head><title>{t('tg.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<a class="small back" href="/c/{cid}/tax">← {t('nav.tax')}</a>
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('tg.title')}</h1>
			<p class="muted small">{t('tg.sub')}</p>
		</div>
	</div>

	<div class="stack loose">
		{#if error}<div class="alert danger" role="alert">{error}</div>{/if}
		{#if !groups}
			<div class="skeleton" style="height: 240px"></div>
		{:else if !groups.length}
			<section class="card stack empty">
				<Icon name="building" size={32} />
				<p class="muted">{t('tg.no_groups')}</p>
				<div><a class="btn primary" href="/c/{cid}/group">{t('tg.open_groups')}</a></div>
			</section>
		{:else}
			<div class="row between wrap">
				<div class="pick">
					<Field id="tg-group" label={t('tg.group')} bind:value={selected} options={groups.map((g) => ({ value: g.id, label: g.name }))} />
				</div>
				{#if group?.tax_group && !setup}
					<div class="row wrap">
						{#if report}
							<Field id="tg-period" label={t('tp.period')} bind:value={start} options={report.periods.map((p) => ({ value: p.start, label: `${date(p.start)} – ${date(p.end)}` }))} oninput={() => loadReport(selected, start)} />
						{/if}
					</div>
				{/if}
			</div>

			{#if group && (!group.tax_group || setup)}
				<section class="card stack">
					<h2>{t('tg.setup_title')}</h2>
					<p class="small muted">{t('tg.setup_intro')}</p>
					{#if !setup}
						<p>{t('tg.none_yet')}</p>
						<div><button class="btn primary" onclick={openSetup}>{t('tg.setup_title')}</button></div>
					{:else}
						<ol class="stepper">
							{#each steps as s, i (s)}
								<li class:done={i < step} class:current={i === step}>
									<span class="dot">{#if i < step}<Icon name="check" size={14} />{:else}{i + 1}{/if}</span><span>{tc('tg.step', s)}</span>
								</li>
							{/each}
						</ol>
						{#if conditionErrors.length}
							<div class="alert danger stack tight" role="alert">
								<strong>{t('tg.conditions_failed')}</strong>
								{#each conditionErrors as c (c)}<span>{c}</span>{/each}
							</div>
						{/if}
						{#if step === 0}
							<Field id="tg-parent" label={t('tg.parent')} bind:value={draft.parent} options={group.companies.map((c) => ({ value: c, label: companyName(c) }))} error={errs['tax_group.parent']} />
						{:else if step === 1}
							<p class="small muted">{t('tg.ownership_hint')}</p>
							{#each subsidiaries as c (c)}
								<Field id="tg-own-{c}" label={t('tg.ownership', { name: companyName(c) })} bind:value={draft.ownership[c]} inputmode="decimal" dir="ltr" error={errs[`tax_group.ownership.${c}`]} />
							{/each}
							<p class="small muted">{t('tg.pre_grouping_hint')}</p>
							<div class="grid c2">
								{#each group.companies as c (c)}
									<Field id="tg-pre-{c}" label={t('tg.pre_grouping', { name: companyName(c) })} bind:value={draft.pre_grouping_losses[c]} inputmode="decimal" dir="ltr" optional error={errs[`tax_group.pre_grouping_losses.${c}`]} />
								{/each}
							</div>
						{:else}
							<div class="grid c2">
								<Field id="tg-from" label={t('tg.effective_from')} type="date" bind:value={draft.effective_from} error={errs['tax_group.effective_from']} />
								<Field id="tg-to" label={t('tg.effective_to')} type="date" bind:value={draft.effective_to} optional error={errs['tax_group.effective_to']} />
							</div>
						{/if}
						<div class="row between">
							<button class="btn ghost" onclick={() => (step === 0 ? (setup = false) : step--)}>{step === 0 ? t('common.cancel') : t('tg.back')}</button>
							{#if step < steps.length - 1}
								<button class="btn primary" onclick={() => step++}>{t('tg.next')}</button>
							{:else}
								<button class="btn primary" onclick={save}>{t('tg.save')}</button>
							{/if}
						</div>
					{/if}
				</section>
			{:else if group?.tax_group}
				{#if report}
					{#if report.conditions.length}
						<div class="alert danger stack tight" role="alert">
							<strong>{t('tg.conditions_failed')}</strong>
							{#each report.conditions as c (c.company + c.code)}<span>{companyName(c.company)}: {tc('v', c.code)}</span>{/each}
						</div>
					{/if}
					{#if report.no_trn.length}<div class="alert warn">{t('tg.no_trn', { names: report.no_trn.map(companyName).join(', ') })}</div>{/if}
					{#each report.mismatches as m, i (i)}
						<div class="alert warn">{t('tg.mismatch', { seller: report.members[m.seller]?.name ?? '', buyer: report.members[m.buyer]?.name ?? '', amount: money(m.difference) })}</div>
					{/each}
					{#if report.result.warnings.includes('sbr_available')}<div class="alert">{t('tg.sbr_available')}</div>{/if}
				{/if}

				<section class="card flush" class:dim={loading} aria-busy={loading}>
					<div class="head row between wrap">
						<h2>{group.name}{#if report} · {date(report.period.start)} – {date(report.period.end)}{/if}</h2>
						<span class="row nowrap">
							{#each ['csv', 'xlsx', 'pdf'] as const as f (f)}
								<button class="btn sm ghost" onclick={() => exportAs(f)} disabled={!report}><Icon name="download" size={16} />{f.toUpperCase()}</button>
							{/each}
						</span>
					</div>
					{#if report}
						<div class="table-wrap">
							<table class="table members">
								<thead>
									<tr>
										<th>{t('tg.member')}</th>
										<th class="num">{t('tg.accounting_income')}</th>
										<th class="num">{t('tg.adjustments')}</th>
										<th class="num">{t('tg.eliminated')}</th>
										<th class="num">{t('tg.contribution')}</th>
										<th class="num">{t('tg.pre_used')}</th>
									</tr>
								</thead>
								<tbody>
									{#each report.members as m (m.company)}
										<tr>
											<td>
												<span class="strong">{m.name}</span>
												{#if m.parent}<span class="badge accent">{t('tg.parent_badge')}</span>{:else if m.ownership}<span class="small muted">{m.ownership}%</span>{/if}
											</td>
											<td class="num">{money(m.accounting_income)}</td>
											<td class="num">{money(adjustments(m))}</td>
											<td class="num">{Number(removed(m)) ? money(removed(m)) : ''}</td>
											<td class="num strong">{money(m.contribution)}</td>
											<td class="num">{Number(m.pre_grouping_used) ? money(m.pre_grouping_used) : ''}</td>
										</tr>
									{/each}
									<tr class="total">
										<td>{t('tg.total')}</td>
										<td colspan="3"></td>
										<td class="num">{money(report.result.income_before_losses)}</td>
										<td class="num">{money(report.result.pre_grouping_used)}</td>
									</tr>
								</tbody>
							</table>
						</div>
						<div class="pad stack">
							<h3>{t('tg.result')}</h3>
							<dl class="ct">
								<dt>{t('tg.income_before_losses')}</dt><dd class="num">{money(report.result.income_before_losses)}</dd>
								<dt>{t('tg.losses_used')}</dt><dd class="num">− {money(report.result.losses_used)}</dd>
								{#if Number(report.result.pre_grouping_used)}<dt class="muted">{t('tg.of_which_pre')}</dt><dd class="num muted">{money(report.result.pre_grouping_used)}</dd>{/if}
								{#if Number(report.result.loss_created)}<dt>{t('tg.loss_created')}</dt><dd class="num">{money(report.result.loss_created)}</dd>{/if}
								<dt>{t('tg.carried')}</dt><dd class="num">{money(carried)}</dd>
								<dt>{t('tg.taxable_income')}</dt><dd class="num">{money(report.result.taxable_income)}</dd>
								<dt>{t('tg.band')}</dt><dd class="num">{money(report.result.zero_rate_band)}</dd>
								<dt>{t('tg.tax')}</dt><dd class="num">{money(report.result.tax)}</dd>
								{#if Number(report.result.foreign_tax_credit)}<dt>{t('tg.ftc')}</dt><dd class="num">− {money(report.result.foreign_tax_credit)}</dd>{/if}
								<dt class="strong">{t('tg.payable')}</dt><dd class="num big">{money(report.result.payable)}</dd>
							</dl>
							<p class="small muted">{t('tg.how')} {t('fw.disclaimer_ct')}</p>
						</div>
					{:else if !error}
						<div class="skeleton" style="height: 240px"></div>
					{/if}
				</section>
				<div class="row">
					<button class="btn" onclick={openSetup}><Icon name="edit" size={18} />{t('tg.edit')}</button>
					<button class="btn ghost" onclick={remove}><Icon name="trash" size={18} />{t('tg.remove')}</button>
				</div>
			{/if}
		{/if}
	</div>
</div>

<style>
	.back {
		display: inline-block;
		margin-block-end: var(--s2);
	}
	.wrap {
		flex-wrap: wrap;
	}
	.nowrap {
		flex-wrap: nowrap;
	}
	.pick {
		min-inline-size: 220px;
	}
	.empty {
		align-items: flex-start;
	}
	.head {
		padding: var(--s3) var(--s3) var(--s2);
	}
	.pad {
		padding: 0 var(--s3) var(--s3);
	}
	.members {
		min-width: 680px;
	}
	.members td:first-child {
		min-inline-size: 200px;
	}
	.members .badge {
		margin-inline-start: 6px;
	}
	.total td {
		font-weight: 650;
		border-block-start: 2px solid var(--border-strong);
	}
	.ct {
		display: grid;
		grid-template-columns: 1fr auto;
		gap: 8px var(--s2);
		margin: 0;
		padding: var(--s2);
		border-radius: var(--radius);
		background: var(--surface-2);
	}
	.ct :global(dd) {
		margin: 0;
	}
	.big {
		font-size: 1.6rem;
		letter-spacing: -0.02em;
	}
	.dim {
		opacity: 0.6;
		transition: opacity 0.2s;
	}
	.stepper {
		display: flex;
		gap: var(--s1);
		list-style: none;
		margin: 0;
		padding: 0;
		overflow-x: auto;
	}
	.stepper li {
		display: flex;
		align-items: center;
		gap: 8px;
		flex: 1;
		min-width: max-content;
		padding: 8px 12px;
		border-radius: var(--radius);
		background: var(--surface-2);
		color: var(--muted);
		font-weight: 550;
		font-size: 0.875rem;
	}
	.stepper .dot {
		display: inline-grid;
		place-items: center;
		width: 22px;
		height: 22px;
		border-radius: 50%;
		border: 1.5px solid currentColor;
		font-size: 0.75rem;
	}
	.stepper .done {
		color: var(--ok);
	}
	.stepper .current {
		background: var(--accent-soft);
		color: var(--accent);
	}
</style>
