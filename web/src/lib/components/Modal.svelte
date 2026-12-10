<script lang="ts">
	import type { Snippet } from 'svelte';
	import { t } from '#lib/i18n/index.svelte.ts';
	import Icon from './Icon.svelte';

	let {
		open = $bindable(false),
		title,
		wide = false,
		children,
		onclose
	}: { open: boolean; title: string; wide?: boolean; children: Snippet; onclose?: () => void } = $props();

	let el: HTMLDialogElement;

	$effect(() => {
		if (open && !el.open) el.showModal();
		if (!open && el.open) el.close();
	});
</script>

<!-- Native <dialog>: focus trap, Esc and inert background for free. -->
<dialog
	bind:this={el}
	class:wide
	aria-labelledby="modal-title"
	onclose={() => {
		open = false;
		onclose?.();
	}}
>
	{#if open}
		<header>
			<h2 id="modal-title">{title}</h2>
			<button type="button" class="btn ghost icon" aria-label={t('common.close')} onclick={() => (open = false)}>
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
	header {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 8px;
		padding: 12px 12px 0 var(--s3);
	}
	.body {
		padding: var(--s2) var(--s3) var(--s3);
	}
	@media (max-width: 639px) {
		dialog {
			margin-block-end: 0;
			width: 100vw;
			max-width: 100vw;
			border-radius: 16px 16px 0 0;
		}
		.body {
			padding: var(--s2);
			padding-block-end: calc(var(--s2) + env(safe-area-inset-bottom));
		}
		header {
			padding-inline-start: var(--s2);
		}
	}
</style>
