<script lang="ts">
	// Fixed asset register: manual assets and capitalised expenses, depreciation schedule, disposal.
	import { untrack } from 'svelte';
	import { get, post, put } from '#lib/api.ts';
	import { canWrite, errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { date, money, today } from '#lib/format.ts';
	import { accountName, type Account, type FixedAsset } from '#lib/ledger.ts';
	import Field from '#lib/components/Field.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import Amount from '#lib/components/Amount.svelte';
	import History from '#lib/components/History.svelte';

	// `adjusting`: corrections by adjusting entries only (docs/LEDGER.md): a posted asset keeps its acquisition and
	// depreciation, a disposal is recorded once, and a manual asset is corrected by reversing it and entering it again.
	let { cid, accounts, adjusting = false }: { cid: string; accounts: Account[]; adjusting?: boolean } = $props();
	const base = $derived(`/api/companies/${cid}/ledger/fixed-assets`);

	let list = $state<FixedAsset[] | null>(null);
	let error = $state('');
	async function load() {
		try {
			list = await get<FixedAsset[]>(base);
		} catch (e) {
			error = errorText(e);
		}
	}
	$effect(() => {
		cid;
		untrack(load);
	});
	const totals = $derived.by(() => {
		const sum = (k: 'cost' | 'net_book_value') => (list ?? []).filter((a) => !a.reversal).reduce((s, a) => s + Number(a[k]), 0).toFixed(2);
		return { cost: sum('cost'), nbv: sum('net_book_value') };
	});

	// Add / edit ------------------------------------------------------------------------------
	type Form = { name: string; acquired: string; cost: string; residual: string; useful_life_months: string; paid_from: string; disposed: boolean; disposed_on: string; proceeds: string; notes: string };
	let open = $state(false);
	let editing = $state<FixedAsset | null>(null);
	let f = $state<Form>(blank());
	let errors = $state<Record<string, string>>({});
	let busy = $state(false);
	function blank(): Form {
		return { name: '', acquired: today(), cost: '', residual: '0', useful_life_months: '36', paid_from: '1010', disposed: false, disposed_on: today(), proceeds: '0', notes: '' };
	}
	let correcting = $state(false);
	const frozen = $derived(adjusting && !!editing && !correcting);
	function edit(a: FixedAsset | null) {
		editing = a;
		correcting = false;
		f = a
			? {
					name: a.name,
					acquired: a.acquired,
					cost: a.cost,
					residual: a.residual,
					useful_life_months: String(a.useful_life_months),
					paid_from: a.paid_from ?? '1010',
					disposed: !!a.disposed,
					disposed_on: a.disposed ?? today(),
					proceeds: a.proceeds,
					notes: a.notes ?? ''
				}
			: blank();
		errors = {};
		open = true;
	}
	const fromExpense = $derived(editing?.source === 'expense');

	async function save(e: SubmitEvent) {
		e.preventDefault();
		busy = true;
		errors = {};
		const body = {
			name: f.name,
			acquired: f.acquired,
			cost: f.cost,
			residual: f.residual || '0',
			useful_life_months: Number(f.useful_life_months),
			paid_from: f.paid_from,
			disposed: f.disposed ? f.disposed_on : undefined,
			proceeds: f.disposed ? f.proceeds || '0' : undefined,
			notes: f.notes || undefined
		};
		try {
			if (editing && correcting) await post(`${base}/${editing.id}/reverse`, { replacement: body });
			else if (editing) await put(`${base}/${editing.id}`, body);
			else await post(base, body);
			open = false;
			toast(t('lg.asset_saved'));
			await load();
		} catch (err) {
			errors = fieldErrors(err);
			toastError(err);
		} finally {
			busy = false;
		}
	}

	async function reverseOnly(a: FixedAsset) {
		if (!(await ask({ title: t('lg.assets.reverse_title'), body: t('lg.assets.reverse_body'), confirm: t('lg.reverse'), danger: true }))) return;
		try {
			await post(`${base}/${a.id}/reverse`, {});
			open = false;
			toast(t('lg.reversed_done'));
			await load();
		} catch (err) {
			toastError(err);
		}
	}
</script>

<div class="stack">
	<div class="row between">
		<p class="small muted grow">{t('lg.assets.hint')}</p>
		{#if canWrite()}<button class="btn primary" onclick={() => edit(null)}><Icon name="plus" size={18} />{t('lg.assets.new')}</button>{/if}
	</div>
	{#if error}<div class="alert danger" role="alert">{error}</div>{/if}
	{#if !list}
		<div class="skeleton" style="height: 160px"></div>
	{:else if !list.length}
		<div class="card empty"><h3>{t('lg.assets.empty')}</h3><p>{t('lg.assets.empty_sub')}</p></div>
	{:else}
		<div class="stats">
			<div class="card stat"><span class="muted small">{t('lg.assets.cost')}</span><span class="value"><Amount value={totals.cost} /></span></div>
			<div class="card stat"><span class="muted small">{t('lg.assets.nbv')}</span><span class="value"><Amount value={totals.nbv} /></span></div>
		</div>
		<section class="card flush">
			<div class="table-wrap">
				<table class="table">
					<thead>
						<tr><th>{t('lg.assets.name')}</th><th>{t('lg.assets.acquired')}</th><th class="num">{t('lg.assets.cost')}</th><th class="num">{t('lg.assets.monthly')}</th><th class="num">{t('lg.assets.accumulated')}</th><th class="num">{t('lg.assets.nbv')}</th></tr>
					</thead>
					<tbody>
						{#each list as a (a.id)}
							<tr class="link" onclick={() => edit(a)}>
								<td>
									<span class="strong">{a.name}</span>
									{#if a.source === 'expense'}<span class="badge info">{t('lg.assets.from_expense')}</span>{/if}
									{#if a.disposed}<span class="badge">{t('lg.assets.disposed_on', { date: date(a.disposed) })}</span>{/if}
									{#if a.reversal}<span class="badge">{t('lg.reversed')}</span>{/if}
									{#if a.corrects}<span class="badge info">{t('exp.correction_badge')}</span>{/if}
								</td>
								<td class="nowrap">{date(a.acquired)}</td>
								<td class="num">{money(a.cost)}</td>
								<td class="num">{money(a.monthly_depreciation)}</td>
								<td class="num">{money(a.accumulated_depreciation)}</td>
								<td class="num strong">{money(a.net_book_value)}</td>
							</tr>
						{/each}
					</tbody>
				</table>
			</div>
		</section>
	{/if}
</div>

<Modal bind:open title={editing ? editing.name : t('lg.assets.new')} wide>
	<form class="stack" onsubmit={save} novalidate>
		{#if editing?.reversal}<div class="alert">{t('exp.reversed_on', { date: date(editing.reversal.at.slice(0, 10)) })}</div>
		{:else if correcting}<div class="alert warn">{t('lg.assets.correcting_banner')}</div>
		{:else if frozen}<div class="alert">{t('lg.assets.adjusting_banner')}</div>{/if}
		<fieldset class="stack" disabled={!canWrite() || !!editing?.reversal}>
			{#if fromExpense}<div class="alert">{t('lg.assets.expense_note')}</div>{/if}
			<div class="grid c2">
				<Field id="fa-name" label={t('lg.assets.name')} bind:value={f.name} error={errors.name} optional={fromExpense} disabled={frozen} />
				<Field id="fa-acquired" label={t('lg.assets.acquired')} type="date" bind:value={f.acquired} error={errors.acquired} readonly={fromExpense} disabled={frozen} />
				<Field id="fa-cost" label={t('lg.assets.cost')} bind:value={f.cost} inputmode="decimal" dir="ltr" error={errors.cost} readonly={fromExpense} disabled={frozen} />
				<Field id="fa-residual" label={t('lg.assets.residual')} bind:value={f.residual} inputmode="decimal" dir="ltr" error={errors.residual} hint={t('lg.assets.residual_hint')} disabled={frozen} />
				<Field id="fa-life" label={t('lg.assets.life')} bind:value={f.useful_life_months} inputmode="numeric" dir="ltr" error={errors.useful_life_months} readonly={fromExpense} disabled={frozen} />
				{#if !fromExpense}
					<Field id="fa-paid" label={t('lg.assets.paid_from')} bind:value={f.paid_from} options={accounts.map((a) => ({ value: a.code, label: `${a.code} · ${accountName(a)}` }))} error={errors.paid_from} disabled={frozen} />
				{/if}
			</div>
			<label class="check"><input type="checkbox" bind:checked={f.disposed} disabled={frozen && !!editing?.disposed} /><span>{t('lg.assets.dispose')}</span></label>
			{#if f.disposed}
				<div class="grid c2">
					<Field id="fa-disposed" label={t('lg.assets.disposed')} type="date" bind:value={f.disposed_on} error={errors.disposed} disabled={frozen && !!editing?.disposed} />
					<Field id="fa-proceeds" label={t('lg.assets.proceeds')} bind:value={f.proceeds} inputmode="decimal" dir="ltr" error={errors.proceeds} disabled={frozen && !!editing?.disposed} />
				</div>
			{/if}
			<Field id="fa-notes" label={t('exp.notes')} type="textarea" rows={2} bind:value={f.notes} optional error={errors.notes} />
		</fieldset>
		{#if editing?.schedule.length}
			<details>
				<summary class="strong">{t('lg.assets.schedule')}</summary>
				<div class="table-wrap schedule">
					<table class="table">
						<tbody>
							{#each editing.schedule as row (row.date)}
								<tr><td>{date(row.date)}</td><td class="num">{money(row.amount)}</td></tr>
							{/each}
						</tbody>
					</table>
				</div>
			</details>
		{/if}
		<div class="row between wrap">
			<div class="row">
				{#if frozen && canWrite() && editing && !fromExpense && !editing.reversal}
					<button type="button" class="btn sm" onclick={() => (correcting = true)}>{t('exp.reenter')}</button>
					<button type="button" class="btn sm ghost" onclick={() => reverseOnly(editing!)}>{t('lg.reverse')}</button>
				{/if}
			</div>
			<div class="row">
				<button type="button" class="btn" onclick={() => (open = false)}>{canWrite() ? t('common.cancel') : t('common.close')}</button>
				{#if canWrite() && !editing?.reversal}<button class="btn primary" disabled={busy}>{busy ? t('common.loading') : correcting ? t('exp.reenter_save') : t('common.save')}</button>{/if}
			</div>
		</div>
	</form>
	{#if editing}{#key editing.id}<History {cid} kind="fixed_assets" id={editing.id} />{/key}{/if}
</Modal>

<style>
	.stats {
		display: grid;
		grid-template-columns: repeat(2, minmax(0, 1fr));
		gap: var(--s2);
	}
	.stat {
		display: flex;
		flex-direction: column;
		gap: 6px;
	}
	.value {
		font-size: clamp(1.4rem, 1rem + 1.2vw, 2rem);
	}
	.nowrap {
		white-space: nowrap;
	}
	.schedule {
		max-height: 260px;
		overflow-y: auto;
		margin-block-start: var(--s1);
	}
	details summary {
		cursor: pointer;
	}
</style>
