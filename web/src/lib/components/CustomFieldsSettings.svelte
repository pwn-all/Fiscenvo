<script lang="ts">
	// Settings → Customize → Custom fields (owners and admins; docs/CUSTOMIZATION.md): one card per record type
	// with its fields, and a dialog to add or change one. Every save sends the whole list.
	import { untrack } from 'svelte';
	import { ask } from '#lib/dialog.svelte.ts';
	import { errorText, fieldErrors, toast } from '#lib/state.svelte.ts';
	import { i18n, t, tc } from '#lib/i18n/index.svelte.ts';
	import { decimalInput } from '#lib/calc.ts';
	import { LINKS, loadDefinitions, saveDefinitions, labelOf, LISTED, PRINTED, RECORDS, TYPES, type FieldDef, type RecordType } from '#lib/custom.ts';
	import SetupCard from './SetupCard.svelte';
	import Modal from './Modal.svelte';
	import Field from './Field.svelte';
	import Picker from './Picker.svelte';
	import Icon from './Icon.svelte';

	let { cid }: { cid: string } = $props();
	let fields = $state<FieldDef[] | null>(null);
	let version = $state<string | null>(null);
	let open = $state<Record<string, boolean>>(Object.fromEntries(RECORDS.map((r) => [r, false])));
	let error = $state('');

	$effect(() => {
		const c = cid;
		fields = null;
		editing = false;
		error = '';
		untrack(async () => {
			try {
				const settings = await loadDefinitions(c, true);
				if (c !== cid) return;
				fields = settings.fields;
				version = settings.updated_at;
			} catch (e) {
				if (c === cid) error = errorText(e);
			}
		});
	});

	// The dialog: a copy of one field (`index` -1: a new one).
	let editing = $state(false);
	let index = $state(-1);
	let form = $state<FieldDef>(blank('customer'));
	let optionsText = $state('');
	let defaultText = $state('');
	let errs = $state<Record<string, string>>({});
	let busy = $state(false);

	function blank(record: RecordType): FieldDef {
		return { key: '', record, label: '', label_ar: '', type: 'text', options: [], link: null, required: false, default: null, help: '', help_ar: '', print: false, list: false };
	}
	function edit(record: RecordType, i: number) {
		index = i;
		form = i >= 0 ? structuredClone($state.snapshot(fields![i])) : blank(record);
		optionsText = form.options.join('\n');
		defaultText = form.default === null || form.default === undefined ? '' : Array.isArray(form.default) ? form.default.join('; ') : String(form.default);
		errs = {};
		editing = true;
	}
	// A key from the label while it is new: lower-case ASCII, digits and _.
	function suggestKey() {
		if (index >= 0) return;
		const k = form.label.toLowerCase().normalize('NFKD').replace(/[^a-z0-9]+/g, '_').replace(/^_+|_+$/g, '').replace(/^[0-9_]+/, '').slice(0, 40);
		form.key = k || form.key;
	}

	async function store(list: FieldDef[], at: number) {
		const c = cid;
		busy = true;
		errs = {};
		try {
			const saved = await saveDefinitions(c, { fields: list, updated_at: version });
			if (c !== cid) return;
			fields = saved.fields;
			version = saved.updated_at;
			toast(t('cf.saved'));
			editing = false;
		} catch (e) {
			// Errors of the edited field, without its `fields.<n>.` prefix.
			const all = fieldErrors(e);
			const prefix = `fields.${at}.`;
			errs = Object.fromEntries(Object.entries(all).filter(([k]) => k.startsWith(prefix)).map(([k, v]) => [k.slice(prefix.length), v]));
			if (!Object.keys(errs).length) toast(errorText(e), 'err');
		} finally {
			busy = false;
		}
	}
	function save(e: SubmitEvent) {
		e.preventDefault();
		const f: FieldDef = { ...$state.snapshot(form) };
		f.options = ['choice', 'multi_choice'].includes(f.type) ? optionsText.split('\n').map((o) => o.trim()).filter(Boolean) : [];
		const d = defaultText.trim();
		f.default = !d || f.type === 'link' ? null : f.type === 'yes_no' ? d === 'yes' : f.type === 'multi_choice' ? d.split(';').map((x) => x.trim()).filter(Boolean) : f.type === 'number' ? decimalInput(d) : d;
		if (!PRINTED.includes(f.record)) f.print = false;
		if (!LISTED.includes(f.record)) f.list = false;
		const list = $state.snapshot(fields ?? []) as FieldDef[];
		const at = index >= 0 ? index : list.length;
		if (index >= 0) list[index] = f;
		else list.push(f);
		store(list, at);
	}
	async function remove() {
		if (!(await ask({ title: t('cf.delete'), body: t('cf.delete_confirm', { label: form.label }), confirm: t('common.delete'), danger: true }))) return;
		const list = ($state.snapshot(fields ?? []) as FieldDef[]).filter((_, i) => i !== index);
		store(list, -1);
	}

	const typeOpts = $derived(TYPES.map((x) => ({ value: x, label: tc('cf.type', x) })));
	const linkOpts = $derived(LINKS.map((x) => ({ value: x, label: tc('cf.link', x) })));
	const of = (r: RecordType) => (fields ?? []).map((f, i) => ({ f, i })).filter((x) => x.f.record === r);
</script>

