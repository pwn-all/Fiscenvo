<script lang="ts">
	// Warehouses and shops with their bins, where each member's sales and receipts go by default, and the
	// inventory options: per-location average cost and the expiry warning window (admins edit).
	import { onMount } from 'svelte';
	import { wholeInput } from '#lib/calc.ts';
	import { get, post, put } from '#lib/api.ts';
	import { changedMeanwhile, present } from '#lib/changed.ts';
	import { fieldErrors, isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { EMIRATES, type Member } from '#lib/types.ts';
	import { MAX_EXPIRY_DAYS, type InventorySettings, type Location, type Locations, type StockOptions } from '#lib/inventory.ts';
	import Field from './Field.svelte';
	import Modal from './Modal.svelte';
	import Picker from './Picker.svelte';
	import Icon from './Icon.svelte';
	import DimsPicker from './DimsPicker.svelte';

	let { cid, locs = $bindable() }: { cid: string; locs: Locations } = $props();

	let settings = $state<InventorySettings>({ member_locations: {} });
	let members = $state<Member[]>([]);
	let open = $state(false);
	let editing = $state<Location | null>(null);
	let f = $state({ name: '', code: '', address: '', emirate: '', archived: false, zone: false, designated_zone: '', zone_customs: false, bins: [] as string[], dims: {} as Record<string, string> });
	let bin = $state('');
	let options = $state<StockOptions | null>(null);
	let opt = $state({ from: '', days: '30' });
	let optErrs = $state<Record<string, string>>({});
	let errs = $state<Record<string, string>>({});
	let busy = $state(false);

	onMount(async () => {
		get<InventorySettings>(`/api/companies/${cid}/stock/settings`).then((s) => (settings = s), () => {});
		get<StockOptions>(`/api/companies/${cid}/stock/options`).then(showOptions, () => {});
		if (isAdmin()) get<{ members: Member[] }>(`/api/companies/${cid}/members`).then((r) => (members = r.members), () => {});
	});

	const label = (l: Location) => l.name || t('stk.main');
	const choices = $derived([
		{ value: '', label: t('stk.no_default'), hint: t('stk.no_default_hint') },
		...locs.locations.filter((l) => !l.archived).map((l) => ({ value: l.id, label: label(l), hint: l.code ?? undefined }))
	]);

	function edit(l: Location | null) {
		editing = l;
		f = {
			name: l?.name ?? '',
			code: l?.code ?? '',
			address: l?.address ?? '',
			emirate: l?.emirate ?? '',
			archived: l?.archived ?? false,
			zone: !!l?.designated_zone,
			designated_zone: l?.designated_zone ?? '',
			zone_customs: !!l?.zone_customs,
			bins: [...(l?.bins ?? [])],
			dims: { ...(l?.dims ?? {}) }
		};
		bin = '';
		errs = {};
		open = true;
	}

	async function save(e: SubmitEvent) {
		e.preventDefault();
		busy = true;
		try {
			const zone = f.zone && f.designated_zone.trim();
			if (f.zone && !zone) {
				errs = { designated_zone: 'required' };
				return;
			}
			const body = {
				name: f.name.trim(),
				code: f.code.trim() || undefined,
				address: f.address.trim() || undefined,
				emirate: f.emirate || undefined,
				archived: f.archived,
				designated_zone: zone || undefined,
				zone_customs: !!zone && f.zone_customs,
				bins: f.bins,
				dims: f.dims
			};
			const l = editing
				? await put<Location>(`/api/companies/${cid}/stock/locations/${editing.id}`, { ...body, updated_at: editing.updated_at })
				: await post<Location>(`/api/companies/${cid}/stock/locations`, body);
			const at = locs.locations.findIndex((x) => x.id === l.id);
			locs.locations = at >= 0 ? locs.locations.with(at, l) : [...locs.locations, l];
			open = false;
			toast(t('stk.saved'));
		} catch (err) {
			const id = editing?.id;
			if (id && (await changedMeanwhile(err, async () => ((locs = await get<Locations>(`/api/companies/${cid}/stock/locations`)), edit(present(locs.locations, id)))))) return;
			errs = fieldErrors(err);
			toastError(err);
		} finally {
			busy = false;
		}
	}

	function addBin(e?: KeyboardEvent) {
		if (e && e.key !== 'Enter') return;
		e?.preventDefault(); // inside the location form
		const b = bin.trim();
		if (b && !f.bins.includes(b)) f.bins = [...f.bins, b];
		bin = '';
	}

	function showOptions(o: StockOptions) {
		options = o;
		opt = { from: o.location_costing_from ?? '', days: String(o.expiry_warning_days) };
	}

	async function saveOptions(e: SubmitEvent) {
		e.preventDefault();
		const days = wholeInput(opt.days, MAX_EXPIRY_DAYS);
		optErrs = days ? {} : { expiry_warning_days: 'out_of_range' };
		if (optErrs.expiry_warning_days) return;
		try {
			showOptions(await put<StockOptions>(`/api/companies/${cid}/stock/options`, { location_costing_from: opt.from || null, expiry_warning_days: Number(days) }));
			toast(t('stk.saved'));
		} catch (err) {
			optErrs = fieldErrors(err);
			toastError(err);
		}
	}

	async function saveSettings() {
		try {
			const body: InventorySettings = {
				default_location_id: settings.default_location_id || null,
				member_locations: Object.fromEntries(Object.entries(settings.member_locations).filter(([, v]) => v))
			};
			settings = await put<InventorySettings>(`/api/companies/${cid}/stock/settings`, body);
			locs = await get<Locations>(`/api/companies/${cid}/stock/locations`);
			toast(t('stk.saved'));
		} catch (e) {
			toastError(e);
		}
	}
</script>

<div class="stack loose">
	<section class="card flush">
		<div class="row between head">
			<h2 class="h3">{t('stk.locations')}</h2>
			{#if isAdmin()}<button type="button" class="btn sm" onclick={() => edit(null)}><Icon name="plus" size={16} />{t('stk.new_location')}</button>{/if}
		</div>
		<ul class="list">
			{#each locs.locations as l (l.id)}
				<li>
					<button type="button" class="list-item row-btn" disabled={!isAdmin()} onclick={() => edit(l)}>
						<span class="grow stack tiny">
							<span class="strong">{label(l)}{#if l.code}{' '}<span class="muted mono small">{l.code}</span>{/if}</span>
							{#if l.address}<span class="small muted">{l.address}</span>{/if}
							{#if l.bins?.length}<span class="small muted">{t('lot.bins')}: <span dir="ltr">{l.bins.slice(0, 6).join(', ')}{l.bins.length > 6 ? '…' : ''}</span></span>{/if}
						</span>
						{#if l.designated_zone}<span class="badge accent" title={l.designated_zone}>{t('ex.zone_badge')}</span>{/if}
						{#if l.main}<span class="badge info">{t('stk.main_badge')}</span>{/if}
						{#if l.id === locs.default_location_id}<span class="badge ok">{t('stk.your_default')}</span>{/if}
						{#if l.archived}<span class="badge">{t('stk.archived')}</span>{/if}
					</button>
				</li>
			{/each}
		</ul>
	</section>
	<p class="muted small">{t('stk.main_note')}</p>

	{#if isAdmin()}
		<section class="card stack">
			<div class="stack tight">
				<h2 class="h3">{t('stk.defaults')}</h2>
				<p class="muted small">{t('stk.defaults_sub')}</p>
			</div>
			<Picker id="stk-default" label={t('stk.company_default')} value={settings.default_location_id ?? ''} options={choices} onchange={(v) => (settings.default_location_id = v || null)} />
			{#each members as m (m.user_id)}
				<Picker
					id="stk-m-{m.user_id}"
					label={m.name}
					hint={m.email}
					value={settings.member_locations[m.user_id] ?? ''}
					options={choices}
					onchange={(v) => (settings.member_locations[m.user_id] = v)}
				/>
			{/each}
			<div class="row end"><button type="button" class="btn primary" onclick={saveSettings}>{t('common.save')}</button></div>
		</section>

		{#if options}
			<form class="card stack" onsubmit={saveOptions} novalidate>
				<div class="stack tight">
					<h2 class="h3">{t('lot.options')}</h2>
					<p class="muted small">{t('lot.options_sub')}</p>
				</div>
				<div class="grid c2">
					<Field id="stk-costing" label={t('lot.costing_from')} type="date" bind:value={opt.from} optional hint={t('lot.costing_hint')} error={optErrs.location_costing_from} />
					<Field id="stk-expiry-days" label={t('lot.warning_days')} bind:value={opt.days} inputmode="numeric" dir="ltr" hint={t('lot.warning_days_hint')} error={optErrs.expiry_warning_days} />
				</div>
				<div class="row end"><button type="submit" class="btn primary">{t('common.save')}</button></div>
			</form>
		{/if}
	{/if}
</div>

<Modal bind:open title={editing ? label(editing) : t('stk.new_location')}>
	<form class="stack loose" onsubmit={save} novalidate>
		<Field id="loc-name" label={t('stk.location_name')} bind:value={f.name} maxlength={100} optional={editing?.main} placeholder={editing?.main ? t('stk.main') : t('stk.location_name_hint')} error={errs.name} />
		<Field id="loc-code" label={t('stk.location_code')} bind:value={f.code} optional maxlength={20} dir="ltr" error={errs.code} />
		<Field id="loc-address" label={t('stk.location_address')} type="textarea" rows={2} bind:value={f.address} optional maxlength={500} error={errs.address} />
		<DimsPicker {cid} id="loc-dims" bind:value={f.dims} error={errs.dims} />
		<!-- Executive Regulation Art. 72(2): its sales go in its emirate's VAT 201 box (1a–1g). -->
		<Field
			id="loc-emirate"
			label={t('stk.location_emirate')}
			bind:value={f.emirate}
			options={EMIRATES.map((e) => ({ value: e, label: tc('emirate', e) }))}
			placeholder={t('stk.location_emirate_company')}
			optional
			hint={t('stk.location_emirate_hint')}
			error={errs.emirate}
		/>
		<fieldset class="stack tight">
			<label class="check">
				<input type="checkbox" bind:checked={f.zone} />
				<span class="stack tiny"><span>{t('ex.zone_is')}</span><span class="hint">{t('ex.zone_hint')}</span></span>
			</label>
			{#if f.zone}
				<Field id="loc-zone" label={t('ex.zone_id')} bind:value={f.designated_zone} maxlength={20} dir="ltr" error={errs.designated_zone} />
				<label class="check"><input type="checkbox" bind:checked={f.zone_customs} /><span>{t('ex.zone_customs')}</span></label>
			{/if}
		</fieldset>
		<fieldset class="stack tight">
			<legend class="small muted">{t('lot.bins')}</legend>
			{#if f.bins.length}
				<ul class="chips">
					{#each f.bins as b, i (b)}
						<li class="chip"><span dir="ltr">{b}</span><button type="button" aria-label={t('lot.remove', { lot: b })} onclick={() => (f.bins = f.bins.toSpliced(i, 1))}><Icon name="x" size={12} /></button></li>
					{/each}
				</ul>
			{/if}
			<div class="row add-bin">
				<input class="grow" bind:value={bin} onkeydown={addBin} maxlength="40" dir="ltr" placeholder={t('lot.bin_ph')} aria-label={t('lot.new_bin')} />
				<button type="button" class="btn sm" disabled={!bin.trim()} onclick={() => addBin()}><Icon name="plus" size={16} />{t('lot.add')}</button>
			</div>
			<span class="hint">{t('lot.bins_hint')}</span>
			{#if errs.bins}<span class="err" role="alert">{tc('v', errs.bins)}</span>{/if}
		</fieldset>
		{#if editing && !editing.main}
			<label class="check"><input type="checkbox" bind:checked={f.archived} /><span class="stack tiny"><span>{t('stk.archive')}</span><span class="hint">{t('stk.archive_hint')}</span></span></label>
		{/if}
		<div class="row end">
			<button type="button" class="btn" onclick={() => (open = false)}>{t('common.cancel')}</button>
			<button type="submit" class="btn primary" disabled={busy}>{t('common.save')}</button>
		</div>
	</form>
</Modal>

<style>
	.head {
		padding: var(--s2) var(--s2) 0;
	}
	.h3 {
		font-size: 1rem;
		margin: 0;
	}
	.row-btn {
		width: 100%;
		border: 0;
		background: none;
		font: inherit;
		color: inherit;
		text-align: start;
		cursor: pointer;
	}
	.row-btn:not(:disabled):hover {
		background: var(--surface-2);
	}
	.row-btn:disabled {
		cursor: default;
		opacity: 1;
	}
	.stack.tiny {
		gap: 2px;
	}
	fieldset {
		border: 0;
		padding: 0;
		margin: 0;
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
	.add-bin {
		flex-wrap: nowrap;
	}
</style>
