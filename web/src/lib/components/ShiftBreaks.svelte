<script lang="ts">
	import { t } from '#lib/i18n/index.svelte.ts';
	import type { BreakTimes } from '#lib/attendance.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';

	let { idp, breaks = $bindable() }: { idp: string; breaks: BreakTimes[] } = $props();
</script>

{#each breaks as b, i}
	<div class="break-row">
		<Field id="{idp}-bs-{i}" label="{t('att.action.break_start')} {i + 1}" type="time" bind:value={b.start} />
		<Field id="{idp}-be-{i}" label="{t('att.action.break_end')} {i + 1}" type="time" bind:value={b.end} />
		<button type="button" class="btn ghost danger icon" aria-label={t('att.remove_break', { n: i + 1 })} onclick={() => breaks.splice(i, 1)}><Icon name="trash" size={18} /></button>
	</div>
{/each}
{#if breaks.length < 19}
	<div><button type="button" class="btn sm" onclick={() => breaks.push({ start: '', end: '' })}><Icon name="plus" size={16} />{t('att.add_break')}</button></div>
{/if}

<style>
	.break-row { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)) auto; gap: 0.5rem; align-items: end; }
</style>
