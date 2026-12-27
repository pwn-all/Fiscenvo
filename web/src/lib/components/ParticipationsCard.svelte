<script lang="ts">
	// Participations held (CT Law Art. 22-23; MD 116/2023 and 302/2024): the conditions each holding meets, so a return's dividends
	// and gains from it are exempt or say which condition failed (docs/CORPORATE-TAX.md "Participations").
	import { onMount } from 'svelte';
	import { get, put } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { canWrite, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { date } from '#lib/format.ts';
	import { decimalInput } from '#lib/calc.ts';
	import type { Participation } from '#lib/ct.ts';
	import type { CtProfile } from '#lib/types.ts';
	import Field from './Field.svelte';
	import CountrySelect from './CountrySelect.svelte';
	import Modal from './Modal.svelte';
	import Icon from './Icon.svelte';

	let { cid }: { cid: string } = $props();
	let list = $state<Participation[] | null>(null);
	let editing = $state<number | null>(null);
	let draft = $state<Participation>(blank());
	let errs = $state<Record<string, string>>({});
	let busy = $state(false);

	function blank(): Participation {
		return { name: '', country: 'AE', percent: '', acquisition_cost: '', acquired_on: '', intends_12_months: false, tax_rate: '', qfzp_or_exempt: false, rights_5: true, asset_test: false, disposed_on: '' };
	}

	onMount(async () => {
		try {
			list = (await get<CtProfile>(`/api/companies/${cid}/ct-profile`)).participations ?? [];
		} catch (e) {
			toastError(e);
		}
	});

	function open(i: number | null) {
		const p = i === null ? blank() : list![i];
		draft = { ...p, acquisition_cost: p.acquisition_cost ?? '', tax_rate: p.tax_rate ?? '', disposed_on: p.disposed_on ?? '' };
		errs = {};
		editing = i ?? -1;
	}

	const num = (v?: string | null) => (v?.trim() ? decimalInput(v) : null);
	async function save(next: Participation[], index: number) {
		busy = true;
		errs = {};
		try {
			const body = next.map((p) => ({ ...p, percent: decimalInput(p.percent), acquisition_cost: num(p.acquisition_cost), tax_rate: num(p.tax_rate), disposed_on: p.disposed_on || null }));
			list = (await put<CtProfile>(`/api/companies/${cid}/ct-profile/participations`, { participations: body })).participations ?? [];
			editing = null;
			toast(t('ctx.part_saved'));
		} catch (e) {
			const prefix = `participations.${index}.`;
			errs = Object.fromEntries(Object.entries(fieldErrors(e)).filter(([k]) => k.startsWith(prefix)).map(([k, v]) => [k.slice(prefix.length), v]));
			toastError(e);
		} finally {
			busy = false;
		}
	}
	function submit(e: SubmitEvent) {
		e.preventDefault();
		const next = [...(list ?? [])];
		const i = editing === null || editing === -1 ? next.length : editing;
		next[i] = { ...draft };
		save(next, i);
	}
	async function remove(i: number) {
		if (!(await ask({ title: t('ctx.part_delete'), body: list![i].name, confirm: t('common.delete'), danger: true }))) return;
		save(list!.filter((_, j) => j !== i), -1);
	}
</script>

<section class="card stack">
	<div class="card-title">
		<h2>{t('ctx.part_title')}</h2>
		{#if canWrite()}<button class="btn sm" onclick={() => open(null)}><Icon name="plus" size={16} />{t('ctx.part_add')}</button>{/if}
	</div>
	<p class="small muted">{t('ctx.part_intro')}</p>
	{#if !list}
		<div class="skeleton" style="height: 80px"></div>
	{:else if !list.length}
		<p class="muted">{t('ctx.part_none')}</p>
	{:else}
		<ul class="list">
			{#each list as p, i (p.id ?? i)}
				<li class="row between item">
					<span class="stack tight grow">
						<span class="strong">{p.name}</span>
						<span class="small muted">{p.country} · {p.percent}% · {t('ctx.part_since', { date: date(p.acquired_on) })}{#if p.disposed_on}{' · '}{t('ctx.part_disposed', { date: date(p.disposed_on) })}{/if}</span>
					</span>
					{#if canWrite()}
						<span class="row nowrap">
							<button class="btn ghost icon" aria-label={t('common.edit')} onclick={() => open(i)}><Icon name="edit" size={18} /></button>
							<button class="btn ghost icon" aria-label={t('common.delete')} disabled={busy} onclick={() => remove(i)}><Icon name="trash" size={18} /></button>
						</span>
					{/if}
				</li>
			{/each}
		</ul>
	{/if}
</section>

<Modal open={editing !== null} onclose={() => (editing = null)} title={editing === -1 ? t('ctx.part_add') : t('ctx.part_edit')}>
	<form class="stack" onsubmit={submit} novalidate>
		<Field id="pt-name" label={t('ctx.part_name')} bind:value={draft.name} maxlength={200} error={errs.name} />
		<CountrySelect id="pt-country" label={t('ctx.part_country')} bind:value={draft.country} error={errs.country} />
		<Field id="pt-issuer" label={t('ctx.part_issuer')} hint={t('ctx.part_issuer_hint')} bind:value={draft.issuer_ref} maxlength={100} optional error={errs.issuer_ref} />
		<div class="grid c2">
			<Field id="pt-pct" label={t('ctx.part_percent')} bind:value={draft.percent} inputmode="decimal" dir="ltr" error={errs.percent} />
			<Field id="pt-cost" label={t('ctx.part_cost')} hint={t('ctx.part_cost_hint')} bind:value={draft.acquisition_cost as string} optional inputmode="decimal" dir="ltr" error={errs.acquisition_cost} />
			<Field id="pt-exchange" label={t('ctx.part_exchange')} type="date" optional bind:value={draft.exchange_on} error={errs.exchange_on} />
			<Field id="pt-acq" label={t('ctx.part_acquired')} type="date" bind:value={draft.acquired_on} error={errs.acquired_on} />
			<Field id="pt-disp" label={t('ctx.part_disposed_on')} type="date" bind:value={draft.disposed_on as string} optional error={errs.disposed_on} />
			<Field id="pt-rate" label={t('ctx.part_rate')} hint={t('ctx.part_rate_hint')} bind:value={draft.tax_rate as string} optional inputmode="decimal" dir="ltr" error={errs.tax_rate} />
		</div>
		<div class="stack tight">
			<label class="check"><input type="checkbox" bind:checked={draft.intends_12_months} /><span>{t('ctx.part_intends')}</span></label>
			<label class="check"><input type="checkbox" bind:checked={draft.qfzp_or_exempt} /><span>{t('ctx.part_qfzp')}</span></label>
			<label class="check"><input type="checkbox" bind:checked={draft.rights_5} /><span>{t('ctx.part_rights')}</span></label>
			<p class="small muted">{t('ctx.part_law_2025')}</p>
			<label class="check"><input type="checkbox" checked={draft.related_party === false}
				onchange={(e) => (draft.related_party = !e.currentTarget.checked)} /><span>{t('ctx.part_unrelated')}</span></label>
			<label class="check"><input type="checkbox" bind:checked={draft.asset_test} /><span>{t('ctx.part_assets')}</span></label>
		</div>
		<div class="row end">
			<button type="button" class="btn ghost" onclick={() => (editing = null)}>{t('common.cancel')}</button>
			<button class="btn primary" type="submit" disabled={busy}>{t('common.save')}</button>
		</div>
	</form>
</Modal>

<style>
	.item {
		gap: var(--s1);
		padding-block: 10px;
	}
	.nowrap {
		flex-wrap: nowrap;
	}
</style>
