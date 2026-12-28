<script lang="ts">
	// The member's week: a row per project, hours per day. Each cell saves on change.
	import { get, put } from '#lib/api.ts';
	import { changedMeanwhile } from '#lib/changed.ts';
	import { latest } from '#lib/latest.ts';
	import { toastError } from '#lib/state.svelte.ts';
	import { intlLocale, t } from '#lib/i18n/index.svelte.ts';
	import { addDays, date, today } from '#lib/format.ts';
	import { formatDuration, parseDuration, type Timesheet } from '#lib/projects.ts';
	import Icon from './Icon.svelte';

	let { cid, version = 0 }: { cid: string; version?: number } = $props();

	let week = $state(today());
	let sheet = $state<Timesheet | null>(null);
	let extra = $state<{ project_id: string; name: string }[]>([]);
	let adding = $state('');
	let bad = $state<string | null>(null);

	const last = latest();
	async function load(w: string) {
		try {
			sheet = await last(get<Timesheet>(`/api/companies/${cid}/timesheet?week=${w}`));
			extra = extra.filter((x) => !sheet!.rows.some((r) => r.project_id === x.project_id));
		} catch (e) {
			toastError(e);
		}
	}
	$effect(() => {
		void version; // reload when the timer or entries change elsewhere
		load(week);
	});

	const dayName = (d: string) => new Date(d + 'T12:00:00Z').toLocaleDateString(intlLocale(), { weekday: 'short', timeZone: 'UTC' });
	const dayNum = (d: string) => new Date(d + 'T12:00:00Z').toLocaleDateString(intlLocale(), { day: 'numeric', timeZone: 'UTC' });
	const rows = $derived([
		...(sheet?.rows ?? []),
		...extra.map((x) => ({ ...x, status: 'active' as const, minutes: 0, cells: (sheet?.days ?? []).map((d) => ({ date: d, minutes: 0, entries: 0, updated_at: null, locked: false })) }))
	]);
	const addable = $derived((sheet?.projects ?? []).filter((p) => !rows.some((r) => r.project_id === p.id)));

	async function save(project_id: string, cell: Timesheet['rows'][number]['cells'][number], input: HTMLInputElement) {
		const { date: day, minutes: before } = cell;
		const minutes = parseDuration(input.value);
		const key = `${project_id}:${day}`;
		if (minutes === null || minutes > 1440) {
			bad = key;
			return;
		}
		bad = null;
		if (minutes === before) return;
		try {
			sheet = await put<Timesheet>(`/api/companies/${cid}/timesheet`, { project_id, date: day, minutes, entries: cell.entries, updated_at: cell.updated_at });
			extra = extra.filter((x) => !sheet!.rows.some((r) => r.project_id === x.project_id));
		} catch (e) {
			input.value = before ? formatDuration(before) : '';
			if (await changedMeanwhile(e, () => load(week))) return;
			toastError(e);
		}
	}

	function addRow() {
		const p = addable.find((x) => x.id === adding);
		if (p) extra = [...extra, { project_id: p.id, name: p.name }];
		adding = '';
	}
</script>

<section class="card stack">
	<div class="row between">
		<div class="row">
			<button class="btn ghost icon prev" aria-label={t('pj.prev_week')} onclick={() => (week = addDays(sheet?.start ?? week, -7))}><Icon name="chevron" size={18} /></button>
			<strong>{t('pj.week_of', { date: date(sheet?.start ?? week) })}</strong>
			<button class="btn ghost icon" aria-label={t('pj.next_week')} onclick={() => (week = addDays(sheet?.start ?? week, 7))}><Icon name="chevron" size={18} /></button>
			<button class="btn sm ghost" onclick={() => (week = today())}>{t('pj.this_week')}</button>
		</div>
		<span class="muted small">{t('pj.ts_hint')}</span>
	</div>

	{#if !sheet}
		<div class="skeleton" style="height: 160px"></div>
	{:else}
		<div class="table-wrap">
			<table class="table sheet">
				<thead>
					<tr>
						<th scope="col">{t('pj.project')}</th>
						{#each sheet.days as d (d)}<th scope="col" class="day" class:today={d === today()}><span>{dayName(d)}</span> <span class="muted">{dayNum(d)}</span></th>{/each}
						<th scope="col" class="day">{t('pj.total')}</th>
					</tr>
				</thead>
				<tbody>
					{#each rows as r (r.project_id)}
						<tr>
							<th scope="row" class="name"><a href="/c/{cid}/projects/{r.project_id}">{r.name}</a></th>
							{#each r.cells as c (c.date)}
								<td class="day">
									<input
										class="cell"
										class:bad={bad === `${r.project_id}:${c.date}`}
										value={c.minutes ? formatDuration(c.minutes) : ''}
										inputmode="decimal"
										dir="ltr"
										disabled={c.locked}
										title={c.locked ? t('pj.cell_locked') : undefined}
										aria-label="{r.name} · {date(c.date)}"
										onchange={(e) => save(r.project_id, c, e.currentTarget)}
									/>
								</td>
							{/each}
							<td class="day num strong">{formatDuration(r.minutes)}</td>
						</tr>
					{:else}
						<tr><td colspan="9" class="muted small">{t('pj.ts_empty')}</td></tr>
					{/each}
				</tbody>
				<tfoot>
					<tr>
						<th scope="row">{t('pj.total')}</th>
						{#each sheet.totals as m, i (i)}<td class="day num">{m ? formatDuration(m) : ''}</td>{/each}
						<td class="day num strong">{formatDuration(sheet.minutes)}</td>
					</tr>
				</tfoot>
			</table>
		</div>
		{#if addable.length}
			<div class="row">
				<label class="sr-only" for="ts-add">{t('pj.add_row')}</label>
				<select id="ts-add" bind:value={adding} onchange={addRow}>
					<option value="">{t('pj.add_row')}…</option>
					{#each addable as p (p.id)}<option value={p.id}>{p.name}</option>{/each}
				</select>
			</div>
		{/if}
	{/if}
</section>

<style>
	.sheet {
		min-width: 720px;
	}
	.sheet .day {
		text-align: center;
		width: 9%;
	}
	.sheet th.today {
		color: var(--accent);
	}
	.sheet .name {
		max-width: 220px;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		font-weight: 500;
	}
	.cell {
		width: 100%;
		min-width: 56px;
		padding: 6px 4px;
		text-align: center;
	}
	.cell.bad {
		border-color: var(--danger);
	}
	.prev :global(svg) {
		transform: scaleX(-1);
	}
	:global([dir='rtl']) .prev :global(svg) {
		transform: none;
	}
	tfoot th,
	tfoot td {
		border-block-end: 0;
	}
	#ts-add {
		max-width: 280px;
	}
</style>
