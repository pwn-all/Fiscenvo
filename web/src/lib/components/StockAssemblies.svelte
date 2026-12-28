<script lang="ts">
	// Assembly orders: build finished goods from their bill of materials (components issued at average cost, plus
	// labour, make the finished goods' cost, IAS 2.10–12), or take them apart again. Cancelling reverses both sides.
	import { onMount } from 'svelte';
	import { page } from '$app/state';
	import { get, post } from '#lib/api.ts';
	import { canWrite, errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { dateIsRight } from '#lib/datecheck.ts';
	import { date, money, num, today } from '#lib/format.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { isDecimal } from '#lib/validators.ts';
	import { locName, type Assembly, type AssemblyComponent, type Location } from '#lib/inventory.ts';
	import type { Item, LotLine } from '#lib/items.ts';
	import Field from './Field.svelte';
	import Picker from './Picker.svelte';
	import Modal from './Modal.svelte';
	import Icon from './Icon.svelte';
	import LotsEditor from './LotsEditor.svelte';

	let { cid, locations, items }: { cid: string; locations: Location[]; items: Item[] } = $props();

	type Kind = Assembly['kind'];
	let list = $state<Assembly[] | null>(null);
	let error = $state('');
	let open = $state(false);
	let current = $state<Assembly | null>(null);
	let f = $state({ kind: 'assembly' as Kind, item_id: '', quantity: '1', date: today(), location_id: '', lots: [] as LotLine[], components: [] as AssemblyComponent[], labour: '', notes: '' });
	let errs = $state<Record<string, string>>({});
	let busy = $state(false);

	const base = $derived(`/api/companies/${cid}/stock/assemblies`);
	const active = $derived(locations.filter((l) => !l.archived));
	const where = (id: string) => locName(locations, id, t('stk.main'));
	const itemOf = (id: string) => items.find((i) => i.id === id);
	const itemName = (id: string) => itemOf(id)?.name ?? '—';
	const buildable = $derived(items.filter((i) => i.track_stock && i.components?.length && !i.excise && !i.archived));
	const bins = $derived(locations.find((l) => l.id === f.location_id)?.bins ?? []);
	const finished = $derived(itemOf(f.item_id));
	const building = $derived(f.kind === 'assembly');
	const kindOpts = $derived((['assembly', 'disassembly'] as const).map((k) => ({ value: k, label: t(`lot.as.${k}`), hint: t(`lot.ash.${k}`) })));
	const lotText = (l: LotLine) => [l.lot, l.bin].filter(Boolean).join(' · ') + (l.lot && Number(l.quantity) === 1 ? '' : ` × ${num(l.quantity)}`);

	async function load() {
		try {
			list = await get<Assembly[]>(base);
			const want = page.url.searchParams.get('open');
			const hit = want && list.find((x) => x.id === want);
			if (hit) show(hit);
		} catch (e) {
			error = errorText(e);
		}
	}
	onMount(load);

	function show(x: Assembly) {
		current = x;
		open = true;
	}

	/** The bill of materials for this many finished units. */
	function prefill() {
		const q = Number(f.quantity) || 0;
		f.components = (finished?.components ?? []).map((c) => ({ item_id: c.item_id, quantity: String(Math.round(Number(c.quantity) * q * 10000) / 10000), lots: [] }));
		f.lots = [];
	}

	function start() {
		current = null;
		f = { kind: 'assembly', item_id: buildable[0]?.id ?? '', quantity: '1', date: today(), location_id: active.find((l) => l.main)?.id ?? active[0]?.id ?? '', lots: [], components: [], labour: '', notes: '' };
		prefill();
		errs = {};
		open = true;
	}

	const tracked = (id: string) => (itemOf(id)?.tracking ?? 'none') !== 'none';
	const lotsFor = (id: string, lots: LotLine[] | undefined) => (tracked(id) && lots?.length ? lots : undefined);

	async function save(e: SubmitEvent) {
		e.preventDefault();
		const local: Record<string, string> = {};
		if (!f.item_id) local.item_id = 'required';
		if (!(isDecimal(f.quantity.trim(), 4) && Number(f.quantity) > 0)) local.quantity = 'invalid_decimal';
		if (building && f.labour.trim() && !isDecimal(f.labour.trim(), 2)) local.labour = 'invalid_decimal';
		f.components.forEach((c, i) => {
			if (!(isDecimal(c.quantity.trim(), 4) && Number(c.quantity) > 0)) local[`components.${i}.quantity`] = 'invalid_decimal';
		});
		errs = local;
		if (Object.keys(local).length) return;
		if (!(await dateIsRight(f.date))) return;
		busy = true;
		try {
			const x = await post<Assembly>(base, {
				kind: f.kind,
				item_id: f.item_id,
				quantity: f.quantity.trim(),
				date: f.date,
				location_id: f.location_id || undefined,
				lots: lotsFor(f.item_id, f.lots),
				components: f.components.map((c) => ({ item_id: c.item_id, quantity: c.quantity.trim(), lots: lotsFor(c.item_id, c.lots) })),
				labour: building && f.labour.trim() ? f.labour.trim() : undefined,
				notes: f.notes.trim() || undefined
			});
			list = [x, ...(list ?? [])];
			current = x;
			toast(t('lot.assembly_done'));
		} catch (err) {
			errs = fieldErrors(err);
			toastError(err);
		} finally {
			busy = false;
		}
	}

	async function cancel() {
		if (!(await ask({ title: t('lot.cancel_assembly'), body: t('lot.cancel_assembly_body'), danger: true }))) return;
		busy = true;
		try {
			const x = await post<Assembly>(`${base}/${current!.id}/cancel`);
			list = list!.map((y) => (y.id === x.id ? x : y));
			current = x;
			toast(t('stk.done_cancel'));
		} catch (e) {
			toastError(e);
		} finally {
			busy = false;
		}
	}
</script>

<div class="stack loose">
	{#if canWrite()}
		<div class="row end">
			<button type="button" class="btn primary" onclick={start} disabled={!buildable.length}><Icon name="plus" size={18} />{t('lot.new_assembly')}</button>
		</div>
		{#if !buildable.length}<p class="muted small">{t('lot.no_bom')}</p>{/if}
	{/if}

	<section class="card flush" aria-live="polite">
		{#if error}
			<div class="alert danger" role="alert">{error}</div>
		{:else if !list}
			<div class="stack" style="padding: 16px">{#each [1, 2] as i (i)}<div class="skeleton" style="height: 44px"></div>{/each}</div>
		{:else if !list.length}
			<div class="empty"><h3>{t('lot.no_assemblies')}</h3><p>{t('lot.no_assemblies_sub')}</p></div>
		{:else}
			<ul class="list">
				{#each list as x (x.id)}
					<li>
						<button type="button" class="list-item row-btn" onclick={() => show(x)}>
							<span class="grow stack tiny">
								<span class="strong">{itemName(x.item_id)} × {num(x.quantity)}</span>
								<span class="small muted"><span class="mono">{x.number}</span> · {t(`lot.as.${x.kind}`)} · {date(x.date)}{locations.length > 1 ? ` · ${where(x.location_id)}` : ''}</span>
							</span>
							<span class="num small">{money(x.total_cost)}</span>
							<span class="badge {x.status === 'done' ? 'ok' : 'danger'}">{t(`lot.st.${x.status}`)}</span>
						</button>
					</li>
				{/each}
			</ul>
		{/if}
	</section>
	<p class="muted small">{t('lot.assembly_note')}</p>
</div>

<Modal bind:open title={current ? current.number : t('lot.new_assembly')} wide>
	{#if current}
		<div class="stack loose">
			<div class="row between">
				<span class="strong">{t(`lot.as.${current.kind}`)}: {itemName(current.item_id)} × {num(current.quantity)}</span>
				<span class="badge {current.status === 'done' ? 'ok' : 'danger'}">{t(`lot.st.${current.status}`)}</span>
			</div>
			<dl class="facts small">
				<dt>{t('items.date')}</dt><dd>{date(current.date)}</dd>
				<dt>{t('stk.location')}</dt><dd>{where(current.location_id)}</dd>
				{#if current.lots?.length}<dt>{t('lot.lots')}</dt><dd class="mono" dir="ltr">{current.lots.map(lotText).join(', ')}</dd>{/if}
				{#if current.created_by}<dt>{t('stk.created_by')}</dt><dd>{current.created_by}</dd>{/if}
				{#if current.notes}<dt>{t('stk.notes')}</dt><dd>{current.notes}</dd>{/if}
			</dl>
			<div class="table-wrap">
				<table class="table">
					<thead><tr><th>{t('lot.component')}</th><th class="num">{t('stk.quantity')}</th><th class="num">{t('stk.value')}</th></tr></thead>
					<tbody>
						{#each current.components as c, i (c.item_id + i)}
							<tr>
								<td><span class="stack tiny"><span>{itemName(c.item_id)}</span>{#if c.lots?.length}<span class="small muted mono" dir="ltr">{c.lots.map(lotText).join(', ')}</span>{/if}</span></td>
								<td class="num">{num(c.quantity)}</td>
								<td class="num">{money(c.value ?? '0')}</td>
							</tr>
						{/each}
						{#if current.labour && Number(current.labour)}<tr><td>{t('lot.labour')}</td><td></td><td class="num">{money(current.labour)}</td></tr>{/if}
						<tr class="strong"><td>{t('lot.total_cost')}</td><td class="num small muted">{t('lot.unit_cost_is', { amount: money(current.unit_cost) })}</td><td class="num">{money(current.total_cost)}</td></tr>
					</tbody>
				</table>
			</div>
			{#if canWrite() && current.status === 'done'}
				<div class="row end"><button type="button" class="btn ghost" disabled={busy} onclick={cancel}>{t('stk.cancel')}</button></div>
			{/if}
		</div>
	{:else}
		<form class="stack loose" onsubmit={save} novalidate>
			<Picker id="as-kind" label={t('lot.as_kind')} value={f.kind} options={kindOpts} onchange={(v) => ((f.kind = v as Kind), prefill())} />
			<div class="grid c2">
				<Field id="as-item" label={t('lot.finished')} bind:value={f.item_id} options={buildable.map((i) => ({ value: i.id, label: i.sku ? `${i.name} · ${i.sku}` : i.name }))} oninput={prefill} error={errs.item_id} />
				<Field id="as-qty" field="quantity" label={t('stk.quantity')} bind:value={f.quantity} inputmode="decimal" dir="ltr" oninput={prefill} error={errs.quantity} />
				<Field id="as-date" label={t('items.date')} type="date" bind:value={f.date} error={errs.date} />
				{#if active.length > 1}
					<Field id="as-loc" label={t('stk.location')} bind:value={f.location_id} options={active.map((l) => ({ value: l.id, label: l.name || t('stk.main') }))} error={errs.location_id} />
				{/if}
			</div>
			{#if finished && tracked(finished.id)}
				<LotsEditor {cid} id="as-lots" item_id={finished.id} tracking={finished.tracking ?? 'none'} direction={building ? 'in' : 'out'} {bins} quantity={f.quantity} bind:value={f.lots} location_id={f.location_id} date={f.date} errors={errs} />
			{/if}

			<fieldset class="stack tight">
				<legend class="small muted">{t(building ? 'lot.components_used' : 'lot.components_back')}</legend>
				{#if errs.components}<div class="alert danger" role="alert">{tc('v', errs.components)}</div>{/if}
				{#each f.components as c, i (c.item_id + i)}
					<div class="comp stack tight">
						<div class="row between">
							<span class="stack tiny grow">
								<span>{itemName(c.item_id)}</span>
								<span class="small muted">{t('lot.per_unit_n', { n: num(finished?.components?.find((x) => x.item_id === c.item_id)?.quantity ?? '0') })}</span>
							</span>
							<div class="qty"><Field id="as-cq-{i}" field={`components.${i}.quantity`} label={t('stk.quantity')} bind:value={c.quantity} inputmode="decimal" dir="ltr" error={errs[`components.${i}.quantity`]} /></div>
						</div>
						{#if tracked(c.item_id)}
							<LotsEditor
								{cid}
								id="as-cl-{i}"
								item_id={c.item_id}
								tracking={itemOf(c.item_id)?.tracking ?? 'none'}
								direction={building ? 'out' : 'in'}
								{bins}
								quantity={c.quantity}
								bind:value={() => c.lots ?? [], (v) => (c.lots = v)}
								location_id={f.location_id}
								date={f.date}
								errors={errs}
								prefix="components.{i}.lots"
							/>
						{/if}
					</div>
				{/each}
			</fieldset>

			{#if building}
				<Field id="as-labour" label={t('lot.labour')} bind:value={f.labour} optional inputmode="decimal" dir="ltr" placeholder="0.00" hint={t('lot.labour_hint')} error={errs.labour} />
			{/if}
			<Field id="as-notes" label={t('stk.notes')} type="textarea" rows={2} bind:value={f.notes} optional maxlength={1000} error={errs.notes} />
			<div class="row end">
				<button type="button" class="btn" onclick={() => (open = false)}>{t('common.cancel')}</button>
				<button type="submit" class="btn primary" disabled={busy || !f.item_id}>{busy ? t('common.loading') : t(building ? 'lot.assemble' : 'lot.disassemble')}</button>
			</div>
		</form>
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
		width: 8rem;
	}
	.comp {
		padding-block-end: var(--s1);
		border-block-end: 1px solid var(--border);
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
