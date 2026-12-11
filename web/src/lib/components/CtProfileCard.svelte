<script lang="ts">
	// Company Corporate Tax profile: facts the books cannot know (encrypted with the company key).
	import { onMount } from 'svelte';
	import { get, put } from '#lib/api.ts';
	import { fieldErrors, isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import type { CtProfile } from '#lib/types.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';

	let { cid }: { cid: string } = $props();
	let p = $state<CtProfile | null>(null);
	let errs = $state<Record<string, string>>({});

	onMount(async () => {
		try {
			p = await get<CtProfile>(`/api/companies/${cid}/ct-profile`);
		} catch (e) {
			toastError(e);
		}
	});

	async function save(e: SubmitEvent) {
		e.preventDefault();
		if (!p) return;
		errs = {};
		try {
			p = await put<CtProfile>(`/api/companies/${cid}/ct-profile`, {
				...p,
				opening_losses: p.opening_losses.filter((l) => l.origin_end && l.amount),
				history: p.history.filter((h) => h.start && h.end && h.revenue)
			});
			toast(t('ctp.saved'));
		} catch (err) {
			errs = fieldErrors(err);
			toastError(err);
		}
	}
</script>

<section class="card stack">
	<h2>{t('ctp.title')}</h2>
	<p class="small muted">{t('ctp.intro')}</p>
	{#if !p}
		<div class="skeleton" style="height: 160px"></div>
	{:else}
		<form class="stack" onsubmit={save} novalidate>
			<fieldset class="stack" disabled={!isAdmin()}>
				<div class="grid c2">
					<Field
						id="ctp-entity"
						label={t('ctp.entity')}
						bind:value={p.entity}
						options={[
							{ value: 'juridical', label: t('ctp.entity_juridical') },
							{ value: 'natural_person', label: t('ctp.entity_natural') }
						]}
					/>
					<Field
						id="ctp-basis"
						label={t('ctp.basis')}
						hint={t('ctp.basis_hint')}
						bind:value={p.basis}
						options={[
							{ value: 'accrual', label: t('ct.basis.accrual') },
							{ value: 'cash', label: t('ct.basis.cash') }
						]}
					/>
				</div>
				<div class="stack tight">
					<label class="check"><input type="checkbox" bind:checked={p.resident} /><span>{t('ctp.resident')}</span></label>
					<label class="check"><input type="checkbox" bind:checked={p.qualifying_free_zone} /><span>{t('ctp.qfzp')}</span></label>
					<label class="check"><input type="checkbox" bind:checked={p.mne_member} /><span>{t('ctp.mne')}</span></label>
					<label class="check"><input type="checkbox" bind:checked={p.exempt} /><span>{t('ctp.exempt')}</span></label>
				</div>

				<span class="section-title">{t('ctp.opening_losses')}</span>
				<p class="small muted">{t('ctp.opening_losses_hint')}</p>
				{#each p.opening_losses as l, i (i)}
					<div class="row line">
						<Field id="ctp-loss-end-{i}" label={t('ctp.loss_period_end')} type="date" bind:value={l.origin_end} error={errs[`opening_losses.${i}.origin_end`]} />
						<Field id="ctp-loss-amt-{i}" label={t('ctp.amount')} bind:value={l.amount} inputmode="decimal" dir="ltr" error={errs[`opening_losses.${i}.amount`]} />
						<button type="button" class="btn ghost icon" aria-label={t('common.delete')} onclick={() => p!.opening_losses.splice(i, 1)}><Icon name="trash" size={18} /></button>
					</div>
				{/each}
				<div><button type="button" class="btn sm" onclick={() => p!.opening_losses.push({ origin_end: '', amount: '' })}><Icon name="plus" size={16} />{t('ctp.add_loss')}</button></div>

				<span class="section-title">{t('ctp.history')}</span>
				<p class="small muted">{t('ctp.history_hint')}</p>
				{#each p.history as h, i (i)}
					<div class="row line">
						<Field id="ctp-h-start-{i}" label={t('ctp.period_start')} type="date" bind:value={h.start} />
						<Field id="ctp-h-end-{i}" label={t('ctp.period_end')} type="date" bind:value={h.end} error={errs[`history.${i}.end`]} />
						<Field id="ctp-h-rev-{i}" label={t('ctp.revenue')} bind:value={h.revenue} inputmode="decimal" dir="ltr" error={errs[`history.${i}.revenue`]} />
						<button type="button" class="btn ghost icon" aria-label={t('common.delete')} onclick={() => p!.history.splice(i, 1)}><Icon name="trash" size={18} /></button>
					</div>
				{/each}
				<div><button type="button" class="btn sm" onclick={() => p!.history.push({ start: '', end: '', revenue: '' })}><Icon name="plus" size={16} />{t('ctp.add_period')}</button></div>
			</fieldset>
			{#if isAdmin()}<div class="row end"><button class="btn primary" type="submit">{t('common.save')}</button></div>{/if}
		</form>
	{/if}
</section>

<style>
	.line {
		align-items: flex-end;
		flex-wrap: nowrap;
	}
	.line > :global(.field) {
		flex: 1;
	}
	@media (max-width: 639px) {
		.line {
			flex-wrap: wrap;
		}
	}
</style>
