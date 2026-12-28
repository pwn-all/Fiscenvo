<script lang="ts">
	// Tracking dimension values of a line or of a default (B115): a select per dimension in use, or its values shared by
	// percent (rent 60/40 between two branches). Renders `.field`s that flow into the caller's grid; nothing without
	// dimensions.
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { decimalInput, sumAmounts } from '#lib/calc.ts';
	import { isDecimal } from '#lib/validators.ts';
	import { dimensionsOf, namedIn, sharesLabel, withShares, type Dimension, type Dims } from '#lib/dimensions.ts';
	import Modal from './Modal.svelte';

	let {
		cid,
		id,
		field,
		value = $bindable(),
		required,
		error,
		disabled = false
	}: {
		cid: string;
		id: string;
		/** The server's name of the field, where the id does not say it (refusal.ts `hiddenProblems`). */
		field?: string;
		value: Dims | undefined;
		/** Where the line is entered (`KINDS`): dimensions required there are marked. */
		required?: string;
		error?: string | null;
		disabled?: boolean;
	} = $props();

	let all = $state<Dimension[]>([]);
	$effect(() => {
		dimensionsOf(cid).then((d) => (all = d));
	});
	// An archived dimension still shows where the line names it.
	const shown = $derived(all.filter((d) => !d.archived || namedIn(d, value).length));

	let editing = $state<Dimension | null>(null);
	let shares = $state<Record<string, string>>({});
	const total = $derived(Number(sumAmounts(Object.values(shares))));
	/** A share typed that is no percentage: saved without it, the split would say something else. */
	const unread = $derived(Object.values(shares).some((x) => x.trim() && !isDecimal(decimalInput(x), 2)));

	function pick(d: Dimension, v: string) {
		if (v === 'split') {
			const now = namedIn(d, value);
			shares = Object.fromEntries(d.values.filter((x) => !x.archived || now.includes(x.id)).map((x) => [x.id, value?.[x.id] ?? '']));
			editing = d;
			return;
		}
		value = withShares(d, value, v ? { [v]: '100' } : {});
	}
	function keep() {
		if (!editing) return;
		const named = Object.fromEntries(Object.entries(shares).filter(([, x]) => Number(decimalInput(x)) > 0).map(([k, x]) => [k, decimalInput(x)]));
		value = withShares(editing, value, named);
		editing = null;
	}
</script>

{#each shown as d (d.id)}
	{@const named = namedIn(d, value)}
	<div class="field">
		<label for="{id}-{d.id}">{d.name}{#if required && d.required_on?.includes(required)}<span class="req" aria-hidden="true">&nbsp;*</span>{/if}</label>
		{#if named.length > 1}
			<button type="button" class="btn sm split" id="{id}-{d.id}" {disabled} onclick={() => pick(d, 'split')}>{sharesLabel(d, value)}</button>
		{:else}
			<select id="{id}-{d.id}" value={named[0] ?? ''} {disabled} aria-invalid={!!error} data-field={field} onchange={(e) => {
					const v = e.currentTarget.value;
					if (v === 'split') e.currentTarget.value = named[0] ?? ''; // the modal decides
					pick(d, v);
				}}>
				<option value="">{t('dim.none')}</option>
				{#each d.values.filter((v) => !v.archived || v.id === named[0]) as v (v.id)}<option value={v.id}>{v.name}</option>{/each}
				{#if d.values.filter((v) => !v.archived).length > 1}<option value="split">{t('dim.split')}</option>{/if}
			</select>
		{/if}
	</div>
{/each}
{#if error && shown.length}<p class="err field-err" role="alert">{tc('v', error)}</p>{/if}

{#if editing}
	<Modal open={true} title={t('dim.split_title', { name: editing.name })} onclose={() => (editing = null)}>
		<form class="stack" onsubmit={(e) => (e.preventDefault(), keep())}>
			<p class="small muted">{t('dim.split_hint')}</p>
			{#each editing.values.filter((x) => x.id in shares) as v (v.id)}
				<div class="row between share">
					<label for="{id}-share-{v.id}">{v.name}</label>
					<span class="row tight"><input id="{id}-share-{v.id}" bind:value={shares[v.id]} inputmode="decimal" dir="ltr" placeholder="0" /><span aria-hidden="true">%</span></span>
				</div>
			{/each}
			<div class="row between">
				<span class="badge {total === 100 && !unread ? 'ok' : 'warn'}">{t('dim.total', { n: total })}</span>
				<button class="btn primary" disabled={total !== 100 || unread}>{t('common.save')}</button>
			</div>
		</form>
	</Modal>
{/if}

<style>
	.split {
		justify-content: flex-start;
		min-block-size: 2.5rem;
		inline-size: 100%;
		text-align: start;
		white-space: normal;
		overflow-wrap: anywhere;
	}
	.share input {
		inline-size: 6rem;
		text-align: end;
	}
	.field-err {
		grid-column: 1 / -1;
		margin: 0;
	}
	.req {
		color: var(--danger, #b42318);
	}
</style>
