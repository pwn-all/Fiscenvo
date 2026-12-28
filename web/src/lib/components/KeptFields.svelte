<script lang="ts">
	// What a received e-invoice takes over from the expected bill it replaces (docs/INBOUND.md "Converting"): shown before
	// it is booked, to be changed where it does not fit the invoice.
	import { onMount } from 'svelte';
	import { get } from '#lib/api.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { accountName } from '#lib/ledger.ts';
	import { DEDUCTIBILITY, EXPENSE_ATTRIBUTIONS, EXPENSE_CATEGORIES } from '#lib/types.ts';
	import type { Kept } from '#lib/inbound.ts';
	import type { ProjectList } from '#lib/projects.ts';
	import DimsPicker from './DimsPicker.svelte';
	import Field from './Field.svelte';

	/** `category`: chosen for the whole document, so no line keeps its own. */
	let { cid, kept = $bindable(), category = '' }: { cid: string; kept: Kept; category?: string } = $props();

	let accounts = $state<{ value: string; label: string }[]>([]);
	let projects = $state<{ value: string; label: string }[]>([]);
	onMount(() => {
		get<{ accounts: { code: string; name: string; type: string }[] }>(`/api/companies/${cid}/ledger/settings`).then(
			(s) => (accounts = s.accounts.filter((a) => a.type === 'expense').map((a) => ({ value: a.code, label: `${a.code} ${accountName(a)}` }))),
			() => {} // a member without the ledger keeps the account as it is
		);
		get<ProjectList>(`/api/companies/${cid}/projects`).then(
			(r) => (projects = r.projects.map((p) => ({ value: p.id, label: p.name }))),
			() => {}
		);
	});
	/** The choices with what is kept among them, also when the list could not be read. */
	const withKept = (list: { value: string; label: string }[], value: string | null | undefined, saved: string) =>
		value && !list.some((o) => o.value === value) ? [...list, { value, label: saved }] : list;
</script>

<fieldset class="stack tight">
	<legend class="strong">{t('inb.kept_title')}</legend>
	<p class="small muted">{t('inb.kept_hint')}</p>
	<div class="grid c2">
		<Field id="kept-start" label={t('inb.kept_from')} type="date" bind:value={kept.service_start} />
		<Field id="kept-end" label={t('inb.kept_to')} type="date" bind:value={kept.service_end} />
		{#if projects.length || kept.project_id}
			<Field id="kept-project" label={t('pj.project')} bind:value={kept.project_id} options={[{ value: '', label: t('pj.none') }, ...withKept(projects, kept.project_id, t('pj.saved_project'))]} />
		{/if}
		<DimsPicker {cid} id="kept-dims" bind:value={kept.dims} />
		<Field id="kept-private" label={t('lg.exp.private_percent')} bind:value={kept.private_percent} inputmode="decimal" dir="ltr" />
		<label class="check"><input type="checkbox" bind:checked={kept.connected_person} /><span>{t('lg.exp.connected')}</span></label>
	</div>
	{#each kept.lines as l, i (i)}
		{#if kept.lines.length > 1}<strong class="small">{t('bill.line_n', { n: i + 1 })}</strong>{/if}
		<div class="grid c2">
			{#if !category}
				<Field id="kept-l{i}-cat" label={t('exp.category')} bind:value={l.category} options={[{ value: '', label: t('mnd.per_line') }, ...EXPENSE_CATEGORIES.map((c) => ({ value: c, label: tc('cat', c) }))]} />
			{/if}
			<Field id="kept-l{i}-acct" label={t('bill.account')} bind:value={l.account} options={[{ value: '', label: t('bill.account_default') }, ...withKept(accounts, l.account, l.account ?? '')]} />
			<Field id="kept-l{i}-deduct" label={t('lg.exp.deductibility')} bind:value={l.deductibility} options={[{ value: '', label: '—' }, ...DEDUCTIBILITY.map((d) => ({ value: d, label: t(`lg.deduct.${d}`) }))]} />
			<Field id="kept-l{i}-use" label={t('vr.attribution')} bind:value={l.attribution} options={[{ value: '', label: '—' }, ...EXPENSE_ATTRIBUTIONS.map((a) => ({ value: a, label: t(`vr.attr.${a}`) }))]} />
			<Field id="kept-l{i}-rec" label={t('exp.recoverable')} bind:value={l.recoverable_percent} inputmode="decimal" dir="ltr" optional />
			{#if l.project_id || kept.lines.length > 1}
				<Field id="kept-l{i}-project" label={t('pj.project')} bind:value={l.project_id} options={[{ value: '', label: t('pj.none') }, ...withKept(projects, l.project_id, t('pj.saved_project'))]} />
			{/if}
			{#if kept.lines.length > 1}<DimsPicker {cid} id="kept-l{i}-dims" bind:value={l.dims} />{/if}
		</div>
	{/each}
</fieldset>
