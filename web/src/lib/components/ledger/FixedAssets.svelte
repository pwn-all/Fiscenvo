<script lang="ts">
	// Fixed asset register: manual assets and capitalised expenses, depreciation schedule, disposal, and the VAT
	// capital assets scheme (docs/TAX-FILING.md "Capital assets scheme").
	import { untrack } from 'svelte';
	import { get, post, put } from '#lib/api.ts';
	import { canWrite, errorText, fieldErrors, level, toast, toastError } from '#lib/state.svelte.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { date, money, today } from '#lib/format.ts';
	import { accountName, type Account, type CapitalScheme, type FixedAsset } from '#lib/ledger.ts';
	import Field from '#lib/components/Field.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import Amount from '#lib/components/Amount.svelte';
	import History from '#lib/components/History.svelte';
	import LinkedFiles from '#lib/components/LinkedFiles.svelte';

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
	type Form = { name: string; acquired: string; cost: string; residual: string; useful_life_months: string; paid_from: string; disposed: boolean; disposed_on: string; proceeds: string; notes: string; cas: boolean; building: boolean; first_use: string; input_tax: string; initial_percent: string; uses: CapitalScheme['uses']; disposal: string; transferred: string; continues: string };
	let open = $state(false);
	let editing = $state<FixedAsset | null>(null);
	let f = $state<Form>(blank());
	let errors = $state<Record<string, string>>({});
	let busy = $state(false);
	function blank(): Form {
		return { name: '', acquired: today(), cost: '', residual: '0', useful_life_months: '36', paid_from: '1010', disposed: false, disposed_on: today(), proceeds: '0', notes: '', ...scheme(null) };
	}
	function scheme(c: CapitalScheme | null | undefined) {
		return { cas: !!c, building: !!c?.building, first_use: c?.first_use ?? '', input_tax: c?.input_tax ?? '', initial_percent: c?.initial_percent ?? '', uses: (c?.uses ?? []).map((u) => ({ ...u })), disposal: c?.disposal ?? '', transferred: c?.transferred ?? '', continues: c?.continues ? String(c.continues) : '' };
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
					notes: a.notes ?? '',
					...scheme(a.capital_scheme)
				}
			: blank();
		errors = {};
		open = true;
	}
	const fromExpense = $derived(editing?.source === 'expense');
	const sold = $derived(editing?.sale && !editing.sale.returned ? editing.sale : null);
	// Executive Regulation Art. 57(1): AED 5,000,000 or more excluding VAT, 5 years or more (10 for a building).
	const casCandidate = $derived(Number(f.cost) >= 5_000_000 && Number(f.useful_life_months) >= 60);
	const intervals = $derived(f.building ? 10 : 5);
	const attributions = $derived((['taxable', 'exempt', 'residual'] as const).map((v) => ({ value: v, label: t(`vr.attr.${v}`) })));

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
			disposed: f.disposed && !sold ? f.disposed_on : undefined,
			proceeds: f.disposed && !sold ? f.proceeds || '0' : undefined,
			notes: f.notes || undefined,
			capital_scheme: f.cas
				? {
						building: f.building,
						first_use: f.first_use || null,
						input_tax: f.input_tax || null,
						initial_percent: f.initial_percent || null,
						uses: f.uses.filter((u) => u.year <= intervals),
						disposal: f.disposed ? f.disposal || null : null,
						transferred: f.transferred || null,
						continues: f.continues ? Number(f.continues) : null
					}
				: null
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
			{#if sold}
				<!-- Sold on an invoice: the invoice holds the supply and its VAT, the register the disposal. -->
				<div class="alert">{t('lg.assets.sold_on', { date: date(sold.date), amount: money(sold.proceeds) })} <a href="/c/{cid}/invoices/{sold.invoice_id}">{t('lg.assets.open_invoice')}</a></div>
			{:else}
				<label class="check"><input type="checkbox" bind:checked={f.disposed} disabled={frozen && !!editing?.disposed} /><span>{t('lg.assets.dispose')}</span></label>
				{#if f.disposed}
					<div class="grid c2">
						<Field id="fa-disposed" label={t('lg.assets.disposed')} type="date" bind:value={f.disposed_on} error={errors.disposed} disabled={frozen && !!editing?.disposed} />
						<Field id="fa-proceeds" label={t('lg.assets.proceeds')} bind:value={f.proceeds} inputmode="decimal" dir="ltr" error={errors.proceeds} hint={t('lg.assets.proceeds_hint')} disabled={frozen && !!editing?.disposed} />
					</div>
				{/if}
				{#if editing && !editing.disposed && level('accounting') === 'full'}<p class="small"><a href="/c/{cid}/invoices/new?asset={editing.id}">{t('lg.assets.sell')}</a></p>{/if}
			{/if}
			<label class="check"><input type="checkbox" bind:checked={f.cas} /><span>{t('vr.cas.on')}</span></label>
			{#if f.cas}
				<p class="small muted">{t('vr.cas.how')}</p>
				<label class="check"><input type="checkbox" bind:checked={f.building} /><span>{t('vr.cas.building')}</span></label>
				<div class="grid c2">
					<Field id="fa-first-use" label={t('vr.cas.first_use')} type="date" bind:value={f.first_use} optional hint={t('vr.cas.first_use_hint')} error={errors['capital_scheme.first_use']} />
					<Field id="fa-w" label={t('vr.cas.input_tax')} bind:value={f.input_tax} inputmode="decimal" dir="ltr" optional={fromExpense} hint={fromExpense ? t('vr.cas.from_purchase') : undefined} error={errors['capital_scheme.input_tax']} />
					<Field id="fa-x" label={t('vr.cas.initial_percent')} bind:value={f.initial_percent} inputmode="numeric" dir="ltr" maxlength={3} optional={fromExpense} hint={fromExpense ? t('vr.cas.x_hint') : undefined} error={errors['capital_scheme.initial_percent']} />
				</div>
				{#each f.uses as u, i (i)}
					<div class="row line">
						<Field id="fa-uy-{i}" label={t('vr.cas.from_year')} bind:value={u.year} options={Array.from({ length: intervals - 1 }, (_, k) => ({ value: k + 2, label: String(k + 2) }))} error={errors[`capital_scheme.uses.${i}.year`]} />
						<Field id="fa-ua-{i}" label={t('vr.cas.use')} bind:value={u.attribution} options={attributions} error={errors[`capital_scheme.uses.${i}.attribution`]} />
						<button type="button" class="btn ghost icon" aria-label={t('common.delete')} onclick={() => (f.uses = f.uses.filter((_, n) => n !== i))}><Icon name="trash" size={18} /></button>
					</div>
				{/each}
				<div><button type="button" class="btn" onclick={() => f.uses.push({ year: 2, attribution: 'exempt' })}><Icon name="plus" size={18} />{t('vr.cas.add_use')}</button></div>
				<div class="grid c2">
					<Field id="fa-transferred" label={t('vr.cas.transferred')} type="date" bind:value={f.transferred} optional hint={t('vr.cas.transferred_hint')} error={errors['capital_scheme.transferred']} />
					<Field id="fa-continues" label={t('vr.cas.continues')} bind:value={f.continues} options={[{ value: '', label: '—' }, ...Array.from({ length: intervals - 1 }, (_, k) => ({ value: String(k + 2), label: String(k + 2) }))]} hint={t('vr.cas.continues_hint')} error={errors['capital_scheme.continues']} />
				</div>
				{#if f.disposed && !f.transferred}
					<Field id="fa-disposal" label={t('vr.cas.disposal')} bind:value={f.disposal} options={[{ value: '', label: '—' }, ...(['taxable', 'exempt', 'non_business'] as const).map((v) => ({ value: v, label: t(`vr.cas.disposal.${v}`) }))]} error={errors['capital_scheme.disposal']} />
				{/if}
			{:else if casCandidate}
				<p class="alert small">{t('vr.cas.candidate')}</p>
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
	{#if editing}{#key editing.id}<LinkedFiles {cid} kind="fixed_asset" id={editing.id} /><History {cid} kind="fixed_assets" id={editing.id} />{/key}{/if}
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
	.line {
		align-items: flex-end;
		flex-wrap: wrap;
	}
</style>
