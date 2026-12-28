<script lang="ts">
	// Create or edit a project. The server repeats every check.
	import { onMount, untrack } from 'svelte';
	import { get, post, put } from '#lib/api.ts';
	import { changedMeanwhile } from '#lib/changed.ts';
	import { app, errorText, fieldErrors } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { isDecimal } from '#lib/validators.ts';
	import { CURRENCIES, EXEMPTION_CODES, TAX_CATEGORIES, type Customer } from '#lib/types.ts';
	import { BILLING, PROJECT_STATUSES, emptyProject, type Member, type ProjectData, type ProjectDetail } from '#lib/projects.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';
	import CustomFields from './CustomFields.svelte';

	let {
		cid,
		project = null,
		members,
		onsaved,
		oncancel
	}: { cid: string; project?: ProjectDetail | null; members: Member[]; onsaved: (p: ProjectDetail) => void; oncancel?: () => void } = $props();

	const initial = (): ProjectData => {
		if (!project) return emptyProject(app.company?.profile.vat_registered ?? true);
		const s = $state.snapshot(project);
		return {
			name: s.name,
			code: s.code,
			customer_id: s.customer_id,
			status: s.status,
			billing: s.billing,
			currency: s.currency,
			hourly_rate: s.hourly_rate,
			fixed_fee: s.fixed_fee,
			budget_hours: s.budget_hours,
			budget_amount: s.budget_amount,
			start_date: s.start_date,
			end_date: s.end_date,
			notes: s.notes,
			tax_category: s.tax_category,
			exemption_code: s.exemption_code,
			custom_fields: { ...s.custom_fields },
			members: s.members,
			rd: s.rd ?? null
		};
	};
	let d = $state<ProjectData>(initial());
	let version = untrack(() => project?.updated_at);
	async function reload() {
		project = await get<ProjectDetail>(`/api/companies/${cid}/projects/${project!.id}`);
		[d, version, error] = [initial(), project.updated_at, ''];
	}
	let customers = $state<Customer[]>([]);
	let errors = $state<Record<string, string>>({});
	let error = $state('');
	let busy = $state(false);
	const hourly = $derived(d.billing === 'project_rate' || d.billing === 'member_rate');

	onMount(async () => {
		try {
			customers = (await get<Customer[]>(`/api/companies/${cid}/customers`)).sort((a, b) => a.name.localeCompare(b.name));
		} catch (e) {
			error = errorText(e);
		}
	});

	const opt = (v?: string | null) => (v && v.trim() ? v.trim() : null);
	const dec = (v?: string | null) => (!v?.trim() ? null : isDecimal(v, 2) ? null : 'invalid_decimal');

	function validate() {
		const e: Record<string, string> = {};
		if (!d.name.trim()) e.name = 'required';
		if (d.billing !== 'non_billable' && !d.customer_id) e.customer_id = 'required';
		if (d.billing === 'project_rate' && !d.hourly_rate?.trim()) e.hourly_rate = 'required';
		if (d.billing === 'fixed_fee' && !d.fixed_fee?.trim()) e.fixed_fee = 'required';
		for (const k of ['hourly_rate', 'fixed_fee', 'budget_hours', 'budget_amount'] as const) {
			const bad = dec(d[k]);
			if (bad && !e[k]) e[k] = bad;
		}
		if (d.start_date && d.end_date && d.end_date < d.start_date) e.end_date = 'out_of_range';
		if (d.tax_category === 'E' && !d.exemption_code) e.exemption_code = 'required';
		if (d.rd && !d.rd.council_ref.trim()) e['rd.council_ref'] = 'required';
		if (d.rd && !d.rd.approved_on) e['rd.approved_on'] = 'required';
		return e;
	}

	async function submit(e: SubmitEvent) {
		e.preventDefault();
		errors = validate();
		if (Object.keys(errors).length) return;
		const body: ProjectData = {
			...d,
			name: d.name.trim(),
			code: opt(d.code),
			customer_id: d.customer_id || null,
			hourly_rate: hourly ? opt(d.hourly_rate) : null,
			fixed_fee: d.billing === 'fixed_fee' ? opt(d.fixed_fee) : null,
			budget_hours: opt(d.budget_hours),
			budget_amount: opt(d.budget_amount),
			start_date: d.start_date || null,
			end_date: d.end_date || null,
			notes: opt(d.notes),
			exemption_code: d.tax_category === 'E' ? d.exemption_code || null : null,
			members: d.members.map((m) => ({ user_id: m.user_id, rate: hourly ? opt(m.rate) : null, cost_rate: opt(m.cost_rate) })),
			rd: d.rd ? { council_ref: d.rd.council_ref.trim(), approved_on: d.rd.approved_on } : null
		};
		busy = true;
		error = '';
		try {
			onsaved(project ? await put<ProjectDetail>(`/api/companies/${cid}/projects/${project.id}`, { ...body, updated_at: version }) : await post<ProjectDetail>(`/api/companies/${cid}/projects`, body));
		} catch (err) {
			if (project && (await changedMeanwhile(err, reload))) return;
			error = errorText(err);
			errors = fieldErrors(err);
		} finally {
			busy = false;
		}
	}

	const unused = $derived(members.filter((m) => !d.members.some((x) => x.user_id === m.id)));
</script>

