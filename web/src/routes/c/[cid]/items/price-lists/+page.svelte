<script lang="ts">
	// Price lists (docs/ITEMS.md "Price lists"): a markup or markdown of the catalogue price and per-item prices with
	// quantity breaks, valid between dates, assigned to customers (their form) and POS registers (POS settings).
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { del, get, post, put } from '#lib/api.ts';
	import { changedMeanwhile, present } from '#lib/changed.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { canWrite, errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { date, money, num } from '#lib/format.ts';
	import { decimalInput } from '#lib/calc.ts';
	import { lacking } from '#lib/validators.ts';
	import { CURRENCIES } from '#lib/types.ts';
	import type { Item } from '#lib/items.ts';
	import Field from '#lib/components/Field.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import Icon from '#lib/components/Icon.svelte';

	type Break = { item_id: string; min_quantity: string; price: string };
	type PriceList = {
		id: string;
		updated_at?: string;
		name: string;
		currency: string;
		percent?: string;
		items: Break[];
		valid_from?: string;
		valid_to?: string;
		archived: boolean;
	};

	const cid = $derived(page.params.cid!);
	const base = $derived(`/api/companies/${cid}/price-lists`);
	let lists = $state<PriceList[] | null>(null);
	let catalogue = $state<Item[]>([]);
	let error = $state('');
	let editing = $state<PriceList | null>(null);
	let errors = $state<Record<string, string>>({});
	let busy = $state(false);

	async function load() {
		try {
			lists = await get<PriceList[]>(base);
		} catch (e) {
			error = errorText(e);
		}
	}
	$effect(() => {
		base;
		untrack(() => {
			load();
			get<Item[]>(`/api/companies/${cid}/items`).then((x) => (catalogue = x), () => {});
		});
	});

	const blank = (): PriceList => ({ id: '', name: '', currency: 'AED', percent: '', items: [], valid_from: '', valid_to: '', archived: false });
	const edit = (l: PriceList) => ((errors = {}), (editing = $state.snapshot(l) as PriceList));
	const opt = (v?: string) => (v?.trim() ? v.trim() : undefined);

	async function save(e: SubmitEvent) {
		e.preventDefault();
		if (!editing) return;
		const l = editing;
		errors = lacking('items', l.items, 'item_id', 'price'); // no price is not a price of zero
		if (Object.keys(errors).length) return;
		busy = true;
		const body = {
			name: l.name,
			currency: l.currency,
			percent: opt(decimalInput(l.percent ?? '')),
			items: l.items.map((b) => ({ item_id: b.item_id, min_quantity: decimalInput(b.min_quantity || '0').trim(), price: decimalInput(b.price).trim() })),
			valid_from: opt(l.valid_from),
			valid_to: opt(l.valid_to),
			archived: l.archived,
			updated_at: l.updated_at
		};
		try {
			if (l.id) await put(`${base}/${l.id}`, body);
			else await post(base, body);
			toast(t('pl.saved'));
			editing = null;
			await load();
		} catch (err) {
			if (await changedMeanwhile(err, async () => (await load(), edit(present(lists, l.id))))) return;
			errors = fieldErrors(err);
			if (!Object.keys(errors).length) toastError(err);
		} finally {
			busy = false;
		}
	}

	async function remove(l: PriceList) {
		if (!(await ask({ title: t('pl.delete_title'), body: t('pl.delete_body', { name: l.name }), confirm: t('common.delete'), danger: true }))) return;
		try {
			await del(`${base}/${l.id}`);
			await load();
		} catch (e) {
			toastError(e);
		}
	}
	const rule = (l: PriceList) =>
		[
			l.percent ? t(Number(l.percent) < 0 ? 'pl.markdown' : 'pl.markup', { percent: num(String(Math.abs(Number(l.percent))), 2) }) : '',
			l.items.length ? t('pl.prices_n', { n: l.items.length }) : ''
		]
			.filter(Boolean)
			.join(' · ');
</script>

<svelte:head><title>{t('pl.title')} · {t('app.name')}</title></svelte:head>

