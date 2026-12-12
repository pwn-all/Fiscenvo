<script lang="ts">
	import type { Snippet } from 'svelte';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { isEdit, lightDismiss } from '#lib/dismiss.ts';
	import Icon from './Icon.svelte';

	let {
		open = $bindable(false),
		title,
		wide = false,
		dirty,
		children,
		onclose
	}: {
		open: boolean;
		title: string;
		wide?: boolean;
		/** Whether closing by hand would lose work; by default any edit made since the modal opened. */
		dirty?: boolean;
		children: Snippet;
		onclose?: () => void;
	} = $props();

	let el: HTMLDialogElement;
	let edited = false;

	$effect(() => {
		if (open && !el.open) {
			edited = false;
			el.showModal();
		}
		if (!open && el.open) el.close();
	});

	/** The user closes (backdrop, Esc, ×, swipe): unsaved work is discarded only once they agree. Code closing never asks. */
	async function dismiss() {
		if ((dirty ?? edited) && !(await ask({ title: t('common.discard_title'), body: t('common.discard_body'), confirm: t('common.discard'), danger: true }))) return;
		open = false;
	}

	$effect(() => lightDismiss(el, dismiss));
</script>

<!-- Native <dialog>: focus trap, Esc and inert background for free. -->
<dialog
	bind:this={el}
	class:wide
	aria-labelledby="modal-title"
	oninput={(e) => (edited ||= isEdit(e))}
	onchange={(e) => (edited ||= isEdit(e))}
	onkeydown={(e) => {
		// Esc on unsaved work asks first. Handled on keydown: browsers let a page cancel `cancel` only once per user activation.
		if (e.key === 'Escape' && (dirty ?? edited) && !e.defaultPrevented && !el.querySelector(':popover-open')) {
			e.preventDefault();
			dismiss();
		}
	}}
	oncancel={(e) => {
		// Other close requests (the Android back gesture).
		if (dirty ?? edited) {
			e.preventDefault();
			dismiss();
		}
	}}
	onclose={() => {
		open = false;
		onclose?.();
	}}
>
	{#if open}
		<header data-handle>
			<h2 id="modal-title">{title}</h2>
			<button type="button" class="btn ghost icon" aria-label={t('common.close')} onclick={dismiss}>
				<Icon name="x" />
			</button>
		</header>
		<div class="body">{@render children()}</div>
	{/if}
</dialog>

<style>
	dialog {
		width: min(520px, calc(100vw - 24px));
		max-height: calc(100dvh - 24px);
		padding: 0;
		border: 1px solid var(--border);
		border-radius: 14px;
		background: var(--surface);
		color: var(--text);
		box-shadow: 0 20px 60px rgb(0 0 0 / 0.25);
	}
	dialog.wide {
		width: min(860px, calc(100vw - 24px));
	}
	dialog::backdrop {
		background: rgb(9 9 11 / 0.45);
		backdrop-filter: blur(2px);
	}
	/* The title and × stay in sight while a long form scrolls. */
	header {
		position: sticky;
		top: 0;
		z-index: 1;
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 8px;
		padding: 12px 12px 4px var(--s3);
		background: var(--surface);
	}
	.body {
		padding: var(--s2) var(--s3) var(--s3);
	}
	@media (max-width: 639px) {
		/* A bottom sheet with backdrop left above it to tap; its header is the handle to swipe it down. */
		dialog {
			margin-block-end: 0;
			width: 100vw;
			max-width: 100vw;
			max-height: 88dvh;
			border-radius: 16px 16px 0 0;
		}
		.body {
			padding: var(--s2);
			padding-block-end: calc(var(--s2) + env(safe-area-inset-bottom));
		}
		header {
			padding-block-start: 18px;
			padding-inline-start: var(--s2);
			touch-action: none;
		}
		header::before {
			content: '';
			position: absolute;
			top: 6px;
			inset-inline-start: calc(50% - 20px);
			width: 40px;
			height: 5px;
			border-radius: 3px;
			background: var(--surface-3);
		}
	}
</style>
