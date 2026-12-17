<script lang="ts" module>
	export type PickerOption = { value: string; label: string; hint?: string; badge?: string; tone?: 'ok' | 'warn' | 'danger' | 'info'; disabled?: boolean };
</script>

<script lang="ts">
	// Dropdown with a name, a line of detail and a badge per option (ARIA 1.2 select-only combobox):
	// providers, models, presets. Arrows, Home/End, Enter/Space, Escape and Tab work as in a native select.
	import { tc } from '#lib/i18n/index.svelte.ts';

	let {
		id,
		field,
		label,
		value = $bindable(),
		options,
		placeholder = '',
		error,
		hint,
		disabled = false,
		onchange
	}: {
		id: string;
		/** The server's name of the field, where the id does not say it (refusal.ts `hiddenProblems`). */
		field?: string;
		label: string;
		value: string;
		options: PickerOption[];
		placeholder?: string;
		error?: string | null;
		hint?: string;
		disabled?: boolean;
		onchange?: (value: string) => void;
	} = $props();

	let open = $state(false);
	let active = $state(0);
	let list = $state<HTMLUListElement>();
	const selected = $derived(options.find((o) => o.value === value));
	const describedBy = $derived([error ? `${id}-err` : '', hint ? `${id}-hint` : ''].filter(Boolean).join(' ') || undefined);

	let root = $state<HTMLDivElement>();
	// The whole list in view, clear of the fixed bars (`scroll-padding` in app.css), then the active option.
	$effect(() => {
		if (!open) return;
		list?.scrollIntoView({ block: 'nearest' });
		list?.querySelector('.active')?.scrollIntoView({ block: 'nearest' });
	});
	// Safari does not focus a clicked button, so blur alone cannot close the list: a press outside does.
	$effect(() => {
		if (!open) return;
		const outside = (e: PointerEvent) => !root?.contains(e.target as Node) && (open = false);
		document.addEventListener('pointerdown', outside);
		return () => document.removeEventListener('pointerdown', outside);
	});

	function show() {
		if (disabled) return;
		open = true;
		const i = options.findIndex((o) => o.value === value);
		active = i >= 0 ? i : options.findIndex((o) => !o.disabled);
	}
	function choose(i: number) {
		const o = options[i];
		if (!o || o.disabled) return;
		open = false;
		if (o.value !== value) {
			value = o.value;
			onchange?.(o.value);
		}
	}
	// Next enabled option in a direction, staying put at the ends.
	function step(from: number, dir: 1 | -1) {
		for (let i = from + dir; i >= 0 && i < options.length; i += dir) if (!options[i].disabled) return i;
		return from;
	}
	function onkeydown(e: KeyboardEvent) {
		if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
			e.preventDefault();
			if (!open) return show();
			active = step(active, e.key === 'ArrowDown' ? 1 : -1);
		} else if (e.key === 'Home' || e.key === 'End') {
			if (!open) return;
			e.preventDefault();
			active = e.key === 'Home' ? step(-1, 1) : step(options.length, -1);
		} else if (e.key === 'Enter' || e.key === ' ') {
			e.preventDefault();
			if (open) choose(active);
			else show();
		} else if (e.key === 'Escape' && open) {
			e.preventDefault();
			open = false;
		} else if (e.key === 'Tab' && open) {
			choose(active); // like a native select: leaving keeps the highlighted option
		}
	}
</script>

