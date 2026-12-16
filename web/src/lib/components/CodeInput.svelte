<script lang="ts">
	// A 6-digit one-time code (authenticator app or email) as six boxes, one labelled group for screen readers; the
	// rules are in lib/otp.ts. The sixth digit submits the form when its submit button is enabled (the button
	// stays). After a wrong code the page calls `clear()`: the boxes empty and the first one takes the focus.
	import { onMount, tick } from 'svelte';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { CODE_LENGTH, complete, enter, press, type Boxes } from '#lib/otp.ts';

	let {
		id,
		label,
		value = $bindable(''),
		hint,
		error,
		autofocus = false
	}: { id: string; label: string; value: string; hint?: string; error?: string | null; autofocus?: boolean } = $props();

	const fromValue = (v: string) => Array.from({ length: CODE_LENGTH }, (_, i) => v[i] ?? '');
	let boxes = $state(fromValue(value));
	const inputs: HTMLInputElement[] = [];
	const describedBy = $derived([error ? `${id}-err` : '', hint ? `${id}-hint` : ''].filter(Boolean).join(' ') || undefined);

	onMount(() => {
		if (autofocus) inputs[0]?.focus();
	});
	// The page set the value itself (emptied it after a success, or to ask for a new code).
	$effect(() => {
		if (value !== boxes.join('')) boxes = fromValue(value);
	});
	export function clear() {
		apply({ boxes: fromValue(''), focus: 0 }, false);
	}

	function apply(next: Boxes, typed: boolean) {
		boxes = next.boxes;
		value = boxes.join('');
		inputs[next.focus]?.focus();
		if (typed && complete(boxes)) void submit();
	}
	async function submit() {
		await tick(); // the page enables its button from the new value
		const form = inputs[0]?.form;
		const button = form?.querySelector<HTMLButtonElement>('button[type="submit"]');
		if (form && button && !button.disabled) form.requestSubmit(button);
	}

	function oninput(e: Event, at: number) {
		const el = e.currentTarget as HTMLInputElement;
		const { inputType, data } = e as InputEvent;
		if (inputType?.startsWith('delete')) apply({ boxes: boxes.map((d, i) => (i === at ? '' : d)), focus: at }, false);
		// A typed digit is `data` (the box may still hold the old one); a filled-in code replaces the whole value.
		else apply(enter(boxes, at, inputType === 'insertText' && data ? data : el.value), true);
		el.value = boxes[at] ?? ''; // drops a typed letter, which changes no state
	}
	function onpaste(e: ClipboardEvent, at: number) {
		e.preventDefault();
		apply(enter(boxes, at, e.clipboardData?.getData('text') ?? ''), true);
	}
	function onkeydown(e: KeyboardEvent, at: number) {
		if (e.ctrlKey || e.metaKey || e.altKey) return;
		const next = press(boxes, at, e.key);
		if (!next) return;
		e.preventDefault();
		apply(next, false);
	}
</script>

<div class="field">
	<label for={id} id="{id}-label">{label}</label>
	<div class="boxes" role="group" aria-labelledby="{id}-label" aria-describedby={describedBy} dir="ltr">
		{#each boxes as digit, i (i)}
			<input
				bind:this={inputs[i]}
				id={i === 0 ? id : undefined}
				value={digit}
				inputmode="numeric"
				autocomplete={i === 0 ? 'one-time-code' : 'off'}
				aria-label={t('otp.digit', { n: i + 1, total: CODE_LENGTH })}
				aria-invalid={!!error}
				onfocus={(e) => e.currentTarget.select()}
				oninput={(e) => oninput(e, i)}
				onpaste={(e) => onpaste(e, i)}
				onkeydown={(e) => onkeydown(e, i)}
			/>
		{/each}
	</div>
	{#if error}<span class="err" id="{id}-err" role="alert">{tc('v', error)}</span>{/if}
	{#if hint && !error}<span class="hint" id="{id}-hint">{hint}</span>{/if}
</div>

<style>
	.boxes {
		display: grid;
		grid-template-columns: repeat(6, minmax(0, 1fr));
		gap: 8px;
		max-width: 400px;
	}
	input {
		min-height: 56px;
		padding: 0;
		text-align: center;
		font-size: 1.4rem;
		font-weight: 550;
		font-variant-numeric: tabular-nums;
		caret-color: var(--accent);
	}
</style>
