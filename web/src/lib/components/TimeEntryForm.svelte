<script lang="ts">
	// Log or edit one time entry. Durations accept 1.5, 1:30 or 90m.
	import { del, get, post, put, seen } from '#lib/api.ts';
	import { changedMeanwhile } from '#lib/changed.ts';
	import { errorText, fieldErrors, toast } from '#lib/state.svelte.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { today } from '#lib/format.ts';
	import { formatDuration, parseDuration, type TimeEntry } from '#lib/projects.ts';
	import Field from './Field.svelte';

	let {
		cid,
		projects,
		entry = null,
		projectId = '',
		hourly = true,
		onsaved
	}: {
		cid: string;
		projects: { id: string; name: string }[];
		entry?: TimeEntry | null;
		projectId?: string;
		hourly?: boolean;
		onsaved: () => void;
	} = $props();

	const init = () => ({
		project_id: entry?.project_id ?? projectId ?? projects[0]?.id ?? '',
		date: entry?.date ?? today(),
		duration: entry ? formatDuration(entry.minutes) : '',
		task: entry?.task ?? '',
		description: entry?.description ?? '',
		billable: entry?.billable ?? hourly,
		reprice: false
	});
	let f = $state(init());
	async function reload() {
		entry = await get<TimeEntry>(`/api/companies/${cid}/time-entries/${entry!.id}`);
		[f, error] = [init(), ''];
	}
	// The project of an entry someone moved is another one than the page's.
	const choices = $derived([...projects, ...(entry && !projects.some((p) => p.id === entry!.project_id) ? [{ id: entry.project_id, name: entry.project_name ?? '—' }] : [])]);
	let errors = $state<Record<string, string>>({});
	let error = $state('');
	let busy = $state(false);

	async function submit(e: SubmitEvent) {
		e.preventDefault();
		const minutes = parseDuration(f.duration);
		errors = {};
		if (!f.project_id) errors.project_id = 'required';
		if (!minutes || minutes > 1440) errors.minutes = minutes === null ? 'invalid' : 'out_of_range';
		if (Object.keys(errors).length) return;
		const body = { project_id: f.project_id, date: f.date, minutes, task: f.task.trim() || null, description: f.description.trim() || null, billable: f.billable, reprice: f.reprice, updated_at: entry?.updated_at };
		busy = true;
		error = '';
		try {
			if (entry) await put(`/api/companies/${cid}/time-entries/${entry.id}`, body);
			else await post(`/api/companies/${cid}/time-entries`, body);
			toast(t('pj.entry_saved'));
			onsaved();
		} catch (err) {
			if (entry && (await changedMeanwhile(err, reload))) return;
			error = errorText(err);
			errors = fieldErrors(err);
		} finally {
			busy = false;
		}
	}

	async function remove() {
		const version = seen(entry);
		if (!entry || !(await ask({ title: t('pj.delete_entry'), confirm: t('common.delete'), danger: true }))) return;
		try {
			await del(`/api/companies/${cid}/time-entries/${entry.id}${version}`);
			toast(t('pj.entry_deleted'));
			onsaved();
		} catch (err) {
			if (await changedMeanwhile(err, reload)) return;
			error = errorText(err);
		}
	}
</script>

<form class="stack" onsubmit={submit} novalidate>
	{#if error}<div class="alert danger" role="alert">{error}</div>{/if}
	<div class="grid c2">
		<Field id="te-project" label={t('pj.project')} bind:value={f.project_id} error={errors.project_id} options={choices.map((p) => ({ value: p.id, label: p.name }))} />
		<Field id="te-date" label={t('pj.date')} type="date" bind:value={f.date} error={errors.date} />
		<Field id="te-duration" field="minutes" label={t('pj.duration')} bind:value={f.duration} inputmode="decimal" dir="ltr" placeholder="1:30" hint={t('pj.duration_hint')} error={errors.minutes} />
		<Field id="te-task" label={t('pj.task')} bind:value={f.task} optional />
	</div>
	<Field id="te-desc" label={t('pj.description')} type="textarea" rows={2} bind:value={f.description} optional />
	{#if entry && f.project_id === entry.project_id}
		<label class="check"><input type="checkbox" bind:checked={f.reprice} /><span>{t('pj.reprice')}</span></label>
	{/if}
	{#if hourly}<label class="check"><input type="checkbox" bind:checked={f.billable} /><span>{t('pj.billable')}</span></label>{/if}
	<div class="row end">
		{#if entry}<button type="button" class="btn ghost danger-text" onclick={remove}>{t('common.delete')}</button><span class="grow"></span>{/if}
		<button class="btn primary" type="submit" disabled={busy}>{t('common.save')}</button>
	</div>
</form>

<style>
	.danger-text {
		color: var(--danger);
	}
</style>
