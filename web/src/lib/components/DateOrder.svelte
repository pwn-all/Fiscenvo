<script lang="ts">
	// How the dates of a picked file are read: in the order one of them proves, else in the order the person chooses.
	// Nothing is shown when no date can be read two ways.
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date } from '#lib/format.ts';
	import { normDate, type DateFormat, type DateOrder } from '#lib/importers.ts';
	import Field from './Field.svelte';

	let {
		id,
		label = t('io.date_format'),
		order,
		value = $bindable(),
		app = '',
		usual,
		disabled = false,
		oninput
	}: {
		id: string;
		label?: string;
		order: DateOrder;
		value: DateFormat | '';
		/** The app the file comes from and the order it usually writes: said, not taken. */
		app?: string;
		usual?: DateFormat;
		disabled?: boolean;
		oninput?: () => void;
	} = $props();

	const options = $derived(
		(['DMY', 'MDY'] as const).map((f) => {
			const read = normDate(order.sample, f);
			return { value: f, label: tc('io.date', f) + (read ? ` (${date(read)})` : '') };
		})
	);
	const note = $derived(app && usual && usual !== 'YMD' ? ` ${t('io.date_usual', { app, format: tc('io.date', usual) })}` : '');
</script>

{#if order.sample}
	<div aria-live="polite">
		<Field
			{id}
			{label}
			bind:value={() => order.proven ?? value, (v) => (value = v)}
			{options}
			placeholder={t('io.date_choose')}
			disabled={disabled || !!order.proven}
			hint={order.proven ? t('io.date_proven', { sample: order.sample }) : undefined}
			error={order.proven || value ? null : t('io.date_ask', { sample: order.sample }) + note}
			{oninput}
		/>
	</div>
{/if}