<form class="stack" onsubmit={submit} novalidate>
	{#if error}<div class="alert danger" role="alert">{error}</div>{/if}
	<div class="grid c2">
		<Field id="pj-name" label={t('pj.name')} bind:value={d.name} error={errors.name} />
		<Field id="pj-code" label={t('pj.code')} bind:value={d.code} optional dir="ltr" error={errors.code} />
		<Field
			id="pj-customer"
			label={t('pj.customer')}
			bind:value={d.customer_id}
			error={errors.customer_id}
			options={[{ value: '', label: t('pj.customer_none') }, ...customers.map((c) => ({ value: c.id, label: c.name }))]}
		/>
		<Field id="pj-billing" label={t('pj.billing')} bind:value={d.billing} options={BILLING.map((b) => ({ value: b, label: tc('pj.billing', b) }))} />
		{#if hourly}
			<Field id="pj-rate" label={t('pj.hourly_rate')} bind:value={d.hourly_rate} inputmode="decimal" dir="ltr" optional={d.billing === 'member_rate'} hint={t('pj.hourly_rate_hint')} error={errors.hourly_rate} />
		{:else if d.billing === 'fixed_fee'}
			<Field id="pj-fee" label={t('pj.fixed_fee')} bind:value={d.fixed_fee} inputmode="decimal" dir="ltr" error={errors.fixed_fee} />
		{/if}
		{#if d.billing !== 'non_billable'}
			<Field id="pj-currency" label={t('pj.currency')} bind:value={d.currency} options={CURRENCIES.map((c) => ({ value: c, label: c }))} />
			<!-- The domestic reverse charge (AE) covers listed goods, never project work. -->
			<Field id="pj-tax" label={t('pj.tax_category')} bind:value={d.tax_category} error={errors.tax_category} options={TAX_CATEGORIES.filter((c) => c !== 'AE').map((c) => ({ value: c, label: tc('tax', c) }))} />
			{#if d.tax_category === 'E'}
				<Field id="pj-ex" label={t('line.exemption')} bind:value={d.exemption_code} error={errors.exemption_code} options={EXEMPTION_CODES.map((c) => ({ value: c, label: tc('ex', c) }))} />
			{/if}
		{/if}
		<Field id="pj-bh" field="budget_hours" label={t('pj.budget_hours')} bind:value={d.budget_hours} inputmode="decimal" dir="ltr" optional error={errors.budget_hours} />
		<Field id="pj-ba" field="budget_amount" label={t('pj.budget_amount')} bind:value={d.budget_amount} inputmode="decimal" dir="ltr" optional hint={t('pj.budget_amount_hint')} error={errors.budget_amount} />
		<Field id="pj-start" label={t('pj.start_date')} type="date" bind:value={d.start_date} optional error={errors.start_date} />
		<Field id="pj-end" label={t('pj.end_date')} type="date" bind:value={d.end_date} optional error={errors.end_date} />
		{#if project}
			<Field id="pj-status" label={t('pj.status')} bind:value={d.status} options={PROJECT_STATUSES.map((s) => ({ value: s, label: tc('pj.status', s) }))} />
		{/if}
	</div>

	<span class="section-title">{t('pj.members')}</span>
	<p class="small muted">{t('pj.members_hint')}</p>
	{#each d.members as m, i (i)}
		<div class="row member">
			<Field id="pj-m-{i}" field={`members.${i}.user_id`} label={t('pj.member')} bind:value={m.user_id} error={errors[`members.${i}.user_id`]} options={members.filter((x) => x.id === m.user_id || unused.includes(x)).map((x) => ({ value: x.id, label: x.name }))} />
			{#if hourly}<Field id="pj-m-rate-{i}" label={t('pj.rate')} bind:value={m.rate} inputmode="decimal" dir="ltr" optional error={errors[`members.${i}.rate`]} />{/if}
			<Field id="pj-m-cost-{i}" label={t('pj.cost_rate')} bind:value={m.cost_rate} inputmode="decimal" dir="ltr" optional error={errors[`members.${i}.cost_rate`]} />
			<button type="button" class="btn ghost icon" aria-label={t('common.delete')} onclick={() => d.members.splice(i, 1)}><Icon name="trash" size={18} /></button>
		</div>
	{/each}
	{#if unused.length}
		<div><button type="button" class="btn sm" onclick={() => d.members.push({ user_id: unused[0]!.id })}><Icon name="plus" size={16} />{t('pj.add_member')}</button></div>
	{/if}

	<span class="section-title">{t('rd.title')}</span>
	<label class="check">
		<input type="checkbox" checked={!!d.rd} onchange={(e) => (d.rd = e.currentTarget.checked ? { council_ref: '', approved_on: '' } : null)} />
		<span>{t('rd.approved_project')}</span>
	</label>
	{#if d.rd}
		<p class="small muted">{t('rd.approved_hint')}</p>
		<div class="grid c2">
			<Field id="pj-rd-ref" label={t('rd.council_ref')} bind:value={d.rd.council_ref} dir="ltr" maxlength={50} error={errors['rd.council_ref']} />
			<Field id="pj-rd-date" label={t('rd.approved_on')} type="date" bind:value={d.rd.approved_on} error={errors['rd.approved_on']} />
		</div>
	{/if}

	<Field id="pj-notes" label={t('pj.notes')} type="textarea" rows={2} bind:value={d.notes} optional />

	<CustomFields {cid} record="project" bind:values={d.custom_fields} {errors} fresh={!project} idp="pj-cf" />

	<div class="row end">
		{#if oncancel}<button type="button" class="btn ghost" onclick={oncancel}>{t('common.cancel')}</button>{/if}
		<button class="btn primary" type="submit" disabled={busy}>{t('common.save')}</button>
	</div>
</form>

<style>
	.member {
		align-items: flex-end;
		flex-wrap: nowrap;
	}
	.member > :global(.field) {
		flex: 1;
	}
	@media (max-width: 639px) {
		.member {
			flex-wrap: wrap;
		}
	}
</style>
