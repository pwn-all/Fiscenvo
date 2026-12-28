<script lang="ts">
	// Batches and serial numbers: what has expired or expires soon (with its value, to act before it is written
	// off), downloads, and a search that opens the full history of one batch or serial.
	import { onMount } from 'svelte';
	import { downloadBlob, get, getBlob } from '#lib/api.ts';
	import { sumAmounts, wholeInput } from '#lib/calc.ts';
	import { latest } from '#lib/latest.ts';
	import { errorText, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { money, num, today } from '#lib/format.ts';
	import { expiryState } from '#lib/items.ts';
	import { locName, type ExpiryReport, type Location, type LotRow } from '#lib/inventory.ts';
	import Field from './Field.svelte';
	import Modal from './Modal.svelte';
	import Icon from './Icon.svelte';
	import ExpiryBadge from './ExpiryBadge.svelte';
	import LotTrace from './LotTrace.svelte';

	let { cid, locations }: { cid: string; locations: Location[] } = $props();

	let days = $state('');
	let location = $state('');
	let report = $state<ExpiryReport | null>(null);
	let error = $state('');
	let busy = $state('');
	let q = $state('');
	let found = $state<LotRow[] | null>(null);
	let open = $state(false);
	let traced = $state<{ item_id: string; lot: string } | null>(null);

	const query = (format?: string) => {
		const p = new URLSearchParams();
		const within = wholeInput(days, 999);
		if (within) p.set('days', within);
		if (location) p.set('location', location);
		if (format) p.set('format', format);
		return `/api/companies/${cid}/stock/expiry?${p}`;
	};

	const [last, lastFound] = [latest(), latest()];
	$effect(() => {
		const path = query();
		error = '';
		last(get<ExpiryReport>(path)).then(
			(r) => {
				report = r;
				days ||= String(r.days); // the company's warning window
			},
			(e) => (error = errorText(e))
		);
	});

	async function search(e?: SubmitEvent) {
		e?.preventDefault();
		try {
			const p = new URLSearchParams();
			if (q.trim()) p.set('q', q.trim());
			found = (await lastFound(get<{ lots: LotRow[] }>(`/api/companies/${cid}/stock/lots?${p}`))).lots;
		} catch (err) {
			toastError(err);
		}
	}
	onMount(() => search());

	async function exportAs(format: 'csv' | 'xlsx' | 'pdf') {
		busy = format;
		try {
			downloadBlob(await getBlob(query(format)), `stock-expiry-${today()}.${format}`);
		} catch (e) {
			toastError(e);
		} finally {
			busy = '';
		}
	}

	function show(item_id: string, lot: string) {
		traced = { item_id, lot };
		open = true;
	}

	const where = (id: string) => locName(locations, id, t('stk.main'));
	const placesText = (r: LotRow) =>
		[
			t(r.tracking === 'serial' ? 'lot.serial' : 'lot.batch'),
			...r.places.map((p) => `${where(p.location_id)}${p.bin ? ` (${p.bin})` : ''}: ${num(p.quantity)}`),
			...(Number(r.in_transit) ? [`${t('stk.in_transit')}: ${num(r.in_transit)}`] : [])
		].join(' · ');
	const expired = $derived(report?.rows.filter((r) => r.days_left < 0) ?? []);
	const soon = $derived(report?.rows.filter((r) => r.days_left >= 0) ?? []);
	const sum = (rows: { value: string }[]) => sumAmounts(rows.map((r) => r.value));
	const warnDays = $derived(report?.days ?? 30);
</script>

<div class="stack loose">
	<section class="stack">
		<div class="row filters">
			<div class="days"><Field id="exp-days" label={t('lot.within_days')} bind:value={days} inputmode="numeric" dir="ltr" /></div>
			<Field
				id="exp-loc"
				label={t('stk.location')}
				bind:value={location}
				options={[{ value: '', label: t('stk.all_locations') }, ...locations.map((l) => ({ value: l.id, label: l.name || t('stk.main') }))]}
			/>
			<div class="row exports">
				{#each ['csv', 'xlsx', 'pdf'] as const as f (f)}
					<button type="button" class="btn sm" disabled={!!busy} onclick={() => exportAs(f)}><Icon name="download" size={16} />{f.toUpperCase()}</button>
				{/each}
			</div>
		</div>

		{#if error}
			<div class="alert danger" role="alert">{error}</div>
		{:else if report}
			<div class="figures">
				<div class="fig" class:bad={expired.length > 0}>
					<span class="small muted">{t('lot.expired')}</span><span class="big">{money(sum(expired))}</span><span class="small muted">{t('lot.batches_n', { n: expired.length })}</span>
				</div>
				<div class="fig" class:warnish={soon.length > 0}>
					<span class="small muted">{t('lot.expiring_within', { n: report.days })}</span><span class="big">{money(sum(soon))}</span><span class="small muted">{t('lot.batches_n', { n: soon.length })}</span>
				</div>
			</div>
			<section class="card flush">
				{#if report.rows.length}
					<div class="table-wrap">
						<table class="table">
							<thead>
								<tr>
									<th>{t('stk.item')}</th>
									<th>{t('lot.batch')}</th>
									<th>{t('lot.expiry')}</th>
									<th>{t('stk.location')}</th>
									<th class="num">{t('stk.quantity')}</th>
									<th class="num">{t('stk.value')}</th>
								</tr>
							</thead>
							<tbody>
								{#each report.rows as r, i (r.item_id + r.lot + r.location_id + (r.bin ?? '') + i)}
									<tr>
										<td class="it"><span class="stack tiny"><a href="/c/{cid}/items?open={r.item_id}">{r.name}</a>{#if r.sku}<span class="small muted mono">{r.sku}</span>{/if}</span></td>
										<td class="nw"><button type="button" class="linkish mono" dir="ltr" title={t('lot.trace')} onclick={() => show(r.item_id, r.lot)}>{r.lot}</button></td>
										<td>
											<span class="stack tiny">
												<ExpiryBadge expiry={r.expiry} status={r.days_left < 0 ? 'expired' : 'expiring'} />
												<span class="small muted">{r.days_left < 0 ? t('lot.days_ago', { n: -r.days_left }) : t('lot.days_left', { n: r.days_left })}</span>
											</span>
										</td>
										<td class="nw">{where(r.location_id)}{#if r.bin}{' · '}<span class="small muted" dir="ltr">{r.bin}</span>{/if}</td>
										<td class="num">{num(r.quantity)} <span class="small muted">{tc('unit', r.unit_code)}</span></td>
										<td class="num">{money(r.value)}</td>
									</tr>
								{/each}
							</tbody>
						</table>
					</div>
				{:else}
					<div class="empty"><h3>{t('lot.none_expiring')}</h3><p>{t('lot.none_expiring_sub', { n: report.days })}</p></div>
				{/if}
			</section>
			<p class="muted small">{t('lot.expiry_note')}</p>
		{:else}
			<div class="skeleton" style="height: 120px"></div>
		{/if}
	</section>

	<section class="card stack">
		<div class="stack tight">
			<h2 class="h3">{t('lot.find')}</h2>
			<p class="muted small">{t('lot.find_sub')}</p>
		</div>
		<form class="row search" onsubmit={search}>
			<input class="grow" bind:value={q} placeholder={t('lot.find_ph')} aria-label={t('lot.find_ph')} autocomplete="off" />
			<button type="submit" class="btn"><Icon name="search" size={16} />{t('common.search')}</button>
		</form>
		{#if found && found.length}
			<ul class="list">
				{#each found as r, i (r.item_id + r.lot + i)}
					<li>
						<button type="button" class="list-item row-btn" onclick={() => show(r.item_id, r.lot)}>
							<span class="grow stack tiny">
								<span class="strong">{r.name} · <span class="mono" dir="ltr">{r.lot}</span></span>
								<span class="small muted">{placesText(r)}</span>
							</span>
							{#if r.expiry}<ExpiryBadge expiry={r.expiry} status={expiryState(r.expiry, today(), warnDays)} />{/if}
							<span class="badge">{num(r.on_hand)} {tc('unit', r.unit_code)}</span>
						</button>
					</li>
				{/each}
			</ul>
		{:else if found}
			<p class="muted small">{t('lot.none_found')}</p>
		{/if}
	</section>
</div>

<Modal bind:open title={t('lot.trace')} wide>
	{#if traced}<LotTrace {cid} item_id={traced.item_id} lot={traced.lot} {locations} days={warnDays} />{/if}
</Modal>

<style>
	.filters {
		align-items: flex-end;
		gap: var(--s2);
	}
	.days {
		width: 9rem;
	}
	.exports {
		margin-inline-start: auto;
	}
	.figures {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(200px, 1fr));
		gap: var(--s1);
	}
	.fig {
		display: flex;
		flex-direction: column;
		gap: 2px;
		padding: var(--s2);
		border-radius: var(--radius);
		background: var(--surface);
		min-width: 0;
	}
	.fig.bad .big {
		color: var(--danger);
	}
	.fig.warnish .big {
		color: var(--warn);
	}
	.big {
		font-size: 1.3rem;
		letter-spacing: -0.02em;
	}
	.stack.tiny {
		gap: 2px;
	}
	.h3 {
		font-size: 1rem;
		margin: 0;
	}
	.search {
		flex-wrap: nowrap;
	}
	.linkish {
		border: 0;
		padding: 0;
		background: none;
		color: var(--accent);
		font: inherit;
		cursor: pointer;
	}
	.nw {
		white-space: nowrap;
	}
	.it {
		min-width: 10rem;
	}
	/* Phones: the batch and where it is on one line, its badges under it. */
	.row-btn {
		flex-wrap: wrap;
	}
	.row-btn .grow {
		flex-basis: 16rem;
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
	.row-btn:hover {
		background: var(--surface-2);
	}
</style>
