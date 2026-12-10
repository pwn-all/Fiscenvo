<script lang="ts">
	import { passwordStrength } from '#lib/auth.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	let { password }: { password: string } = $props();
	const score = $derived(passwordStrength(password));
	const labels = ['auth.strength_weak', 'auth.strength_ok', 'auth.strength_strong'] as const;
</script>

{#if password}
	<div class="meter" aria-live="polite">
		<div class="bars" aria-hidden="true">
			{#each [0, 1, 2] as i (i)}<span class:on={i <= score} class="s{score}"></span>{/each}
		</div>
		<span class="small muted">{t(labels[score])}</span>
	</div>
{/if}

<style>
	.meter {
		display: flex;
		align-items: center;
		gap: 10px;
	}
	.bars {
		display: flex;
		gap: 4px;
		flex: 1;
	}
	.bars span {
		height: 4px;
		flex: 1;
		border-radius: 2px;
		background: var(--border);
	}
	.bars .on.s0 {
		background: var(--danger);
	}
	.bars .on.s1 {
		background: #f59e0b;
	}
	.bars .on.s2 {
		background: var(--ok);
	}
</style>
