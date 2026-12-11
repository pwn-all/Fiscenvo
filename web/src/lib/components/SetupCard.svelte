<script lang="ts">
	// One setup in Settings (sending mail, receiving mail…): a short status line while closed, the
	// step-by-step flow once opened.
	import type { Snippet } from 'svelte';
	import { slide } from 'svelte/transition';
	import { t } from '#lib/i18n/index.svelte.ts';
	import Icon, { type IconName } from './Icon.svelte';

	let {
		id,
		icon,
		title,
		status,
		done = false,
		open = $bindable(false),
		actions,
		children
	}: { id: string; icon: IconName; title: string; status: string; done?: boolean; open?: boolean; actions?: Snippet; children: Snippet } = $props();
</script>

<section class="card setup" aria-labelledby="{id}-title">
	<div class="head">
		<span class="ico" class:done aria-hidden="true"><Icon name={done ? 'check' : icon} size={20} /></span>
		<div class="text">
			<h2 id="{id}-title">{title}</h2>
			<p class="small muted">{status}</p>
		</div>
		<div class="row acts">
			{#if !open}{@render actions?.()}{/if}
			<button type="button" class="btn {open ? 'ghost' : done ? '' : 'primary'}" aria-expanded={open} aria-controls="{id}-body" onclick={() => (open = !open)}>
				{open ? t('common.close') : done ? t('setup.change') : t('setup.start')}
			</button>
		</div>
	</div>
	{#if open}
		<div id="{id}-body" class="body stack loose" transition:slide={{ duration: 180 }}>{@render children()}</div>
	{/if}
</section>

<style>
	.head {
		display: grid;
		grid-template-columns: 44px minmax(0, 1fr) auto;
		align-items: center;
		gap: var(--s2);
	}
	.ico {
		display: grid;
		place-items: center;
		width: 44px;
		height: 44px;
		border-radius: 50%;
		background: var(--surface-2);
		color: var(--muted);
	}
	.ico.done {
		background: var(--ok-soft);
		color: var(--ok);
	}
	.text {
		display: flex;
		flex-direction: column;
		gap: 2px;
	}
	/* Narrow screens: the buttons go under the title instead of squeezing it. */
	@media (max-width: 560px) {
		.head {
			grid-template-columns: 44px minmax(0, 1fr);
		}
		.acts {
			grid-column: 1 / -1;
			justify-content: flex-end;
		}
	}
	h2 {
		font-size: 1.15rem;
	}
	.body {
		margin-block-start: var(--s3);
		padding-block-start: var(--s3);
		border-block-start: 1px solid var(--border);
	}
</style>
