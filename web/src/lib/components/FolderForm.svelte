<script lang="ts">
	// A folder: its name and place, who sees it (an area, named members) and how long it keeps files (docs/FILES.md).
	import { post, put } from '#lib/api.ts';
	import { changedMeanwhile } from '#lib/changed.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { fieldErrors, isAdmin, toastError } from '#lib/state.svelte.ts';
	import { AREAS } from '#lib/access.ts';
	import { folderOption, folderRetention, retentionPresets, tree, type Folder } from '#lib/files.ts';
	import type { Member } from '#lib/types.ts';
	import Field from './Field.svelte';
	import Picker from './Picker.svelte';

	let {
		cid,
		folder,
		folders,
		parent,
		members,
		onsaved,
		onreload
	}: { cid: string; folder: Folder | null; folders: Folder[]; parent: string | null; members: Member[]; onsaved: (f: Folder) => void; onreload: () => Promise<unknown> } = $props();

	// svelte-ignore state_referenced_locally
	const start = folder;
	let name = $state(start?.name ?? '');
	// svelte-ignore state_referenced_locally
	let parentId = $state(start ? (start.parent_id ?? '') : (parent ?? ''));
	let area = $state<string>(start?.area ?? '');
	let chosen = $state<string[]>(start?.members ?? []);
	let retention = $state(folderRetention(start));
	let errors = $state<Record<string, string>>({});
	let busy = $state(false);

	// Not into itself or below itself.
	const places = $derived([
		{ value: '', label: t('fl.top_level') },
		...tree(folders)
			.filter((f) => f.can_write && !isInside(f.id))
			.map((f) => folderOption(f, t('fl.managed')))
	]);
	function isInside(id: string): boolean {
		if (!start) return false;
		for (let cur: string | null = id, n = 0; cur && n < 12; n++) {
			if (cur === start.id) return true;
			cur = folders.find((f) => f.id === cur)?.parent_id ?? null;
		}
		return false;
	}
	const areaOptions = [{ value: '', label: t('fl.access_all') }, ...AREAS.filter((a) => a !== 'files').map((a) => ({ value: a, label: t('fl.access_area', { area: tc('acc.area', a) }) }))];
	const presets = retentionPresets(start);
	const retentionOptions = $derived([
		...presets.map((v) => ({
			value: v,
			label: !v && start?.managed_archive ? t('fl.managed_inherit') : tc('fl.retention', v || 'none')
		})),
		...(retention && !presets.includes(retention) ? [{ value: retention, label: t('fl.retention_n', { n: retention }) }] : [])
	]);
	const people = $derived(members.filter((m) => m.role !== 'cashier' && m.role !== 'employee'));

	function toggle(id: string) {
		chosen = chosen.includes(id) ? chosen.filter((x) => x !== id) : [...chosen, id];
	}

	async function save(e: SubmitEvent) {
		e.preventDefault();
		busy = true;
		errors = {};
		const body = { name, parent_id: parentId || null, area: area || null, members: chosen, retention_years: retention ? Number(retention) : null };
		try {
			const saved = start ? await put<Folder>(`/api/companies/${cid}/files/folders/${start.id}`, { ...body, updated_at: start.updated_at }) : await post<Folder>(`/api/companies/${cid}/files/folders`, body);
			onsaved(saved);
		} catch (err) {
			if (start && (await changedMeanwhile(err, onreload))) return;
			errors = fieldErrors(err);
			if (!Object.keys(errors).length) toastError(err);
		} finally {
			busy = false;
		}
	}
</script>

<form class="stack" onsubmit={save}>
	{#if start?.managed_archive}
		<p class="strong"><bdi>{start.path}</bdi></p>
		<p class="small muted"><bdi>{t('fl.managed_hint')}</bdi></p>
	{:else}
		<Field id="folder-name" label={t('fl.folder_name')} bind:value={name} maxlength={100} error={errors.name} />
		<Field id="folder-parent" label={t('fl.parent')} bind:value={parentId} options={places} error={errors.parent_id} />
	{/if}
	{#if isAdmin() && !start?.managed_archive}
		<Picker id="folder-area" label={t('fl.access')} bind:value={area} options={areaOptions} hint={t('fl.access_hint')} />
		<fieldset class="stack tight">
			<legend class="strong small">{t('fl.members')}</legend>
			<div class="members">
				{#each people as m (m.user_id)}
					<label class="row check"><input type="checkbox" checked={chosen.includes(m.user_id)} onchange={() => toggle(m.user_id)} />{m.name}</label>
				{/each}
			</div>
			<p class="small muted">{t('fl.members_hint')}</p>
			{#if errors.members}<p class="err small" role="alert">{t('v.not_found')}</p>{/if}
		</fieldset>
	{/if}
	{#if isAdmin()}
		<Picker id="folder-retention" label={t('fl.retention')} bind:value={retention} options={retentionOptions} hint={t('fl.retention_hint')} error={errors.retention_years} />
	{:else}
		<p class="small muted">{t('fl.admin_only')}</p>
	{/if}
	<div class="row end">
		<button class="btn primary" disabled={busy}>{t('common.save')}</button>
	</div>
</form>

<style>
	fieldset {
		border: 0;
		padding: 0;
		margin: 0;
	}
	.members {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(180px, 1fr));
		gap: 6px var(--s2);
	}
	.check {
		gap: 8px;
		flex-wrap: nowrap;
	}
	.err {
		color: var(--danger);
	}
</style>
