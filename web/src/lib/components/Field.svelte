<script lang="ts">
	// Labelled input with hint and translated error. Covers text-like inputs and selects.
	import { t, tc } from '#lib/i18n/index.svelte.ts';

	type Option = { value: string | number; label: string };
	let {
		id,
		field,
		label,
		value = $bindable(),
		type = 'text',
		options,
		error,
		hint,
		optional = false,
		placeholder,
		autocomplete,
		inputmode,
		decimal = false,
		maxlength,
		dir,
		readonly = false,
		disabled = false,
		rows,
		step,
		min,
		max,
		oninput,
		onblur
	}: {
		id: string;
		/** The server's name of the field, where the id does not say it (refusal.ts `hiddenProblems`). */
		field?: string;
		label: string;
		value: any;
		type?: string;
		options?: Option[];
		error?: string | null;
		hint?: string;
		optional?: boolean;
		placeholder?: string;
		autocomplete?: any;
		inputmode?: any;
		/** An amount that can be negative: a phone's decimal keys have no minus sign, so `inputmode` does not say it. */
		decimal?: boolean;
		maxlength?: number;
		dir?: 'ltr' | 'rtl' | 'auto';
		readonly?: boolean;
		disabled?: boolean;
		rows?: number;
		step?: string;
		min?: string;
		max?: string;
		oninput?: () => void;
		onblur?: () => void;
	} = $props();

	const describedBy = $derived([error ? `${id}-err` : '', hint ? `${id}-hint` : ''].filter(Boolean).join(' ') || undefined);
	// Amounts read left to right in Arabic too: "-100" stays "-100" while typed.
	const textDir = $derived(dir ?? (inputmode === 'decimal' || decimal ? 'ltr' : undefined));
</script>

<div class="field">
	<label for={id}>
		{label}
		{#if optional}<span class="opt">({t('common.optional')})</span>{/if}
	</label>
	{#if options}
		<select {id} data-field={field} bind:value aria-invalid={!!error} aria-describedby={describedBy} {disabled} onchange={oninput}>
			{#if placeholder}<option value="" disabled>{placeholder}</option>{/if}
			{#each options as o (o.value)}<option value={o.value}>{o.label}</option>{/each}
		</select>
	{:else if type === 'textarea'}
		<textarea {id} data-field={field} bind:value aria-invalid={!!error} aria-describedby={describedBy} {placeholder} {maxlength} {readonly} {disabled} {dir} rows={rows ?? 3} {oninput} {onblur}></textarea>
	{:else}
		<input
			{id}
			data-field={field}
			{type}
			bind:value
			aria-invalid={!!error}
			aria-describedby={describedBy}
			{placeholder}
			{autocomplete}
			{inputmode}
			data-decimal={decimal || undefined}
			{maxlength}
			{readonly}
			{disabled}
			dir={textDir}
			{step}
			{min}
			{max}
			{oninput}
			{onblur}
		/>
	{/if}
	{#if error}<span class="err" id="{id}-err" role="alert">{tc('v', error)}</span>{/if}
	{#if hint && !error}<span class="hint" id="{id}-hint">{hint}</span>{/if}
</div>
