<script lang="ts">
	// The official holidays statutory deadlines skip (docs/TAX-FILING.md "Due dates"): the server's list with this
	// company's own corrections, which an owner or admin makes when a date is announced before the list is updated.
	import { del, get, put } from '#lib/api.ts';
	import { latest } from '#lib/latest.ts';
	import { date } from '#lib/format.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { holidayName } from '#lib/holidays.ts';
	import { fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import type { PublicHoliday } from '#lib/types.ts';
	import Field from './Field.svelte';

	let { cid, manage }: { cid: string; manage: boolean } = $props();

	const thisYear = new Date().getFullYear();
	let year = $state(thisYear);
	let list = $state<PublicHoliday[] | null>(null);
	let busy = $state(false);
	let day = $state('');
	let name = $state('');
	let errs = $state<Record<string, string>>({});
	const base = $derived(`/api/companies/${cid}/tax-settings/holidays`);

	const last = latest();
	$effect(() => {
		const path = `${base}?year=${year}`;
		list = null;
		last(get<{ holidays: PublicHoliday[] }>(path)).then((r) => (list = r.holidays), toastError);
	});

	async function change(fn: () => Promise<{ year: number; holidays: PublicHoliday[] }>) {
		busy = true;
		try {
			const r = await fn();
			if (r.year === year) list = r.holidays;
			toast(t('hol.saved'));
			return true;
		} catch (e) {
			errs = fieldErrors(e);
			toastError(e);
			return false;
		} finally {
			busy = false;
		}
	}

	const switchOff = (h: PublicHoliday) => change(() => put(`${base}/${h.day}`, { holiday: false, name: h.name }));
	const undo = (h: PublicHoliday) => change(() => del(`${base}/${h.day}`));

	async function add(e: SubmitEvent) {
		e.preventDefault();
		errs = {};
		if (!day) errs.day = 'required';
		if (!name.trim()) errs.name = 'required';
		if (Object.keys(errs).length) return;
		if (await change(() => put(`${base}/${day}`, { name: name.trim(), holiday: true }))) {
			year = Number(day.slice(0, 4)) || year;
			day = name = '';
		}
	}
</script>

<section class="card stack">
	<div class="row between wrap">
		<h2>{t('hol.title')}</h2>
		<div class="row tight" role="group" aria-label={t('hol.year')}>
			{#each [thisYear - 1, thisYear, thisYear + 1] as y (y)}
				<button type="button" class="btn sm {y === year ? 'primary' : 'ghost'}" aria-pressed={y === year} onclick={() => (year = y)}>{y}</button>
			{/each}
		</div>
	</div>
	<p class="small muted">{t('hol.hint')}</p>
	{#if !list}
		<div class="skeleton" style="height: 120px"></div>
	{:else if !list.length}
		<p class="muted">{t('hol.none')}</p>
	{:else}
		<ul class="list">
			{#each list as h (h.day)}
				<li class="row between wrap holiday" class:off={!h.holiday}>
					<span class="stack tight">
						<span><span class="strong nowrap">{date(h.day)}</span> · {holidayName(h.name) || '—'}</span>
						<span class="row tight wrap">
							{#if !h.confirmed}<span class="badge warn">{t('hol.expected')}</span>{/if}
							{#if h.own && h.holiday}<span class="badge accent">{t('hol.yours')}</span>{/if}
							{#if !h.holiday}<span class="badge">{t('hol.not_holiday')}</span>{/if}
						</span>
					</span>
					{#if manage}
						{#if h.own}
							<button type="button" class="btn sm ghost" onclick={() => undo(h)} disabled={busy}>{t('hol.restore')}</button>
						{:else}
							<button type="button" class="btn sm ghost" onclick={() => switchOff(h)} disabled={busy}>{t('hol.mark_off')}</button>
						{/if}
					{/if}
				</li>
			{/each}
		</ul>
	{/if}
	{#if manage}
		<form class="stack tight add" onsubmit={add} novalidate>
			<h3>{t('hol.add_title')}</h3>
			<div class="grid c3 end">
				<Field id="hol-day" label={t('hol.day')} type="date" bind:value={day} error={errs.day} />
				<Field id="hol-name" label={t('hol.name')} bind:value={name} maxlength={100} error={errs.name} />
				<div class="row"><button class="btn" type="submit" disabled={busy}>{t('hol.add')}</button></div>
			</div>
		</form>
	{/if}
</section>

<style>
	.holiday {
		padding-block: 8px;
		gap: var(--s1);
	}
	.off {
		color: var(--muted);
	}
	.add {
		padding-block-start: var(--s2);
		border-block-start: 1px solid var(--border);
	}
	.end {
		align-items: end;
	}
	h3 {
		font-size: 1rem;
		margin: 0;
	}
</style>
