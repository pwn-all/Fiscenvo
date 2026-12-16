<script lang="ts">
	import { toasts } from '#lib/state.svelte.ts';
	import Icon from './Icon.svelte';

	// Toasts stay above everything. An open modal <dialog> sits in the top layer and makes the page under it inert, so
	// the list moves into the topmost one (modals stack in the order they opened) and back when it closes.
	let box: HTMLElement;
	$effect(() => {
		const home = box.parentNode!;
		let shown: HTMLDialogElement[] = [];
		const watch = new MutationObserver((records) => {
			for (const { type, target } of records)
				if (type === 'attributes' && target instanceof HTMLDialogElement) shown = [...shown.filter((d) => d !== target), target];
			shown = shown.filter((d) => d.isConnected && d.matches(':modal'));
			const host = shown.at(-1) ?? home;
			if (box.parentNode !== host) host.appendChild(box);
		});
		watch.observe(document.body, { subtree: true, childList: true, attributes: true, attributeFilter: ['open'] });
		return () => watch.disconnect();
	});
</script>

<div class="toasts" aria-live="polite" aria-atomic="false" bind:this={box}>
	{#each toasts as toast (toast.id)}
		<div class="toast {toast.kind}" role={toast.kind === 'err' ? 'alert' : 'status'}>
			<Icon name={toast.kind === 'err' ? 'alert' : 'check'} size={18} />
			<span>{toast.text}</span>
		</div>
	{/each}
</div>

<style>
	.toasts {
		position: fixed;
		inset-block-end: calc(80px + env(safe-area-inset-bottom));
		inset-inline: 0;
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: 8px;
		pointer-events: none;
		z-index: 100;
		padding-inline: 16px;
	}
	@media (min-width: 640px) {
		.toasts {
			inset-block-end: 24px;
			inset-inline: auto 24px;
			align-items: flex-end;
		}
	}
	.toast {
		display: flex;
		align-items: center;
		gap: 10px;
		max-width: 440px;
		padding: 12px 16px;
		border-radius: var(--radius);
		background: var(--text);
		color: var(--bg);
		box-shadow: var(--shadow);
		font-size: 0.92rem;
		pointer-events: auto;
		animation: in 0.2s ease-out;
	}
	.toast.err {
		background: var(--danger);
		color: white;
	}
	@keyframes in {
		from {
			opacity: 0;
			transform: translateY(8px);
		}
	}
</style>