<div class="field">
	<label for={id} id="{id}-label">{label}</label>
	<div class="wrap" bind:this={root}>
		<button
			{id}
			type="button"
			role="combobox"
			class="trigger"
			class:open
			aria-haspopup="listbox"
			aria-expanded={open}
			aria-controls="{id}-list"
			aria-labelledby="{id}-label {id}"
			aria-activedescendant={open && options[active] ? `${id}-o-${active}` : undefined}
			aria-invalid={!!error}
			data-field={field}
			aria-describedby={describedBy}
			{disabled}
			onclick={(e) => (e.currentTarget.focus(), open ? (open = false) : show())}
			onblur={() => (open = false)}
			{onkeydown}
		>
			{#if selected}
				<span class="text">
					<span class="name">{selected.label}</span>
					{#if selected.hint}<span class="sub">{selected.hint}</span>{/if}
				</span>
				{#if selected.badge}<span class="badge {selected.tone ?? ''}">{selected.badge}</span>{/if}
			{:else}
				<span class="text placeholder">{placeholder}</span>
			{/if}
			<svg class="chev" width="12" height="8" viewBox="0 0 12 8" aria-hidden="true"><path d="M1 1.5l5 5 5-5" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" /></svg>
		</button>
		{#if open}
			<!-- Pressing the list (its scrollbar too) keeps focus on the button. -->
			<ul id="{id}-list" role="listbox" aria-labelledby="{id}-label" bind:this={list} onmousedown={(e) => e.preventDefault()}>
				{#each options as o, i (o.value)}
					<li
						id="{id}-o-{i}"
						role="option"
						aria-selected={o.value === value}
						aria-disabled={o.disabled || undefined}
						class:active={i === active}
						onmousedown={(e) => {
							e.preventDefault();
							choose(i);
						}}
						onmousemove={() => !o.disabled && (active = i)}
					>
						<span class="text">
							<span class="name">{o.label}</span>
							{#if o.hint}<span class="sub">{o.hint}</span>{/if}
						</span>
						{#if o.badge}<span class="badge {o.tone ?? ''}">{o.badge}</span>{/if}
						<svg class="tick" width="16" height="16" viewBox="0 0 16 16" aria-hidden="true"><path d="M3.5 8.5l3 3 6-7" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" /></svg>
					</li>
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
	.trigger {
		width: 100%;
		min-height: var(--tap);
		display: flex;
		align-items: center;
		gap: 10px;
		padding: 9px 16px;
		border: 1px solid transparent;
		border-radius: 14px;
		background: var(--surface-2);
		color: var(--text);
		font: inherit;
		text-align: start;
		cursor: pointer;
		transition:
			border-color 0.2s var(--ease),
			box-shadow 0.2s var(--ease);
	}
	.trigger:hover {
		border-color: var(--border-strong);
	}
	.trigger:focus-visible,
	.trigger.open {
		outline: none;
		border-color: var(--accent);
		box-shadow: 0 0 0 4px var(--accent-soft);
	}
	.trigger[aria-invalid='true'] {
		border-color: var(--danger);
	}
	.trigger:disabled {
		opacity: 0.6;
		cursor: default;
	}
	.text {
		flex: 1;
		min-width: 0;
		display: flex;
		flex-direction: column;
		gap: 1px;
	}
	.name {
		overflow-wrap: anywhere;
	}
	.sub {
		font-size: 0.8rem;
		color: var(--muted);
	}
	.placeholder {
		color: var(--faint);
	}
	.chev {
		flex: none;
		color: var(--faint);
		transition: transform 0.2s var(--ease);
	}
	.open .chev {
		transform: rotate(180deg);
	}
	ul {
		position: absolute;
		z-index: 60;
		inset-inline: 0;
		top: calc(100% + 6px);
		max-height: 340px;
		overflow-y: auto;
		margin: 0;
		padding: 6px;
		list-style: none;
		background: var(--surface);
		border: 1px solid var(--border);
		border-radius: var(--radius);
		box-shadow: 0 16px 40px rgb(9 9 11 / 0.16);
		animation: drop 0.14s var(--ease);
	}
	@keyframes drop {
		from {
			opacity: 0;
			transform: translateY(-4px);
		}
	}
	@media (prefers-reduced-motion: reduce) {
		ul {
			animation: none;
		}
	}
	li {
		display: flex;
		align-items: center;
		gap: 10px;
		min-height: 48px;
		padding: 8px 12px;
		border-radius: 12px;
		cursor: pointer;
	}
	li.active {
		background: var(--accent-soft);
	}
	li[aria-selected='true'] .name {
		font-weight: 600;
	}
	li[aria-disabled='true'] {
		cursor: default;
		opacity: 0.55;
	}
	.tick {
		flex: none;
		color: var(--accent);
		visibility: hidden;
	}
	li[aria-selected='true'] .tick {
		visibility: visible;
	}
</style>
