<script lang="ts">
	// Searchable country picker (ARIA 1.2 combobox): names and flags, UAE and GCC first.
	import { i18n, t, tc } from '#lib/i18n/index.svelte.ts';
	import { countryName, countryOptions, flag } from '#lib/countries.ts';

	let {
		id,
		field,
		label,
		value = $bindable(),
		error,
		hint,
		optional = false,
		disabled = false,
		onchange
	}: {
		id: string;
		/** The server's name of the field, where the id does not say it (refusal.ts `hiddenProblems`). */
		field?: string;
		label: string;
		value: string | undefined;
		error?: string | null;
		hint?: string;
		optional?: boolean;
		disabled?: boolean;
		onchange?: (code: string) => void;
	} = $props();

	const options = $derived(countryOptions(i18n.locale));
	let open = $state(false);
	let typing = $state(false);
	let query = $state('');
	let active = $state(0);
	let list = $state<HTMLUListElement>();

	const display = (code?: string) => (code ? `${flag(code)}  ${countryName(code, i18n.locale)}` : '');
	const shown = $derived.by(() => {
		const q = query.trim().toLowerCase();
		if (!typing || !q) return options;
		return options.filter(
			(o) => o.name.toLowerCase().includes(q) || o.code.toLowerCase() === q || countryName(o.code, 'en').toLowerCase().includes(q)
		);
	});
	const describedBy = $derived([error ? `${id}-err` : '', hint ? `${id}-hint` : ''].filter(Boolean).join(' ') || undefined);

	$effect(() => {
		if (open) list?.querySelector('.active')?.scrollIntoView({ block: 'nearest' });
	});

	function show() {
		if (disabled) return;
		open = true;
		active = Math.max(0, shown.findIndex((o) => o.code === value));
	}
	function close() {
		open = false;
		typing = false;
		query = '';
	}
	function choose(code: string) {
		value = code;
		close();
		onchange?.(code);
	}
	function onkeydown(e: KeyboardEvent) {
		const last = shown.length - 1;
		if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
			e.preventDefault();
			if (!open) return show();
			active = e.key === 'ArrowDown' ? Math.min(active + 1, last) : Math.max(active - 1, 0);
		} else if ((e.key === 'Home' || e.key === 'End') && open) {
			e.preventDefault();
			active = e.key === 'Home' ? 0 : last;
		} else if (e.key === 'Enter' && open && shown[active]) {
			e.preventDefault();
			choose(shown[active].code);
		} else if (e.key === 'Escape' && open) {
			e.preventDefault();
			close();
		}
	}
</script>

<div class="field">
	<label for={id}>
		{label}
		{#if optional}<span class="opt">({t('common.optional')})</span>{/if}
	</label>
	<div class="wrap">
		<input
			{id}
			type="text"
			role="combobox"
			aria-expanded={open}
			aria-controls="{id}-list"
			aria-autocomplete="list"
			aria-activedescendant={open && shown[active] ? `${id}-o-${shown[active].code}` : undefined}
			aria-invalid={!!error}
			data-field={field}
			aria-describedby={describedBy}
			autocomplete="off"
			spellcheck="false"
			{disabled}
			value={typing ? query : display(value)}
			oninput={(e) => {
				query = e.currentTarget.value;
				typing = true;
				open = true;
				active = 0;
			}}
			onfocus={(e) => e.currentTarget.select()}
			onclick={() => !open && show()}
			onblur={close}
			{onkeydown}
		/>
		<span class="chev" aria-hidden="true">▾</span>
		{#if open}
			<ul id="{id}-list" role="listbox" aria-label={label} bind:this={list}>
				{#each shown as o, i (o.code)}
					<li
						id="{id}-o-{o.code}"
						role="option"
						tabindex="-1"
						aria-selected={o.code === value}
						class:active={i === active}
						onmousedown={(e) => {
							e.preventDefault();
							choose(o.code);
						}}
						onmousemove={() => (active = i)}
					>
						<span class="flag" aria-hidden="true">{o.flag}</span>
						<span class="name">{o.name}</span>
						<span class="code">{o.code}</span>
					</li>
				{:else}
					<li class="none" role="option" aria-selected="false" aria-disabled="true">{t('country.none')}</li>
				{/each}
			</ul>
		{/if}
	</div>
	{#if error}<span class="err" id="{id}-err" role="alert">{tc('v', error)}</span>{/if}
	{#if hint && !error}<span class="hint" id="{id}-hint">{hint}</span>{/if}
</div>

<style>
	.wrap {
		position: relative;
	}
	input {
		width: 100%;
		padding-inline-end: 36px;
	}
	.chev {
		position: absolute;
		inset-inline-end: 12px;
		top: 50%;
		transform: translateY(-50%);
		color: var(--faint);
		pointer-events: none;
	}
	ul {
		position: absolute;
		z-index: 60;
		inset-inline: 0;
		top: calc(100% + 4px);
		max-height: 280px;
		overflow-y: auto;
		margin: 0;
		padding: 4px;
		list-style: none;
		background: var(--surface);
		border: 1px solid var(--border);
		border-radius: var(--radius);
		box-shadow: 0 12px 32px rgb(9 9 11 / 0.14);
	}
	li {
		display: flex;
		align-items: center;
		gap: 10px;
		min-height: 40px;
		padding: 0 10px;
		border-radius: 8px;
		cursor: pointer;
	}
	li.active {
		background: var(--accent-soft);
	}
	li[aria-selected='true'] {
		font-weight: 600;
	}
	.flag {
		font-size: 1.15rem;
		line-height: 1;
	}
	.name {
		flex: 1;
		min-width: 0;
	}
	.code {
		color: var(--faint);
		font-size: 0.8rem;
		font-variant-numeric: tabular-nums;
	}
	.none {
		color: var(--muted);
		cursor: default;
	}
</style>
