<script lang="ts">
	// Settings → Accounting → Tracking dimensions (B115, docs/DIMENSIONS.md): admins name the dimensions and their values,
	// archive what is no longer used (never delete: earlier records keep it) and choose where a value is required.
	import { get, post, put } from '#lib/api.ts';
	import { changedMeanwhile, present } from '#lib/changed.ts';
	import { errorText, fieldErrors, isAdmin, toast } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { dimensionsOf, KINDS, type Dimension } from '#lib/dimensions.ts';
	import Field from '#lib/components/Field.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import Icon from '#lib/components/Icon.svelte';

	let { cid }: { cid: string } = $props();

	let list = $state<Dimension[]>([]);
	let error = $state('');
	let open = $state(false);
	let busy = $state(false);
	let errors = $state<Record<string, string>>({});
	let form = $state<{ id?: string; updated_at?: string; name: string; values: { id?: string; name: string; archived: boolean }[]; required_on: string[]; archived: boolean }>({ name: '', values: [], required_on: [], archived: false });
	const active = $derived(list.filter((d) => !d.archived).length);

	async function load() {
		try {
			list = await get<Dimension[]>(`/api/companies/${cid}/dimensions`);
		} catch (e) {
			error = errorText(e);
		}
	}
	$effect(() => {
		load();
	});

	function edit(d?: Dimension) {
		errors = {};
		form = d
			? { id: d.id, updated_at: d.updated_at, name: d.name, values: d.values.map((v) => ({ id: v.id, name: v.name, archived: !!v.archived })), required_on: [...(d.required_on ?? [])], archived: !!d.archived }
			: { name: '', values: [{ name: '', archived: false }, { name: '', archived: false }], required_on: [], archived: false };
		open = true;
	}

	async function save(e: SubmitEvent) {
		e.preventDefault();
		busy = true;
		errors = {};
		try {
			// Values never saved and left empty are dropped; saved ones are kept (the server never deletes them).
			const body = { ...form, values: form.values.filter((v) => v.id || v.name.trim()) };
			if (form.id) await put(`/api/companies/${cid}/dimensions/${form.id}`, body);
			else await post(`/api/companies/${cid}/dimensions`, body);
			toast(t('dim.saved'));
			open = false;
			await dimensionsOf(cid, true);
			await load();
		} catch (err) {
			const { id } = form;
			if (id && (await changedMeanwhile(err, async () => (await load(), edit(present(list, id)))))) return;
			errors = fieldErrors(err);
			if (!Object.keys(errors).length) error = errorText(err);
		} finally {
			busy = false;
		}
	}
</script>

<section class="card stack">
	<div class="row between wrap">
		<h2>{t('dim.title')}</h2>
		{#if isAdmin()}
			<button class="btn" disabled={active >= 4} onclick={() => edit()}><Icon name="plus" size={18} />{t('dim.add')}</button>
		{/if}
	</div>
	<p class="small muted">{t('dim.intro')}</p>
	{#if error}<p class="alert danger small" role="alert">{error}</p>{/if}
	{#if !list.length}
		<p class="empty small">{t('dim.empty')}</p>
	{:else}
		<ul class="dims">
			{#each list as d (d.id)}
				<li class="row between wrap" class:muted={d.archived}>
					<div class="stack tight">
						<span class="strong">{d.name}{#if d.archived}{' '}<span class="badge">{t('dim.archived')}</span>{/if}</span>
						<span class="chips">
							{#each d.values as v (v.id)}<span class="badge" class:muted={v.archived}>{v.name}</span>{/each}
						</span>
						{#if d.required_on?.length}<span class="small muted">{t('dim.required')}: {d.required_on.map((k) => tc('dim.kind', k)).join(', ')}</span>{/if}
					</div>
					{#if isAdmin()}<button class="btn sm" onclick={() => edit(d)}>{t('dim.edit')}</button>{/if}
				</li>
			{/each}
		</ul>
	{/if}
	{#if active >= 4}<p class="small muted">{t('dim.max')}</p>{/if}
</section>

<Modal bind:open title={form.id ? t('dim.edit') : t('dim.add')}>
	<form class="stack" onsubmit={save} novalidate>
		<Field id="dim-name" label={t('dim.name')} bind:value={form.name} maxlength={60} hint={t('dim.name_hint')} error={errors.name} />
		<fieldset class="stack tight">
			<legend class="strong">{t('dim.values')}</legend>
			{#each form.values as v, i (i)}
				<div class="row value">
					<Field id="dim-value-{i}" label={t('dim.value_name', { n: i + 1 })} bind:value={v.name} maxlength={60} error={errors[`values.${i}.name`] ?? errors[`values.${i}.id`]} />
					{#if v.id}<label class="check small"><input type="checkbox" bind:checked={v.archived} /><span>{t('dim.archived')}</span></label>{/if}
				</div>
			{/each}
			<div><button type="button" class="btn sm" onclick={() => form.values.push({ name: '', archived: false })}><Icon name="plus" size={16} />{t('dim.value_add')}</button></div>
			<p class="hint">{t('dim.archived_hint')}</p>
			{#if errors.values}<p class="err">{tc('v', errors.values)}</p>{/if}
		</fieldset>
		<fieldset class="stack tight">
			<legend class="strong">{t('dim.required')}</legend>
			<div class="row wrap">
				{#each KINDS as k (k)}
					<label class="check"><input type="checkbox" checked={form.required_on.includes(k)} onchange={(e) => (form.required_on = e.currentTarget.checked ? [...form.required_on, k] : form.required_on.filter((x) => x !== k))} /><span>{t(`dim.kind.${k}`)}</span></label>
				{/each}
			</div>
			<p class="hint">{t('dim.required_hint')}</p>
		</fieldset>
		{#if form.id}<label class="check"><input type="checkbox" bind:checked={form.archived} /><span>{t('dim.archive_all')}</span></label>{/if}
		<div class="row end"><button class="btn primary" disabled={busy}>{t('common.save')}</button></div>
	</form>
</Modal>

<style>
	.dims {
		list-style: none;
		margin: 0;
		padding: 0;
		display: grid;
		gap: 0.75rem;
	}
	.dims li {
		border-block-start: 1px solid var(--border);
		padding-block-start: 0.75rem;
		gap: 0.5rem;
	}
	.chips {
		display: flex;
		flex-wrap: wrap;
		gap: 0.25rem;
	}
	.value {
		align-items: end;
		gap: 0.75rem;
	}
	.value :global(.field) {
		flex: 1;
	}
	fieldset {
		border: 0;
		padding: 0;
		margin: 0;
	}
</style>
