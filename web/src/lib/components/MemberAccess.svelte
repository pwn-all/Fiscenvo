<script lang="ts">
	// Access per area for one member (docs/SECURITY-MODEL.md "Access per area"): a grid of areas and levels,
	// the role's own level marked. Only levels up to the role's are offered, plus the one grant: payroll
	// totals for an accountant or a viewer.
	import { untrack } from 'svelte';
	import { get, put } from '#lib/api.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { toast, toastError } from '#lib/state.svelte.ts';
	import { AREAS, choices, type Area, type Level } from '#lib/access.ts';
	import type { Member } from '#lib/types.ts';
	import Modal from './Modal.svelte';

	let { cid, member = $bindable(null), onsaved }: { cid: string; member: Member | null; onsaved?: () => void } = $props();

	type Info = { role: string; defaults: Record<Area, Level>; access: Partial<Record<Area, Level>> };
	const COLUMNS: Level[] = ['full', 'view', 'totals', 'none'];
	let open = $state(false);
	let info = $state<Info | null>(null);
	// The totals column only where it is offered: payroll closed by the role (`choices`).
	const columns = $derived(COLUMNS.filter((l) => l !== 'totals' || info?.defaults.payroll === 'none'));
	let chosen = $state<Record<Area, Level>>({} as Record<Area, Level>);
	let busy = $state(false);

	$effect(() => {
		const m = member;
		if (m) untrack(() => load(m));
	});

	async function load(m: Member) {
		info = null;
		open = true;
		try {
			info = await get<Info>(`/api/companies/${cid}/members/${m.user_id}/access`);
			chosen = { ...info.defaults, ...info.access };
		} catch (e) {
			toastError(e);
			open = false;
		}
	}

	async function save() {
		if (!info || !member) return;
		const access = Object.fromEntries(AREAS.filter((a) => chosen[a] !== info!.defaults[a]).map((a) => [a, chosen[a]]));
		busy = true;
		try {
			await put(`/api/companies/${cid}/members/${member.user_id}/access`, { access });
			toast(t('acc.saved'));
			open = false;
			onsaved?.();
		} catch (e) {
			toastError(e);
		} finally {
			busy = false;
		}
	}
</script>

<Modal bind:open title={member ? t('acc.title', { name: member.name }) : ''} wide onclose={() => (member = null)}>
	{#if !info}
		<div class="skeleton" style="height: 320px" aria-busy="true"></div>
	{:else}
		<div class="stack">
			<p class="small muted">{t('acc.hint', { role: tc('role', info.role) })}</p>
			<div class="table-wrap">
				<table class="table access">
					<thead>
						<tr>
							<th scope="col">{t('acc.area')}</th>
							{#each columns as l (l)}<th scope="col" class="c">{t(`acc.level.${l}`)}</th>{/each}
						</tr>
					</thead>
					<tbody>
						{#each AREAS as a (a)}
							{@const offered = choices(a, info.defaults[a])}
							<tr class:changed={chosen[a] !== info.defaults[a]}>
								<th scope="row">{t(`acc.area.${a}`)}</th>
								{#each columns as l (l)}
									<td class="c">
										{#if offered.includes(l)}
											<label class="cell">
												<input type="radio" name="acc-{a}" value={l} bind:group={chosen[a]} aria-label="{t(`acc.area.${a}`)}: {t(`acc.level.${l}`)}" />
												{#if info.defaults[a] === l}<span class="badge">{t('acc.role')}</span>{/if}
											</label>
										{:else}
											<span class="muted" aria-hidden="true">–</span>
										{/if}
									</td>
								{/each}
							</tr>
						{/each}
					</tbody>
				</table>
			</div>
			{#if columns.includes('totals')}<p class="small muted">{t('acc.totals_note')}</p>{/if}
			<p class="small muted">{t('acc.note')}</p>
			<div class="row end">
				<button type="button" class="btn ghost" onclick={() => (chosen = { ...info!.defaults })}>{t('acc.reset')}</button>
				<button type="button" class="btn primary" onclick={save} disabled={busy}>{t('common.save')}</button>
			</div>
		</div>
	{/if}
</Modal>

<style>
	.access th[scope='row'] {
		font-size: 0.93rem;
		font-weight: 450;
		color: var(--text);
	}
	.access .c {
		text-align: center;
	}
	.access th,
	.access td {
		padding-block: 8px;
		padding-inline: 8px;
	}
	.cell {
		display: inline-flex;
		flex-direction: column;
		align-items: center;
		gap: 2px;
		min-width: var(--tap);
		min-height: var(--tap);
		justify-content: center;
		cursor: pointer;
	}
	.cell input {
		width: 20px;
		height: 20px;
		margin: 0;
		accent-color: var(--accent);
	}
	.cell .badge {
		font-size: 0.7rem;
	}
	tr.changed th[scope='row'] {
		font-weight: 600;
	}
</style>