<div class="page stack">
	<div class="page-head">
		<div class="stack tight">
			<a href="/c/{cid}/items" class="small"><span class="back-arrow">←</span> {t('items.title')}</a>
			<h1>{t('pl.title')}</h1>
			<p class="muted small">{t('pl.intro')}</p>
		</div>
		{#if canWrite()}<button class="btn primary" onclick={() => ((errors = {}), (editing = blank()))}><Icon name="plus" size={18} />{t('pl.new')}</button>{/if}
	</div>

	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !lists}
		<div class="stack">{#each [1, 2] as i (i)}<div class="skeleton" style="height: 56px"></div>{/each}</div>
	{:else if !lists.length}
		<div class="card empty"><p>{t('pl.empty')}</p></div>
	{:else}
		<section class="card flush">
			<ul class="list">
				{#each lists as l (l.id)}
					<li class="list-item row between wrap">
						<span class="stack tight">
							<span class="strong">{l.name} <span class="badge">{l.currency}</span>{#if l.archived}{' '}<span class="badge">{t('pl.archived')}</span>{/if}</span>
							<span class="small muted">
								{rule(l) || t('pl.no_rule')}{#if l.valid_from || l.valid_to}{' · '}{t('pl.valid', { from: l.valid_from ? date(l.valid_from) : '…', to: l.valid_to ? date(l.valid_to) : '…' })}{/if}
							</span>
						</span>
						{#if canWrite()}
							<span class="row">
								<button class="btn sm" onclick={() => edit(l)}><Icon name="edit" size={16} />{t('common.edit')}</button>
								<button class="btn sm ghost" onclick={() => remove(l)} aria-label={t('common.delete')}><Icon name="trash" size={16} /></button>
							</span>
						{/if}
					</li>
				{/each}
			</ul>
		</section>
		<p class="small muted">{t('pl.where')}</p>
	{/if}
</div>

<Modal open={!!editing} onclose={() => (editing = null)} title={editing?.id ? t('pl.edit') : t('pl.new')} wide>
	{#if editing}
		<form class="stack" onsubmit={save} novalidate>
			<div class="grid c3">
				<Field id="pl-name" label={t('pl.name')} bind:value={editing.name} maxlength={100} error={errors.name} />
				<Field id="pl-currency" label={t('ed.currency')} bind:value={editing.currency} options={CURRENCIES.map((c) => ({ value: c, label: c }))} error={errors.currency} />
				<Field id="pl-percent" label={t('pl.percent')} bind:value={editing.percent} inputmode="decimal" dir="ltr" optional hint={t('pl.percent_hint')} error={errors.percent} />
				<Field id="pl-from" label={t('pl.valid_from')} type="date" bind:value={editing.valid_from} optional error={errors.valid_from} />
				<Field id="pl-to" label={t('pl.valid_to')} type="date" bind:value={editing.valid_to} optional error={errors.valid_to} />
			</div>
			<div class="stack tight">
				<strong>{t('pl.item_prices')}</strong>
				<p class="small muted">{t('pl.item_prices_hint')}</p>
				{#each editing.items as b, i (i)}
					<div class="row wrap brk">
						<div class="grow">
							<Field id="pl-item-{i}" label={t('pl.item')} bind:value={b.item_id} options={catalogue.map((x) => ({ value: x.id, label: x.name }))} error={errors[`items.${i}.item_id`]} />
						</div>
						<Field id="pl-min-{i}" label={t('pl.min_quantity')} bind:value={b.min_quantity} inputmode="decimal" dir="ltr" error={errors[`items.${i}.min_quantity`]} />
						<Field id="pl-price-{i}" label={t('pl.price', { currency: editing.currency })} bind:value={b.price} inputmode="decimal" dir="ltr" error={errors[`items.${i}.price`]} />
						<button type="button" class="btn sm ghost" onclick={() => editing?.items.splice(i, 1)} aria-label={t('ei.remove')}><Icon name="trash" size={16} /></button>
					</div>
					{#if b.item_id}{@const it = catalogue.find((x) => x.id === b.item_id)}{#if it}<p class="small muted">{t('pl.catalogue', { price: money(it.price, it.currency) })}</p>{/if}{/if}
				{/each}
				<div><button type="button" class="btn sm" onclick={() => editing?.items.push({ item_id: catalogue[0]?.id ?? '', min_quantity: '1', price: '' })} disabled={!catalogue.length}><Icon name="plus" size={16} />{t('pl.add_price')}</button></div>
			</div>
			{#if editing.id}<label class="check"><input type="checkbox" bind:checked={editing.archived} /><span>{t('pl.archive')}</span></label>{/if}
			<div class="row end">
				<button type="button" class="btn ghost" onclick={() => (editing = null)}>{t('common.cancel')}</button>
				<button class="btn primary" disabled={busy}>{busy ? t('common.loading') : t('common.save')}</button>
			</div>
		</form>
	{/if}
</Modal>

<style>
	.brk {
		align-items: flex-end;
		gap: 8px;
	}
	.end {
		justify-content: flex-end;
	}
</style>
