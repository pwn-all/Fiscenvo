<script lang="ts">
	// The batches, serial numbers or bins of one stock line: typed, scanned (a GS1 code carries the batch, expiry
	// and serial), or for goods going out suggested first expiry first. The server repeats every check.
	import { get } from '#lib/api.ts';
	import { toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { num, today } from '#lib/format.ts';
	import { lotsLeft, type LotLine, type Tracking } from '#lib/items.ts';
	import type { Fefo, LookupMatch } from '#lib/inventory.ts';
	import Picker from './Picker.svelte';
	import Icon from './Icon.svelte';

	let {
		cid,
		id,
		item_id,
		tracking,
		direction,
		bins = [],
		quantity,
		value = $bindable(),
		location_id,
		date,
		lookup = 'stock',
		errors = {},
		prefix = 'lots'
	}: {
		cid: string;
		id: string;
		item_id: string;
		tracking: Tracking;
		direction: 'in' | 'out';
		/** Bins of the location the units go into or come from. */
		bins?: string[];
		/** The line's quantity; a negative adjustment counts as its size. */
		quantity: string;
		value: LotLine[];
		/** Where outbound units come from (first-expiry suggestion). */
		location_id?: string;
		date?: string;
		/** `pos`: the till's own lookup (cashiers cannot read stock). */
		lookup?: 'stock' | 'pos';
		errors?: Record<string, string>;
		/** Where the server's field errors for these lines start (`lots`, `lines.0.lots`). */
		prefix?: string;
	} = $props();

	let code = $state('');
	let short = $state('');
	let busy = $state(false);
	// Inbound serials usually go onto one shelf: the bin applies to each serial added.
	let serialBin = $state('');

	const serial = $derived(tracking === 'serial');
	const left = $derived(lotsLeft(quantity, value));
	const binOpts = $derived([{ value: '', label: t('lot.no_bin') }, ...bins.map((b) => ({ value: b, label: b }))]);
	const err = (i: number, f: string) => errors[`${prefix}.${i}.${f}`];

	function set(lines: LotLine[]) {
		value = lines;
		short = '';
	}

	/** A scanned or typed code: the item's batch or serial (looked up, so a GS1 code gives its parts), else the code itself. */
	async function add() {
		const raw = code.trim();
		if (!raw) return;
		code = ''; // the next scan comes before this one is looked up
		let lot = raw;
		let expiry: string | null = null;
		try {
			const path = lookup === 'pos' ? 'pos/scan' : 'stock/lookup';
			const r = await get<{ matches: LookupMatch[] }>(`/api/companies/${cid}/${path}?code=${encodeURIComponent(raw)}`);
			const mine = r.matches.filter((m) => m.item_id === item_id);
			const hit = mine.find((m) => m.lot);
			if (hit) {
				lot = hit.lot!;
				expiry = hit.expiry;
			} else if (r.matches.length) {
				code ||= raw;
				return void toast(mine.length ? t(serial ? 'lot.scan_serial' : 'lot.scan_batch') : t('lot.other_item', { name: r.matches[0]!.name }), 'err');
			}
		} catch {
			// No lookup (offline, no access): the code is the batch or serial number as typed.
		}
		const at = value.findIndex((l) => (l.lot ?? '') === lot);
		if (serial) {
			if (at >= 0) return void toast(t('lot.duplicate', { lot }), 'err');
			return set([...value, { lot, quantity: '1', bin: serialBin || null }]);
		}
		if (at >= 0) return set(value.map((l, i) => (i === at ? { ...l, quantity: String(Number(l.quantity) + 1) } : l)));
		set([...value, { lot, expiry: direction === 'in' ? expiry : null, bin: null, quantity: String(left > 0 ? left : 1) }]);
	}

	function onkey(e: KeyboardEvent) {
		if (e.key !== 'Enter') return;
		e.preventDefault(); // the editor sits inside another form
		add();
	}

	const addRow = () => set([...value, { lot: tracking === 'batch' ? '' : null, expiry: null, bin: bins[0] ?? null, quantity: left > 0 ? String(left) : '' }]);
	const remove = (i: number) => set(value.toSpliced(i, 1));
	function pickSerialBin(b: string) {
		serialBin = b;
		set(value.map((l) => ({ ...l, bin: b || null })));
	}

	async function suggest() {
		const q = new URLSearchParams({ item_id, quantity: String(Math.abs(Number(quantity) || 0)), date: date || today() });
		if (location_id) q.set('location_id', location_id);
		busy = true;
		try {
			const r = await get<Fefo>(`/api/companies/${cid}/stock/fefo?${q}`);
			value = r.lots;
			short = Number(r.unallocated) > 0 ? r.unallocated : '';
		} catch (e) {
			toastError(e);
		} finally {
			busy = false;
		}
	}
</script>

{#if tracking === 'none' && !value.length && !errors[prefix]}
	<!-- Bins only: optional, so a button until used. -->
	<div><button type="button" class="btn sm ghost" onclick={addRow}><Icon name="plus" size={16} />{t('lot.choose_bins')}</button></div>
{:else}
	<div class="lots stack tight">
		<div class="row between">
			<span class="small strong">{t(serial ? 'lot.serials' : tracking === 'batch' ? 'lot.batches' : 'lot.bins')}</span>
			{#if Number(quantity) && (value.length || tracking !== 'none')}
				{#if left === 0}
					<span class="badge ok"><Icon name="check" size={14} />{t('lot.all_assigned')}</span>
				{:else if left > 0}
					<span class="badge {direction === 'out' && !serial ? 'info' : 'warn'}">{t('lot.left', { n: num(left) })}</span>
				{:else}
					<span class="badge danger">{t('lot.too_many', { n: num(-left) })}</span>
				{/if}
			{/if}
		</div>

		{#if serial}
			{#if direction === 'in' && bins.length}
				<div class="bin-one"><Picker id="{id}-sbin" label={t('lot.put_into')} value={serialBin} options={binOpts} onchange={pickSerialBin} /></div>
			{/if}
			{#if value.length}
				<ul class="chips" aria-label={t('lot.serials')}>
					{#each value as l, i (i)}
						<li class="chip" class:bad={!!err(i, 'lot')} title={err(i, 'lot') ? tc('v', err(i, 'lot')) : undefined}>
							<span class="mono" dir="ltr">{l.lot}</span>{#if l.bin}<span class="muted">· {l.bin}</span>{/if}
							<button type="button" aria-label={t('lot.remove', { lot: l.lot ?? '' })} onclick={() => remove(i)}><Icon name="x" size={12} /></button>
						</li>
					{/each}
				</ul>
			{/if}
		{:else if value.length}
			<div class="grid-rows" class:batch={tracking === 'batch'} class:exp={tracking === 'batch' && direction === 'in'} class:bins={bins.length > 0}>
				<div class="cols small muted" aria-hidden="true">
					{#if tracking === 'batch'}<span>{t('lot.batch')}</span>{/if}
					{#if tracking === 'batch' && direction === 'in'}<span>{t('lot.expiry')}</span>{/if}
					{#if bins.length}<span>{t('lot.bin')}</span>{/if}
					<span class="end">{t('lot.quantity')}</span>
					<span></span>
				</div>
				{#each value as l, i (i)}
					<div class="lot-row">
						{#if tracking === 'batch'}
							<label class="cell l"><span class="lbl">{t('lot.batch')}</span><input class="mono" bind:value={l.lot} dir="ltr" maxlength="64" aria-invalid={!!err(i, 'lot')} /></label>
						{/if}
						{#if tracking === 'batch' && direction === 'in'}
							<label class="cell e"><span class="lbl">{t('lot.expiry')}</span><input type="date" bind:value={l.expiry} aria-invalid={!!err(i, 'expiry')} /></label>
						{/if}
						{#if bins.length}
							<div class="cell bin"><Picker id="{id}-bin-{i}" label={t('lot.bin')} value={l.bin ?? ''} options={binOpts} onchange={(v) => (l.bin = v || null)} error={err(i, 'bin')} /></div>
						{/if}
						<label class="cell q"><span class="lbl">{t('lot.quantity')}</span><input class="qty" bind:value={l.quantity} inputmode="decimal" dir="ltr" aria-invalid={!!err(i, 'quantity')} /></label>
						<button type="button" class="btn ghost sm icon" aria-label={t('lot.remove', { lot: l.lot ?? l.bin ?? '' })} onclick={() => remove(i)}><Icon name="trash" size={16} /></button>
					</div>
					{#each ['lot', 'expiry', 'quantity'] as f (f)}
						{#if err(i, f)}<span class="err" role="alert">{l.lot ? `${l.lot}: ` : ''}{tc('v', err(i, f))}</span>{/if}
					{/each}
				{/each}
			</div>
		{/if}

		<div class="row tools">
			{#if tracking !== 'none'}
				<div class="scan row grow">
					<input
						class="grow"
						id="{id}-scan"
						data-field={prefix}
						bind:value={code}
						onkeydown={onkey}
						aria-invalid={!!errors[prefix]}
						dir="ltr"
						autocomplete="off"
						placeholder={t(serial ? 'lot.scan_serial_ph' : 'lot.scan_batch_ph')}
						aria-label={t(serial ? 'lot.scan_serial_ph' : 'lot.scan_batch_ph')}
					/>
					<button type="button" class="btn sm" disabled={!code.trim()} onclick={add}><Icon name="plus" size={16} />{t('lot.add')}</button>
				</div>
			{/if}
			{#if !serial}
				<button type="button" class="btn sm ghost" onclick={addRow}><Icon name="plus" size={16} />{t(tracking === 'batch' ? 'lot.add_batch' : 'lot.add_bin')}</button>
			{/if}
			{#if direction === 'out' && tracking !== 'none' && Number(quantity)}
				<button type="button" class="btn sm ghost" disabled={busy} onclick={suggest}><Icon name="refresh" size={16} />{t('lot.suggest')}</button>
			{/if}
		</div>
		{#if errors[prefix]}<span class="err" id="{id}-scan-err" role="alert">{tc('v', errors[prefix])}</span>{/if}
		{#if short}<div class="alert warn small" role="status">{t('lot.short', { n: num(short) })}</div>{/if}
		{#if direction === 'out' && tracking === 'batch' && left > 0}<span class="hint">{t('lot.rest_fefo')}</span>{/if}
	</div>
{/if}

<style>
	.lots {
		container-type: inline-size;
		padding: 12px;
		border-radius: 14px;
		border: 1px dashed var(--border-strong, var(--border));
	}
	.chips {
		display: flex;
		flex-wrap: wrap;
		gap: 6px;
		margin: 0;
		padding: 0;
		list-style: none;
	}
	.chip {
		display: inline-flex;
		align-items: center;
		gap: 6px;
		padding-block: 4px;
		padding-inline: 12px 6px;
		border-radius: 999px;
		background: var(--surface-2);
		font-size: 0.85rem;
	}
	.chip.bad {
		background: var(--danger-soft);
		color: var(--danger);
	}
	.chip button {
		display: inline-grid;
		place-items: center;
		width: 22px;
		height: 22px;
		border: 0;
		border-radius: 50%;
		background: none;
		color: inherit;
		cursor: pointer;
	}
	.chip button:hover {
		background: var(--surface-3, var(--border));
	}
	.grid-rows {
		display: grid;
		gap: 6px;
	}
	/* Columns: [batch] [expiry] [bin] quantity remove */
	.cols,
	.lot-row {
		display: grid;
		gap: 6px;
		align-items: center;
		grid-template-columns: var(--cols);
	}
	.grid-rows {
		--cols: minmax(0, 1fr) 7rem 40px;
	}
	.grid-rows.batch {
		--cols: minmax(0, 1.4fr) 7rem 40px;
	}
	.grid-rows.batch.exp {
		--cols: minmax(0, 1.4fr) minmax(0, 1fr) 7rem 40px;
	}
	.grid-rows.batch.bins {
		--cols: minmax(0, 1.4fr) minmax(0, 1fr) 7rem 40px;
	}
	.grid-rows.batch.exp.bins {
		--cols: minmax(0, 1.4fr) minmax(0, 1fr) minmax(0, 1fr) 7rem 40px;
	}
	.end {
		text-align: end;
	}
	.qty {
		text-align: end;
	}
	.cell {
		display: flex;
		flex-direction: column;
		gap: 2px;
		min-width: 0;
	}
	/* Each cell keeps its label for screen readers; wide rows show it once as the column heading. */
	.lbl,
	.bin :global(.field > label) {
		position: absolute;
		width: 1px;
		height: 1px;
		overflow: hidden;
		clip-path: inset(50%);
		font-size: 0.75rem;
		color: var(--muted);
	}
	.bin-one :global(.field > label) {
		font-size: 0.75rem;
	}
	.bin-one {
		max-width: 16rem;
	}
	.tools {
		gap: 6px;
	}
	.scan {
		gap: 6px;
		flex-wrap: nowrap;
		min-width: 12rem;
	}
	@container (max-width: 520px) {
		.cols {
			display: none;
		}
		/* Phones: batch and remove on top, expiry (or bin) and quantity under them, else the bin on its own row. */
		.lot-row {
			grid-template-columns: minmax(0, 1fr) 5.5rem 40px;
			padding-block-end: 8px;
			border-block-end: 1px solid var(--border);
		}
		.lot-row > .q {
			grid-column: 2;
		}
		.lot-row > button {
			grid-column: 3;
			align-self: end;
		}
		.batch .lot-row > .l {
			grid-row: 1;
			grid-column: 1 / 3;
		}
		.batch .lot-row > button {
			grid-row: 1;
		}
		.batch .lot-row > .e,
		.batch .lot-row > .bin {
			grid-row: 2;
			grid-column: 1;
		}
		.batch .lot-row > .q {
			grid-row: 2;
		}
		.batch.exp .lot-row > .bin {
			grid-row: 3;
			grid-column: 1 / -1;
		}
		.scan {
			flex-basis: 100%;
		}
		.lbl,
		.bin :global(.field > label) {
			position: static;
			width: auto;
			height: auto;
			clip-path: none;
		}
	}
</style>