{#if error}
	<div class="alert danger" role="alert">{error}</div>
{:else if !fields}
	<div class="skeleton" style="height: 200px"></div>
{:else}
	<div class="stack">
		{#each RECORDS as r (r)}
			{@const list = of(r)}
			<SetupCard id="cf-{r}" icon="sliders" title={tc('cf.rec', r)} status={list.length ? list.map((x) => labelOf(x.f, i18n.locale)).join(' · ') : t('cf.none')} done={list.length > 0} bind:open={open[r]}>
				{#if r === 'customer' || r === 'purchase' || r === 'sales' || r === 'employee'}<p class="small muted">{t(`cf.rec.hint.${r}`)}</p>{/if}
				{#if list.length}
					<ul class="fields">
						{#each list as { f, i } (f.key)}
							<li class="row between">
								<span class="stack tight">
									<strong dir="auto">{labelOf(f, i18n.locale)}</strong>
									<span class="small muted">
										{tc('cf.type', f.type)}{#if f.link}{' · '}{tc('cf.link', f.link)}{/if}
										<span dir="ltr"> · {f.key}</span>
									</span>
								</span>
								<span class="row">
									{#if f.required}<span class="badge warn">{t('cf.f.required')}</span>{/if}
									{#if f.print}<span class="badge info">{t('cf.f.print')}</span>{/if}
									{#if f.list && LISTED.includes(f.record)}<span class="badge">{t('cf.f.list')}</span>{/if}
									<button type="button" class="btn ghost icon" aria-label={t('cf.edit')} onclick={() => edit(r, i)}><Icon name="edit" size={18} /></button>
								</span>
							</li>
						{/each}
					</ul>
				{/if}
				<div><button type="button" class="btn" onclick={() => edit(r, -1)}><Icon name="plus" size={18} />{t('cf.add')}</button></div>
			</SetupCard>
		{/each}
		<p class="small muted">{t('cf.pint')}</p>
	</div>
{/if}

<Modal bind:open={editing} title={index >= 0 ? t('cf.edit') : `${t('cf.new')} · ${tc('cf.rec', form.record)}`} wide>
	<form class="stack" onsubmit={save} novalidate>
		<div class="grid c2">
			<Field id="cf-label" label={t('cf.f.label')} bind:value={form.label} maxlength={60} oninput={suggestKey} error={errs.label} />
			<Field id="cf-label-ar" label={t('cf.f.label_ar')} bind:value={form.label_ar} maxlength={60} dir="rtl" optional error={errs.label_ar} />
			<Field id="cf-key" label={t('cf.f.key')} bind:value={form.key} maxlength={40} dir="ltr" readonly={index >= 0} hint={t('cf.f.key_hint')} error={errs.key} />
			<Picker id="cf-type" label={t('cf.f.type')} bind:value={form.type} options={typeOpts} disabled={index >= 0} hint={index >= 0 ? t('cf.type_locked') : undefined} error={errs.type === 'locked' ? t('cf.type_locked') : errs.type} />
		</div>
		{#if form.type === 'choice' || form.type === 'multi_choice'}
			<Field id="cf-options" type="textarea" rows={4} label={t('cf.f.options')} bind:value={optionsText} dir="auto" hint={t('cf.f.options_hint')} error={errs.options} />
		{/if}
		{#if form.type === 'link'}
			<Field id="cf-link" label={t('cf.f.link')} bind:value={form.link} options={linkOpts} disabled={index >= 0} error={errs.link} />
		{:else}
			<Field id="cf-default" label={t('cf.f.default')} bind:value={defaultText} optional dir="auto" hint={form.type === 'yes_no' ? `yes / no` : form.type === 'date' ? 'YYYY-MM-DD' : undefined} error={errs.default} />
		{/if}
		<div class="grid c2">
			<Field id="cf-help" label={t('cf.f.help')} bind:value={form.help} maxlength={200} optional error={errs.help} />
			<Field id="cf-help-ar" label={t('cf.f.help_ar')} bind:value={form.help_ar} maxlength={200} dir="rtl" optional error={errs.help_ar} />
		</div>
		<div class="stack tight">
			<label class="check"><input type="checkbox" bind:checked={form.required} /><span class="stack tight"><span>{t('cf.f.required')}</span><span class="small muted">{t('cf.f.required_hint')}</span></span></label>
			{#if PRINTED.includes(form.record)}
				<label class="check"><input type="checkbox" bind:checked={form.print} /><span class="stack tight"><span>{t('cf.f.print')}</span><span class="small muted">{t(`cf.f.print_${form.record as 'sales' | 'item' | 'delivery'}`)}</span></span></label>
			{/if}
			{#if LISTED.includes(form.record)}
				<label class="check"><input type="checkbox" bind:checked={form.list} /><span class="stack tight"><span>{t('cf.f.list')}</span><span class="small muted">{t('cf.f.list_hint')}</span></span></label>
			{/if}
		</div>
		<div class="row between">
			{#if index >= 0}<button type="button" class="btn ghost danger" onclick={remove} disabled={busy}><Icon name="trash" size={18} />{t('cf.delete')}</button>{:else}<span></span>{/if}
			<div class="row">
				<button type="button" class="btn" onclick={() => (editing = false)}>{t('common.cancel')}</button>
				<button type="submit" class="btn primary" disabled={busy}>{busy ? t('common.loading') : t('common.save')}</button>
			</div>
		</div>
	</form>
</Modal>

<style>
	.fields {
		list-style: none;
		margin: 0;
		padding: 0;
	}
	.fields li {
		padding-block: var(--s1);
		border-block-end: 1px solid var(--border);
	}
</style>
