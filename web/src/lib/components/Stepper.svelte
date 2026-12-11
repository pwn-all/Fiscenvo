<script lang="ts">
	// Step-by-step progress (company onboarding, settings setups): numbered steps with a check once done,
	// a top bar per step on wide screens and "Step n of m" with a bar on narrow ones.
	import { t } from '#lib/i18n/index.svelte.ts';
	import Icon from './Icon.svelte';

	type Step = { label: string; done?: boolean; disabled?: boolean };
	let { steps, current, onpick }: { steps: Step[]; current: number; onpick: (n: number) => void } = $props();
</script>

<nav class="progress" aria-label={t('wiz.step_of', { n: current, total: steps.length })}>
	<ol>
		{#each steps as s, i (i)}
			<li class:done={s.done} class:current={i + 1 === current} aria-current={i + 1 === current ? 'step' : undefined}>
				<button type="button" disabled={s.disabled} onclick={() => onpick(i + 1)}>
					<span class="dot">{#if s.done && i + 1 !== current}<Icon name="check" size={14} />{:else}{i + 1}{/if}</span>
					<span class="name">{s.label}</span>
				</button>
			</li>
		{/each}
	</ol>
	<div class="mobile-step stack tight">
		<p class="small muted">{t('wiz.step_of', { n: current, total: steps.length })} · {steps[current - 1]?.label}</p>
		<div class="bar" aria-hidden="true"><span style="width: {(current / steps.length) * 100}%"></span></div>
	</div>
</nav>

<style>
	.progress ol {
		display: none;
		list-style: none;
		margin: 0;
		padding: 0;
		gap: 4px;
	}
	@media (min-width: 720px) {
		.progress ol {
			display: flex;
		}
		.mobile-step {
			display: none;
		}
	}
	.bar {
		height: 4px;
		border-radius: 2px;
		background: var(--border);
		overflow: hidden;
	}
	.bar span {
		display: block;
		height: 100%;
		background: var(--accent);
		transition: width 0.25s;
	}
	.progress li {
		flex: 1;
		min-width: 0;
	}
	.progress button {
		width: 100%;
		display: flex;
		align-items: center;
		gap: 8px;
		padding: 8px 4px;
		border: 0;
		border-block-start: 3px solid var(--border);
		background: none;
		font: inherit;
		font-size: 0.82rem;
		color: var(--muted);
		cursor: pointer;
		text-align: start;
	}
	.progress button:disabled {
		cursor: default;
	}
	.progress .done button,
	.progress .current button {
		border-block-start-color: var(--accent);
		color: var(--text);
	}
	.progress .current button {
		font-weight: 600;
	}
	.name {
		min-width: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.dot {
		display: inline-grid;
		place-items: center;
		width: 22px;
		height: 22px;
		border-radius: 50%;
		background: var(--surface-2);
		font-size: 0.75rem;
		font-weight: 650;
		flex: none;
	}
	.done .dot,
	.current .dot {
		background: var(--accent);
		color: var(--accent-contrast);
	}
</style>
