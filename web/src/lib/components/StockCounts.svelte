<script lang="ts">
	// Stock counts: a count sheet per location (all items or chosen ones), counted quantities, variances
	// at average cost, and an admin's approval that records the adjustments in the books. One sheet line per item,
	// bin and batch; a counter adds a batch found on the shelf that the books do not have there.
	import { onMount } from 'svelte';
	import { downloadBlob, get, getBlob, post, put } from '#lib/api.ts';
	import { canWrite, errorText, fieldErrors, isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { dateIsRight } from '#lib/datecheck.ts';
	import { date, money, num, today } from '#lib/format.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { isDecimal } from '#lib/validators.ts';
	import { COUNT_TONE, changedCounts, countKey as key, locName, type Count, type CountLine, type CountSummary, type Location } from '#lib/inventory.ts';
	import type { Item } from '#lib/items.ts';
	import Field from './Field.svelte';
	import Modal from './Modal.svelte';
	import Icon from './Icon.svelte';
	import Picker from './Picker.svelte';

	let { cid, locations, items }: { cid: string; locations: Location[]; items: Item[] } = $props();

	let list = $state<CountSummary[] | null>(null);
	let error = $state('');
	let creating = $state(false);
	let nf = $state({ location_id: '', date: today(), full: true, item_ids: [] as string[], notes: '' });
	let errs = $state<Record<string, string>>({});
	let open = $state(false);
	let current = $state<Count | null>(null);
	// Counted quantities as typed, per sheet line (item, batch, bin).
	let counted = $state<Record<string, string>>({});
	let busy = $state(false);
	let found = $state<{ item_id: string; lot: string; bin: string; counted: string } | null>(null);

	const active = $derived(locations.filter((l) => !l.archived));
	const name = (id: string) => locName(locations, id, t('stk.main'));
	const base = $derived(`/api/companies/${cid}/stock/counts`);

	async function load() {
		try {
			list = await get<CountSummary[]>(base);
		} catch (e) {
			error = errorText(e);
		}
	}
	onMount(load);

	function start() {
		nf = { location_id: active[0]?.id ?? '', date: today(), full: true, item_ids: [], notes: '' };
		errs = {};
		creating = true;
	}

	function show(c: Count) {
		current = c;
		counted = Object.fromEntries(c.lines.map((l) => [key(l), l.counted ?? '']));
		found = null;
		open = true;
	}

	async function openCount(id: string) {
		try {
			show(await get<Count>(`${base}/${id}`));
		} catch (e) {
			toastError(e);
		}
	}

	async function create(e: SubmitEvent) {
		e.preventDefault();
		if (!(await dateIsRight(nf.date))) return;
		busy = true;
		try {
			const c = await post<Count>(base, { ...nf, item_ids: nf.full ? [] : nf.item_ids, notes: nf.notes.trim() || undefined });
			creating = false;
			await load();
			show(c);
		} catch (err) {
			errs = fieldErrors(err);
			toastError(err);
		} finally {
			busy = false;
		}
	}

	const bad = (v: string) => v.trim() !== '' && !isDecimal(v.trim(), 4);
	const invalid = $derived(Object.values(counted).some(bad));

	async function saveCounts(): Promise<boolean> {
		const lines = changedCounts(current!.lines, counted);
		if (!lines.length) return true;
		try {
			show(await put<Count>(`${base}/${current!.id}`, { lines }));
			return true;
		} catch (e) {
			toastError(e);
			return false;
		}
	}

	async function act(action: 'save' | 'submit' | 'approve' | 'reject' | 'cancel') {
		if (action === 'approve' && !(await ask({ title: t('stk.approve_title'), body: t('stk.approve_body', { amount: money(current!.variance_value) }) }))) return;
		if (action === 'cancel' && !(await ask({ title: t('stk.cancel_count'), danger: true }))) return;
		busy = true;
		try {
			if (action === 'save' || action === 'submit') {
				if (!(await saveCounts())) return;
				if (action === 'save') return toast(t('stk.saved'));
			}
			show(await post<Count>(`${base}/${current!.id}/${action}`, { updated_at: current!.updated_at }));
			toast(t(`stk.done_${action}`));
			await load();
		} catch (e) {
			toastError(e);
		} finally {
			busy = false;
		}
	}

	async function sheet(format: 'csv' | 'xlsx' | 'pdf') {
		try {
			downloadBlob(await getBlob(`${base}/${current!.id}/sheet?format=${format}`), `stock-count-${current!.number}.${format}`);
		} catch (e) {
			toastError(e);
		}
	}

	const editable = $derived(!!current && current.status === 'draft' && canWrite());
	const sheetBins = $derived(locations.find((l) => l.id === current?.location_id)?.bins ?? []);
	const withLots = $derived(!!current?.lines.some((l) => l.lot || (l.tracking && l.tracking !== 'none')));
	const withBins = $derived(!!current?.lines.some((l) => l.bin) || sheetBins.length > 0);
	const foundItem = $derived(items.find((i) => i.id === found?.item_id));

	/** A batch (or a bin's stock) found on the shelf: a new sheet line with nothing in the books. */
	function addFound(e: SubmitEvent) {
		e.preventDefault();
		const f = found!;
		const it = foundItem;
		if (!it || (it.tracking !== 'none' && it.tracking && !f.lot.trim()) || bad(f.counted) || !f.counted.trim()) return;
		const line: CountLine = { item_id: it.id, lot: f.lot.trim() || null, bin: f.bin || null, expected: '0', counted: null, name: it.name, sku: it.sku, unit_code: it.unit_code };
		if (current!.lines.some((l) => key(l) === key(line))) return void toast(t('lot.duplicate', { lot: line.lot ?? line.bin ?? '' }), 'err');
		current!.lines.push(line);
		counted[key(line)] = f.counted.trim();
		found = null;
	}
	/** Live difference while typing, before the server recomputes it. */
	const diff = (expected: string, typed: string) => (typed.trim() && !bad(typed) ? Number(typed) - Number(expected) : null);
</script>

<div class="stack loose">
	{#if canWrite()}
		<div class="row end"><button type="button" class="btn primary" onclick={start}><Icon name="plus" size={18} />{t('stk.new_count')}</button></div>
	{/if}

	<section class="card flush" aria-live="polite">
		{#if error}
			<div class="alert danger" role="alert">{error}</div>
		{:else if !list}
			<div class="stack" style="padding: 16px">{#each [1, 2] as i (i)}<div class="skeleton" style="height: 44px"></div>{/each}</div>
		{:else if !list.length}
			<div class="empty"><h3>{t('stk.no_counts')}</h3><p>{t('stk.no_counts_sub')}</p></div>
		{:else}
			<ul class="list">
				{#each list as c (c.id)}
					<li>
						<button type="button" class="list-item row-btn" onclick={() => openCount(c.id)}>
							<span class="grow stack tiny">
								<span class="strong">{name(c.location_id)} · {date(c.date)}</span>
								<span class="small muted"><span class="mono">{c.number}</span> · {c.full ? t('stk.full_count') : t('stk.partial_count')} · {t('stk.counted_of', { n: c.counted, total: c.lines })}</span>
							</span>
							<span class="badge {COUNT_TONE[c.status]}">{tc('stk.cs', c.status)}</span>
						</button>
					</li>
				{/each}
			</ul>
		{/if}
	</section>
</div>

<Modal bind:open={creating} title={t('stk.new_count')}>
	<form class="stack loose" onsubmit={create} novalidate>
		<div class="grid c2">
			<Field id="sc-loc" label={t('stk.location')} bind:value={nf.location_id} options={active.map((l) => ({ value: l.id, label: l.name || t('stk.main') }))} error={errs.location_id} />
			<Field id="sc-date" label={t('stk.count_date')} type="date" bind:value={nf.date} error={errs.date} />
		</div>
		<div class="stack tight" role="radiogroup" aria-label={t('stk.scope')}>
			<label class="check"><input type="radio" bind:group={nf.full} value={true} /><span class="stack tiny"><span>{t('stk.full_count')}</span><span class="hint">{t('stk.full_hint')}</span></span></label>
			<label class="check"><input type="radio" bind:group={nf.full} value={false} /><span>{t('stk.partial_count')}</span></label>
		</div>
		{#if !nf.full}
			<div class="pick-list stack tight">
				{#each items as it (it.id)}
					<label class="check small"><input type="checkbox" bind:group={nf.item_ids} value={it.id} /><span>{it.name}{#if it.sku}{' '}<span class="muted mono">{it.sku}</span>{/if}</span></label>
				{/each}
			</div>
			{#if errs['item_ids.0']}<span class="err" role="alert">{tc('v', errs['item_ids.0'])}</span>{/if}
		{/if}
		<Field id="sc-notes" label={t('stk.notes')} bind:value={nf.notes} optional maxlength={1000} />
		<div class="row end">
			<button type="button" class="btn" onclick={() => (creating = false)}>{t('common.cancel')}</button>
			<button type="submit" class="btn primary" disabled={busy || (!nf.full && !nf.item_ids.length)}>{t('stk.start_count')}</button>
		</div>
	</form>
</Modal>

<Modal bind:open title={current ? `${current.number} · ${name(current.location_id)}` : ''} wide>
	{#if current}
		<div class="stack loose">
			<div class="row between">
				<span class="small muted">{date(current.date)} · {current.full ? t('stk.full_count') : t('stk.partial_count')}{#if current.created_by}{' · '}{current.created_by}{/if}</span>
				<span class="badge {COUNT_TONE[current.status]}">{tc('stk.cs', current.status)}</span>
			</div>
			{#if current.status === 'submitted'}<div class="alert warn" role="status">{t('stk.awaiting_approval', { name: current.submitted_by ?? '' })}</div>{/if}
			{#if current.status === 'approved'}<div class="alert ok" role="status">{t('stk.approved_by', { name: current.approved_by ?? '', n: current.movements.length })}</div>{/if}
			<div class="table-wrap">
				<table class="table">
					<thead>
						<tr>
							<th>{t('stk.item')}</th>
							{#if withBins}<th>{t('lot.bin')}</th>{/if}
							{#if withLots}<th>{t('lot.batch_serial')}</th>{/if}
							<th class="num">{t('stk.book_qty')}</th>
							<th class="num">{t('stk.counted')}</th>
							<th class="num">{t('stk.difference')}</th>
							<th class="num">{t('stk.value')}</th>
						</tr>
					</thead>
					<tbody>
						{#each current.lines as l (key(l))}
							{@const k = key(l)}
							{@const d = editable ? diff(l.expected, counted[k] ?? '') : l.variance == null ? null : Number(l.variance)}
							<tr>
								<td><span class="stack tiny"><span>{l.name ?? '—'}</span>{#if l.sku}<span class="small muted mono">{l.sku}</span>{/if}</span></td>
								{#if withBins}<td><span dir="ltr">{l.bin ?? '—'}</span></td>{/if}
								{#if withLots}<td><span class="mono" dir="ltr">{l.lot ?? '—'}</span></td>{/if}
								<td class="num">{num(l.expected)}</td>
								<td class="num">
									{#if editable}
										<input class="qty" inputmode="decimal" dir="ltr" disabled={busy} bind:value={counted[k]} aria-label={t('stk.counted_for', { name: [l.name, l.lot, l.bin].filter(Boolean).join(' · ') })} aria-invalid={bad(counted[k] ?? '')} />
									{:else}{l.counted == null ? '—' : num(l.counted)}{/if}
								</td>
								<td class="num" class:short={d !== null && d < 0} class:over={d !== null && d > 0} dir="ltr">{d === null ? '—' : `${d > 0 ? '+' : ''}${num(d)}`}</td>
								<td class="num">{l.variance_value == null || editable ? '' : money(l.variance_value)}</td>
							</tr>
						{/each}
					</tbody>
				</table>
			</div>
			{#if editable}
				{#if found}
					<form class="card inset stack" onsubmit={addFound} novalidate>
						<p class="small muted">{t('lot.found_hint')}</p>
						<div class="grid c4">
							<Field id="sc-f-item" label={t('stk.item')} bind:value={found.item_id} options={[{ value: '', label: '—' }, ...items.map((it) => ({ value: it.id, label: it.sku ? `${it.name} · ${it.sku}` : it.name }))]} />
							{#if foundItem?.tracking && foundItem.tracking !== 'none'}
								<Field id="sc-f-lot" label={t(foundItem.tracking === 'serial' ? 'lot.serial' : 'lot.batch')} bind:value={found.lot} dir="ltr" maxlength={64} />
							{/if}
							{#if sheetBins.length}
								<Picker id="sc-f-bin" label={t('lot.bin')} bind:value={found.bin} options={[{ value: '', label: t('lot.no_bin') }, ...sheetBins.map((b) => ({ value: b, label: b }))]} />
							{/if}
							<Field id="sc-f-qty" label={t('stk.counted')} bind:value={found.counted} inputmode="decimal" dir="ltr" error={bad(found.counted) ? 'invalid_decimal' : undefined} />
						</div>
						<div class="row end">
							<button type="button" class="btn" onclick={() => (found = null)}>{t('common.cancel')}</button>
							<button type="submit" class="btn primary" disabled={!found.item_id || !found.counted.trim()}>{t('lot.add_line')}</button>
						</div>
					</form>
				{:else}
					<div><button type="button" class="btn sm" onclick={() => (found = { item_id: '', lot: '', bin: '', counted: '' })}><Icon name="plus" size={16} />{t('lot.add_found')}</button></div>
				{/if}
			{/if}
			{#if !editable}<p class="small strong">{t('stk.variance_total', { amount: money(current.variance_value) })}</p>{/if}
			{#if locations.find((l) => l.id === current?.location_id)?.designated_zone}<div class="alert warn small">{t('stk.zone_hint')}</div>{/if}
			<p class="muted small">{t('stk.count_note')}</p>
			<div class="row between actions">
				<div class="row">
					{#each ['csv', 'xlsx', 'pdf'] as const as fmt (fmt)}
						<button type="button" class="btn sm ghost" onclick={() => sheet(fmt)}><Icon name="download" size={16} />{fmt.toUpperCase()}</button>
					{/each}
				</div>
				<div class="row">
					{#if canWrite() && (current.status === 'draft' || current.status === 'submitted')}
						<button type="button" class="btn ghost" disabled={busy} onclick={() => act('cancel')}>{t('stk.cancel')}</button>
					{/if}
					{#if editable}
						<button type="button" class="btn" disabled={busy || invalid} onclick={() => act('save')}>{t('common.save')}</button>
						<button type="button" class="btn primary" disabled={busy || invalid} onclick={() => act('submit')}>{t('stk.submit')}</button>
					{/if}
					{#if current.status === 'submitted' && isAdmin()}
						<button type="button" class="btn" disabled={busy} onclick={() => act('reject')}>{t('stk.reject')}</button>
						<button type="button" class="btn primary" disabled={busy} onclick={() => act('approve')}><Icon name="approve" size={16} />{t('stk.approve')}</button>
					{/if}
				</div>
			</div>
		</div>
	{/if}
</Modal>

<style>
	.row-btn {
		width: 100%;
		border: 0;
		background: none;
		font: inherit;
		color: inherit;
		text-align: start;
		cursor: pointer;
	}
	.row-btn:hover {
		background: var(--surface-2);
	}
	.stack.tiny {
		gap: 2px;
	}
	.qty {
		width: 7rem;
		text-align: end;
	}
	.short {
		color: var(--danger);
	}
	.over {
		color: var(--ok, var(--accent));
	}
	.pick-list {
		max-height: 240px;
		overflow: auto;
		padding: var(--s1);
		border-radius: var(--radius);
		background: var(--surface-2);
	}
	.actions {
		flex-wrap: wrap;
		gap: var(--s1);
	}
	.inset {
		background: var(--surface-2);
		box-shadow: none;
	}
	.inset :global(input),
	.inset :global(select) {
		background: var(--surface-3);
	}
</style>
