<script lang="ts">
	// One batch or serial number: where it is now and every movement it took part in (receipt to sale or return).
	import { get } from '#lib/api.ts';
	import { latest } from '#lib/latest.ts';
	import { errorText } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { date, money, num, today } from '#lib/format.ts';
	import { expiryState } from '#lib/items.ts';
	import { locName, type Location, type LotTrace } from '#lib/inventory.ts';
	import ExpiryBadge from './ExpiryBadge.svelte';

	let { cid, item_id, lot, locations, days }: { cid: string; item_id: string; lot: string; locations: Location[]; days: number } = $props();

	let data = $state<LotTrace | null>(null);
	let error = $state('');

	const last = latest();
	$effect(() => {
		const q = new URLSearchParams({ item_id, lot });
		data = null;
		error = '';
		last(get<LotTrace>(`/api/companies/${cid}/stock/lots/trace?${q}`)).then(
			(r) => (data = r),
			(e) => (error = errorText(e))
		);
	});

	const where = (id: string) => locName(locations, id, t('stk.main'));
	const link = (m: LotTrace['movements'][number]) =>
		m.kind === 'sale' || m.kind === 'return'
			? `/c/${cid}/invoices/${m.source_id}`
			: m.kind === 'transfer'
				? `/c/${cid}/inventory?tab=transfers&open=${m.source_id}`
				: m.kind === 'assembly'
					? `/c/${cid}/inventory?tab=assemblies&open=${m.source_id}`
					: null;
</script>

{#if error}
	<div class="alert danger" role="alert">{error}</div>
{:else if !data}
	<div class="skeleton" style="height: 120px"></div>
{:else}
	<div class="stack">
		<div class="row between">
			<span class="stack tiny">
				<span class="strong">{data.name}</span>
				<span class="small muted">{t(data.tracking === 'serial' ? 'lot.serial' : 'lot.batch')} <span class="mono" dir="ltr">{data.lot}</span></span>
			</span>
			<span class="row">
				{#if data.expiry}<ExpiryBadge expiry={data.expiry} status={expiryState(data.expiry, today(), days)} />{/if}
				<span class="badge">{t('lot.on_hand_n', { n: num(data.on_hand) })}</span>
			</span>
		</div>
		{#if data.places.length}
			<div class="row places" aria-label={t('lot.where_now')}>
				{#each data.places as p, i (i)}
					<span class="chip">{[where(p.location_id), p.bin].filter(Boolean).join(' · ')} · <strong>{num(p.quantity)}</strong></span>
				{/each}
			</div>
		{/if}
		<div class="table-wrap">
			<table class="table">
				<thead>
					<tr>
						<th>{t('items.col_date')}</th>
						<th>{t('items.col_kind')}</th>
						<th>{t('stk.location')}</th>
						<th class="num">{t('items.col_qty')}</th>
						<th class="num wide">{t('items.col_cost')}</th>
					</tr>
				</thead>
				<tbody>
					{#each data.movements as m, i (m.source_id + i)}
						{@const href = link(m)}
						<tr>
							<td class="nw">{date(m.date)}</td>
							<td>
								<span class="stack tiny">
									<span>{t(`items.mv.${m.kind}`)}</span>
									{#if href}<a class="small mono nw" {href}>{m.reference || '—'}</a>{:else if m.reference}<span class="small muted">{m.reference}</span>{/if}
								</span>
							</td>
							<td>{where(m.location_id)}{#if m.lots?.[0]?.bin}{' · '}<span class="small muted" dir="ltr">{m.lots[0].bin}</span>{/if}</td>
							<td class="num" dir="ltr">{Number(m.quantity) > 0 ? '+' : ''}{num(m.quantity)}</td>
							<td class="num wide">{money(m.unit_cost)}</td>
						</tr>
					{:else}
						<tr><td colspan="5" class="muted">{t('items.no_movements')}</td></tr>
					{/each}
				</tbody>
			</table>
		</div>
	</div>
{/if}

<style>
	.stack.tiny {
		gap: 2px;
	}
	.places {
		gap: 6px;
	}
	.nw {
		white-space: nowrap;
	}
	@media (max-width: 639px) {
		.wide {
			display: none;
		}
	}
	.chip {
		display: inline-flex;
		gap: 4px;
		padding: 4px 12px;
		border-radius: 999px;
		background: var(--surface-2);
		font-size: 0.85rem;
	}
</style>
