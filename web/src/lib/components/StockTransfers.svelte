<script lang="ts">
	// Transfers between locations: draft → sent (in transit) → received, or cancelled. No ledger effect.
	import { onMount } from 'svelte';
	import { page } from '$app/state';
	import { get, post, put } from '#lib/api.ts';
	import { changedMeanwhile } from '#lib/changed.ts';
	import { canWrite, errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { dateIsRight } from '#lib/datecheck.ts';
	import { date, num, today } from '#lib/format.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { isDate, isDecimal } from '#lib/validators.ts';
	import { locName, TRANSFER_TONE, type Location, type Transfer, type TransferLine } from '#lib/inventory.ts';
	import type { Item } from '#lib/items.ts';
	import Field from './Field.svelte';
	import Modal from './Modal.svelte';
	import Icon from './Icon.svelte';
	import Picker from './Picker.svelte';
	import LotsEditor from './LotsEditor.svelte';

	let { cid, locations, items }: { cid: string; locations: Location[]; items: Item[] } = $props();

	let list = $state<Transfer[] | null>(null);
	let error = $state('');
	let open = $state(false);
	let current = $state<Transfer | null>(null);
	let editing = $state(false);
	let f = $state({ from_location_id: '', to_location_id: '', lines: [] as TransferLine[], notes: '', fta_reference: '' });
	let ref = $state('');
	let errs = $state<Record<string, string>>({});
	let busy = $state(false);
	let when = $state(today());

	const active = $derived(locations.filter((l) => !l.archived));
	const name = (id: string) => locName(locations, id, t('stk.main'));
	const itemName = (id: string) => items.find((i) => i.id === id)?.name ?? '—';
	const trackingOf = (id: string) => items.find((i) => i.id === id)?.tracking ?? 'none';
	const binsOf = (id: string) => locations.find((l) => l.id === id)?.bins ?? [];
	const fromBins = $derived(binsOf(f.from_location_id));
	const toBins = $derived(binsOf(f.to_location_id));
	// A movement in or out of a designated zone carries the FTA's reference (docs/EXCISE.md, docs/FAF.md).
	const isZone = (id: string) => !!locations.find((l) => l.id === id)?.designated_zone;
	const zoneMove = (from: string, to: string) => isZone(from) || isZone(to);
	const refEditable = $derived(!!current && canWrite() && zoneMove(current.from_location_id, current.to_location_id) && (current.status === 'sent' || current.status === 'received'));
	const lotText = (l: { lot?: string | null; bin?: string | null; quantity: string }) => [l.lot, l.bin].filter(Boolean).join(' · ') + (l.lot && Number(l.quantity) === 1 ? '' : ` × ${num(l.quantity)}`);

	async function load() {
		try {
			list = await get<Transfer[]>(`/api/companies/${cid}/stock/transfers`);
			const want = page.url.searchParams.get('open'); // links from the assistant
			const hit = want && list.find((x) => x.id === want);
			if (hit) show(hit);
		} catch (e) {
			error = errorText(e);
		}
	}
	onMount(load);

	function start() {
		current = null;
		f = { from_location_id: active[0]?.id ?? '', to_location_id: active[1]?.id ?? '', lines: [{ item_id: '', quantity: '', lots: [] }], notes: '', fta_reference: '' };
		errs = {};
		editing = true;
		open = true;
	}

	function show(x: Transfer) {
		current = x;
		editing = false;
		when = today();
		ref = x.fta_reference ?? '';
		open = true;
	}

	function edit() {
		const x = current!;
		f = {
			from_location_id: x.from_location_id,
			to_location_id: x.to_location_id,
			lines: x.lines.map((l) => ({ ...l, lots: (l.lots ?? []).map((y) => ({ ...y })) })),
			notes: x.notes ?? '',
			fta_reference: x.fta_reference ?? ''
		};
		errs = {};
		editing = true;
	}

	const read = async (id: string) => upsert(await get<Transfer>(`/api/companies/${cid}/stock/transfers/${id}`));
	function upsert(x: Transfer) {
		const at = (list ?? []).findIndex((y) => y.id === x.id);
		list = at >= 0 ? list!.with(at, x) : [x, ...(list ?? [])];
		current = x;
	}

	async function save(e: SubmitEvent) {
		e.preventDefault();
		const local: Record<string, string> = {};
		f.lines.forEach((l, i) => {
			if (!l.item_id) local[`lines.${i}.item_id`] = 'required';
			if (!(isDecimal(l.quantity, 4) && Number(l.quantity) > 0)) local[`lines.${i}.quantity`] = 'invalid_decimal';
		});
		errs = local;
		if (Object.keys(local).length) return;
		busy = true;
		try {
			const body = {
				...f,
				lines: f.lines.map((l) => ({
					item_id: l.item_id,
					quantity: l.quantity.trim(),
					lots: l.lots?.length && (trackingOf(l.item_id) !== 'none' || fromBins.length) ? l.lots : undefined,
					to_bin: toBins.length ? l.to_bin || null : null
				})),
				notes: f.notes.trim() || undefined,
				fta_reference: zoneMove(f.from_location_id, f.to_location_id) ? f.fta_reference.trim() || undefined : undefined
			};
			const x = current
				? await put<Transfer>(`/api/companies/${cid}/stock/transfers/${current.id}`, { ...body, updated_at: current.updated_at })
				: await post<Transfer>(`/api/companies/${cid}/stock/transfers`, body);
			upsert(x);
			editing = false;
			toast(t('stk.saved'));
		} catch (err) {
			const id = current?.id;
			if (id && (await changedMeanwhile(err, async () => (await read(id), current!.status === 'draft' ? edit() : show(current!))))) return;
			errs = fieldErrors(err);
			toastError(err);
		} finally {
			busy = false;
		}
	}

	// Sent or received, only the reference can still change: the rest goes back as it is.
	async function saveRef() {
		const x = current!;
		busy = true;
		errs = {};
		try {
			const body = { from_location_id: x.from_location_id, to_location_id: x.to_location_id, lines: x.lines, notes: x.notes ?? undefined, fta_reference: ref.trim() || undefined, updated_at: x.updated_at };
			upsert(await put<Transfer>(`/api/companies/${cid}/stock/transfers/${x.id}`, body));
			toast(t('stk.fta_reference_saved'));
		} catch (e) {
			if (await changedMeanwhile(e, async () => (await read(x.id), show(current!)))) return;
			errs = fieldErrors(e);
			toastError(e);
		} finally {
			busy = false;
		}
	}

	async function act(action: 'send' | 'receive' | 'cancel') {
		const { id, updated_at } = current!;
		if (action === 'cancel' && !(await ask({ title: t('stk.cancel_transfer'), body: t('stk.cancel_transfer_body'), danger: true }))) return;
		if (action !== 'cancel' && !isDate(when)) return;
		if (!(await dateIsRight(action === 'cancel' ? null : when))) return;
		busy = true;
		try {
			upsert(await post<Transfer>(`/api/companies/${cid}/stock/transfers/${id}/${action}`, action === 'cancel' ? { updated_at } : { date: when, updated_at }));
			toast(t(`stk.done_${action}`));
		} catch (e) {
			if (await changedMeanwhile(e, async () => (await read(id), show(current!)))) return;
			toastError(e);
		} finally {
			busy = false;
		}
	}
</script>

<div class="stack loose">
	{#if canWrite()}
		<div class="row end">
			<button type="button" class="btn primary" onclick={start} disabled={active.length < 2}><Icon name="plus" size={18} />{t('stk.new_transfer')}</button>
		</div>
		{#if active.length < 2}<p class="muted small">{t('stk.transfer_needs_two')}</p>{/if}
	{/if}

	<section class="card flush" aria-live="polite">
		{#if error}
			<div class="alert danger" role="alert">{error}</div>
		{:else if !list}
			<div class="stack" style="padding: 16px">{#each [1, 2] as i (i)}<div class="skeleton" style="height: 44px"></div>{/each}</div>
		{:else if !list.length}
			<div class="empty"><h3>{t('stk.no_transfers')}</h3><p>{t('stk.no_transfers_sub')}</p></div>
		{:else}
			<ul class="list">
				{#each list as x (x.id)}
					<li>
						<button type="button" class="list-item row-btn" onclick={() => show(x)}>
							<span class="grow stack tiny">
								<span class="strong">{name(x.from_location_id)} <span class="dir" aria-hidden="true">→</span> {name(x.to_location_id)}</span>
								<span class="small muted"><span class="mono">{x.number}</span> · {t('stk.n_lines', { n: x.lines.length })}{#if x.sent_date}{' · '}{date(x.sent_date)}{/if}</span>
							</span>
							<span class="badge {TRANSFER_TONE[x.status]}">{tc('stk.ts', x.status)}</span>
						</button>
					</li>
				{/each}
			</ul>
		{/if}
	</section>
</div>

<Modal bind:open title={current ? current.number : t('stk.new_transfer')} wide>
	{#if editing}
		<form class="stack loose" onsubmit={save} novalidate>
			<div class="grid c2">
				<Field id="tr-from" label={t('stk.from')} bind:value={f.from_location_id} options={active.map((l) => ({ value: l.id, label: l.name || t('stk.main') }))} error={errs.from_location_id} />
				<Field id="tr-to" label={t('stk.to')} bind:value={f.to_location_id} options={active.map((l) => ({ value: l.id, label: l.name || t('stk.main') }))} error={errs.to_location_id} />
			</div>
			<fieldset class="stack tight">
				<legend class="small muted">{t('stk.lines')}</legend>
				{#each f.lines as l, i (i)}
					{@const tr = trackingOf(l.item_id)}
					<div class="tline stack tight">
						<div class="row line">
							<div class="grow">
								<Field id="tr-item-{i}" label={t('stk.item')} bind:value={l.item_id} options={[{ value: '', label: '—' }, ...items.map((it) => ({ value: it.id, label: it.sku ? `${it.name} · ${it.sku}` : it.name }))]} error={errs[`lines.${i}.item_id`]} oninput={() => (l.lots = [])} />
							</div>
							<div class="qty"><Field id="tr-qty-{i}" field={`lines.${i}.quantity`} label={t('stk.quantity')} bind:value={l.quantity} inputmode="decimal" dir="ltr" error={errs[`lines.${i}.quantity`]} /></div>
							{#if toBins.length}
								<div class="to-bin"><Picker id="tr-bin-{i}" label={t('lot.to_bin')} value={l.to_bin ?? ''} options={[{ value: '', label: t('lot.no_bin') }, ...toBins.map((b) => ({ value: b, label: b }))]} onchange={(v) => (l.to_bin = v || null)} error={errs[`lines.${i}.to_bin`]} /></div>
							{/if}
							{#if f.lines.length > 1}
								<button type="button" class="btn ghost sm icon" aria-label={t('stk.remove_line')} onclick={() => f.lines.splice(i, 1)}><Icon name="trash" size={16} /></button>
							{/if}
						</div>
						{#if l.item_id && (tr !== 'none' || fromBins.length)}
							<LotsEditor
								{cid}
								id="tr-lots-{i}"
								item_id={l.item_id}
								tracking={tr}
								direction="out"
								bins={fromBins}
								quantity={l.quantity}
								bind:value={() => l.lots ?? [], (v) => (l.lots = v)}
								location_id={f.from_location_id}
								errors={errs}
								prefix="lines.{i}.lots"
							/>
						{/if}
					</div>
				{/each}
				<div><button type="button" class="btn sm" onclick={() => f.lines.push({ item_id: '', quantity: '', lots: [] })}><Icon name="plus" size={16} />{t('stk.add_line')}</button></div>
			</fieldset>
			{#if zoneMove(f.from_location_id, f.to_location_id)}
				<Field id="tr-ref" label={t('stk.fta_reference')} hint={t('stk.fta_reference_hint')} bind:value={f.fta_reference} optional maxlength={50} dir="ltr" error={errs.fta_reference} />
			{/if}
			<Field id="tr-notes" label={t('stk.notes')} type="textarea" rows={2} bind:value={f.notes} optional maxlength={1000} error={errs.notes} />
			<div class="row end">
				<button type="button" class="btn" onclick={() => (current ? (editing = false) : (open = false))}>{t('common.cancel')}</button>
				<button type="submit" class="btn primary" disabled={busy}>{busy ? t('common.loading') : t('common.save')}</button>
			</div>
		</form>
	{:else if current}
		<div class="stack loose">
			<div class="row between">
				<span class="strong">{name(current.from_location_id)} <span class="dir" aria-hidden="true">→</span> {name(current.to_location_id)}</span>
				<span class="badge {TRANSFER_TONE[current.status]}">{tc('stk.ts', current.status)}</span>
			</div>
			<dl class="facts small">
				{#if current.sent_date}<dt>{t('stk.sent_on')}</dt><dd>{date(current.sent_date)}</dd>{/if}
				{#if current.received_date}<dt>{t('stk.received_on')}</dt><dd>{date(current.received_date)}</dd>{/if}
				{#if current.created_by}<dt>{t('stk.created_by')}</dt><dd>{current.created_by}</dd>{/if}
				{#if current.notes}<dt>{t('stk.notes')}</dt><dd>{current.notes}</dd>{/if}
				{#if current.fta_reference && !refEditable}<dt>{t('stk.fta_reference')}</dt><dd dir="ltr">{current.fta_reference}</dd>{/if}
			</dl>
			{#if refEditable}
				<div class="stack tight">
					<div class="row ref">
						<div class="grow"><Field id="tr-ref-late" label={t('stk.fta_reference')} bind:value={ref} optional maxlength={50} dir="ltr" error={errs.fta_reference} /></div>
						<button type="button" class="btn" disabled={busy || ref.trim() === (current.fta_reference ?? '')} onclick={saveRef}>{t('common.save')}</button>
					</div>
					<p class="small muted">{t('stk.fta_reference_hint')}</p>
				</div>
			{/if}
			<div class="table-wrap">
				<table class="table">
					<thead><tr><th>{t('stk.item')}</th><th class="num">{t('stk.quantity')}</th></tr></thead>
					<tbody>
						{#each current.lines as l, i (l.item_id + i)}
							<tr>
								<td>
									<span class="stack tiny">
										<span>{itemName(l.item_id)}</span>
										{#if l.lots?.length}<span class="small muted mono" dir="ltr">{l.lots.map(lotText).join(', ')}</span>{/if}
										{#if l.to_bin}<span class="small muted">{t('lot.to_bin')}: <span dir="ltr">{l.to_bin}</span></span>{/if}
									</span>
								</td>
								<td class="num">{num(l.quantity)}</td>
							</tr>
						{/each}
					</tbody>
				</table>
			</div>
			{#if canWrite() && (current.status === 'draft' || current.status === 'sent')}
				<div class="row end actions">
					<button type="button" class="btn ghost" disabled={busy} onclick={() => act('cancel')}>{t('stk.cancel')}</button>
					{#if current.status === 'draft'}<button type="button" class="btn" onclick={edit}><Icon name="edit" size={16} />{t('stk.edit')}</button>{/if}
					<div class="when"><Field id="tr-when" label={current.status === 'draft' ? t('stk.send_date') : t('stk.receive_date')} type="date" bind:value={when} /></div>
					{#if current.status === 'draft'}
						<button type="button" class="btn primary" disabled={busy} onclick={() => act('send')}><Icon name="send" size={16} />{t('stk.send')}</button>
					{:else}
						<button type="button" class="btn primary" disabled={busy} onclick={() => act('receive')}><Icon name="check" size={16} />{t('stk.receive')}</button>
					{/if}
				</div>
			{/if}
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
	.dir {
		display: inline-block;
	}
	:global([dir='rtl']) .dir {
		transform: scaleX(-1);
	}
	.line {
		align-items: flex-end;
		gap: var(--s1);
	}
	.qty {
		width: 8rem;
	}
	.to-bin {
		width: 10rem;
	}
	.tline {
		padding-block-end: var(--s1);
		border-block-end: 1px solid var(--border);
	}
	.actions {
		align-items: flex-end;
		flex-wrap: wrap;
	}
	.ref {
		align-items: flex-end;
		flex-wrap: nowrap;
		gap: var(--s1);
	}
	.when {
		width: 11rem;
	}
	fieldset {
		border: 0;
		padding: 0;
		margin: 0;
	}
	.facts {
		display: grid;
		grid-template-columns: auto 1fr;
		gap: 6px 16px;
		margin: 0;
	}
	.facts dt {
		color: var(--muted);
	}
	.facts dd {
		margin: 0;
	}
</style>
