<script lang="ts">
	// The company's custom fields of one record type inside a form (docs/CUSTOMIZATION.md): one input per
	// field by its type, the field's help, its error from the server, defaults on a new record.
	import { untrack } from 'svelte';
	import { i18n, t, tc } from '#lib/i18n/index.svelte.ts';
	import { fieldsOf, helpOf, labelOf, linkOptions, loadFields, type FieldDef, type RecordType, type Values } from '#lib/custom.ts';
	import Field from './Field.svelte';

	let {
		cid,
		record,
		values = $bindable(),
		errors = {},
		fresh = false,
		idp = 'cf'
	}: { cid: string; record: RecordType; values?: Values; errors?: Record<string, string>; fresh?: boolean; idp?: string } = $props();

	let defs = $state<FieldDef[]>([]);
	let links = $state<Record<string, { value: string; label: string }[]>>({});

	$effect(() => {
		const c = cid;
		untrack(async () => {
			let found: FieldDef[] = [];
			try {
				found = fieldsOf(await loadFields(c), record);
			} catch {
				// No definitions: nothing to show.
			}
			values ??= {};
			defs = found;
			for (const f of defs) {
				if (fresh && values[f.key] === undefined && f.default !== undefined && f.default !== null) values[f.key] = f.default;
				if (f.type === 'link' && f.link && !links[f.link]) links[f.link] = await linkOptions(c, f.link).catch(() => []);
			}
		});
	});

	const err = (f: FieldDef) => {
		const code = errors[`custom_fields.${f.key}`];
		return code === 'locked' ? t('cf.locked') : code ? tc('v', code) : undefined;
	};
	function toggle(f: FieldDef, option: string) {
		const v = (values ??= {});
		const now = Array.isArray(v[f.key]) ? (v[f.key] as string[]) : [];
		v[f.key] = now.includes(option) ? now.filter((o) => o !== option) : f.options.filter((o) => o === option || now.includes(o));
	}
	const choose = $derived(`— ${t('common.none')} —`);
</script>

{#if defs.length && values}
	<fieldset class="stack">
		<legend class="section-title">{t('cf.section')}</legend>
		<div class="grid c2">
			{#each defs as f (f.key)}
				{@const id = `${idp}-${f.key}`}
				{@const label = labelOf(f, i18n.locale)}
				{@const hint = helpOf(f, i18n.locale)}
				{#if f.type === 'choice'}
					<Field {id} {label} bind:value={values[f.key]} options={[{ value: '', label: choose }, ...f.options.map((o) => ({ value: o, label: o }))]} optional={!f.required} {hint} error={err(f)} />
				{:else if f.type === 'link'}
					<Field {id} {label} bind:value={values[f.key]} options={[{ value: '', label: choose }, ...(links[f.link ?? ''] ?? [])]} optional={!f.required} {hint} error={err(f)} />
				{:else if f.type === 'yes_no'}
					<div class="field">
						<span class="label">{label}</span>
						<label class="check"><input {id} type="checkbox" checked={values[f.key] === true} onchange={(e) => ((values ??= {})[f.key] = e.currentTarget.checked)} /><span>{t('cf.yes')}</span></label>
						{#if err(f)}<span class="err" role="alert">{err(f)}</span>{:else if hint}<span class="hint">{hint}</span>{/if}
					</div>
				{:else if f.type === 'multi_choice'}
					<fieldset class="field span2">
						<legend class="label">{label}{#if !f.required}{' '}<span class="opt">({t('common.optional')})</span>{/if}</legend>
						<div class="row wrap options">
							{#each f.options as o (o)}
								<label class="check"><input type="checkbox" checked={Array.isArray(values[f.key]) && (values[f.key] as string[]).includes(o)} onchange={() => toggle(f, o)} /><span dir="auto">{o}</span></label>
							{/each}
						</div>
						{#if err(f)}<span class="err" role="alert">{err(f)}</span>{:else if hint}<span class="hint">{hint}</span>{/if}
					</fieldset>
				{:else}
					<Field
						{id}
						{label}
						bind:value={values[f.key]}
						type={f.type === 'date' ? 'date' : f.type === 'email' ? 'email' : f.type === 'url' ? 'url' : 'text'}
						inputmode={f.type === 'number' ? 'decimal' : undefined}
						dir={['number', 'email', 'url', 'date'].includes(f.type) ? 'ltr' : 'auto'}
						maxlength={f.type === 'text' ? 1000 : undefined}
						optional={!f.required}
						{hint}
						error={err(f)}
					/>
				{/if}
			{/each}
		</div>
	</fieldset>
{/if}

<style>
	.options {
		column-gap: var(--s3);
	}
	legend {
		padding: 0;
	}
</style>
