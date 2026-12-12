<script lang="ts">
	// A record's custom fields on its detail page (docs/CUSTOMIZATION.md), and editing them in place, which is
	// how an issued invoice changes the fields it did not print.
	import { untrack } from 'svelte';
	import { put } from '#lib/api.ts';
	import { safeUrl } from '#lib/validators.ts';
	import { errorText, fieldErrors, toast } from '#lib/state.svelte.ts';
	import { i18n, t } from '#lib/i18n/index.svelte.ts';
	import { display, fieldsOf, labelOf, linkNames, loadFields, pruneValues, RECORD_OF, type FieldDef, type ObjectKey, type RecordType, type Values } from '#lib/custom.ts';
	import CustomFields from './CustomFields.svelte';
	import Icon from './Icon.svelte';

	let {
		cid,
		object,
		id,
		values = {},
		editable = false,
		onsaved
	}: { cid: string; object: ObjectKey; id: string; values?: Values; editable?: boolean; onsaved?: (v: Values) => void } = $props();

	// Only objects with custom fields have values to show.
	const record = $derived(RECORD_OF[object] as RecordType);
	let defs = $state<FieldDef[]>([]);
	let names = $state<Record<string, string>>({});
	let shown = $state<Values>({});
	let editing = $state(false);
	let draft = $state<Values>({});
	let errors = $state<Record<string, string>>({});
	let error = $state('');
	let busy = $state(false);

	$effect(() => {
		shown = { ...(values ?? {}) };
	});
	$effect(() => {
		const c = cid;
		untrack(async () => {
			defs = fieldsOf(await loadFields(c).catch(() => []), record);
			names = await linkNames(c, defs);
		});
	});
	const filled = $derived(defs.filter((f) => shown[f.key] !== undefined && shown[f.key] !== null && shown[f.key] !== ''));

	function edit() {
		draft = structuredClone($state.snapshot(pruneValues(defs, record, shown)));
		errors = {};
		error = '';
		editing = true;
	}
	async function save() {
		busy = true;
		try {
			// Cleared fields are sent as null so the server removes them.
			const body: Values = Object.fromEntries(defs.map((f) => [f.key, null]));
			Object.assign(body, pruneValues(defs, record, draft));
			const r = await put<{ custom_fields: Values }>(`/api/companies/${cid}/custom-fields/values/${object}/${id}`, { values: body });
			shown = r.custom_fields;
			editing = false;
			toast(t('cf.values_saved'));
			onsaved?.(r.custom_fields);
		} catch (e) {
			errors = fieldErrors(e);
			error = errorText(e);
		} finally {
			busy = false;
		}
	}
</script>

{#if defs.length && (filled.length || editable)}
	<section class="card stack" aria-labelledby="cf-{id}">
		<div class="row between head">
			<h2 id="cf-{id}">{t('cf.section')}</h2>
			{#if editable && !editing}<button type="button" class="btn sm ghost" onclick={edit}><Icon name="edit" size={16} />{t('cf.edit_values')}</button>{/if}
		</div>
		{#if editing}
			{#if error}<div class="alert danger" role="alert">{error}</div>{/if}
			<CustomFields {cid} {record} bind:values={draft} {errors} idp="cfv-{id}" />
			<div class="row end">
				<button type="button" class="btn" onclick={() => (editing = false)}>{t('common.cancel')}</button>
				<button type="button" class="btn primary" onclick={save} disabled={busy}>{busy ? t('common.loading') : t('common.save')}</button>
			</div>
		{:else if filled.length}
			<dl class="kv">
				{#each filled as f (f.key)}
					<dt>{labelOf(f, i18n.locale)}</dt>
					<dd dir="auto">
						{#if f.type === 'url'}<a href={safeUrl(String(shown[f.key]))} target="_blank" rel="noopener noreferrer" dir="ltr">{shown[f.key]}</a>
						{:else}{display(f, shown[f.key], (b) => t(b ? 'cf.yes' : 'cf.no'), names)}{/if}
					</dd>
				{/each}
			</dl>
		{:else}
			<p class="small muted">—</p>
		{/if}
	</section>
{/if}

<style>
	.head {
		flex-wrap: nowrap;
	}
	.head h2 {
		white-space: nowrap;
	}
	.kv {
		display: grid;
		grid-template-columns: minmax(120px, max-content) minmax(0, 1fr);
		gap: var(--s1) var(--s3);
		margin: 0;
	}
	.kv dt {
		color: var(--muted);
		font-size: 0.9rem;
	}
	.kv dd {
		margin: 0;
		overflow-wrap: anywhere;
	}
</style>
