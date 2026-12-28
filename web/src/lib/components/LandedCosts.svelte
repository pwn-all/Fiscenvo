<script lang="ts">
	// Landed costs: freight, duty, insurance or clearing on a supplier's bill, spread over the stock receipts it
	// brought in, so it becomes part of their cost (IAS 2.10–11). Recoverable import VAT is never part of it. A supplier's
	// credit note for a price comes off the receipts of its bill the same way: the form asks for the amount as it is on the
	// credit note, the server takes it negative.
	import { onMount } from 'svelte';
	import { page } from '$app/state';
	import { ApiError, get, post } from '#lib/api.ts';
	import { sumAmounts } from '#lib/calc.ts';
	import { latest } from '#lib/latest.ts';
	import { canWrite, errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { dateIsRight } from '#lib/datecheck.ts';
	import { date, money, num } from '#lib/format.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { isDecimal } from '#lib/validators.ts';
	import { CHARGES, METHODS, locName, type LandedCost, type LandedExpense, type Location, type StockReceipt } from '#lib/inventory.ts';
	import type { Item } from '#lib/items.ts';
	import Field from './Field.svelte';
	import Picker from './Picker.svelte';
	import Stepper from './Stepper.svelte';
	import Modal from './Modal.svelte';
	import Icon from './Icon.svelte';

	let { cid, locations, items }: { cid: string; locations: Location[]; items: Item[] } = $props();

	let list = $state<LandedCost[] | null>(null);
	let error = $state('');
	let open = $state(false);
	let current = $state<LandedCost | null>(null);
	let busy = $state(false);

	// The form, step by step.
	let step = $state(1);
	let expenses = $state<LandedExpense[]>([]);
	let receipts = $state<StockReceipt[]>([]);
	let q = $state('');
	// No date: the server takes the latest receipt's date.
	let f = $state({ expense_id: '', amount: '', charge: 'freight', method: 'value', date: '', notes: '', movement_ids: [] as string[] });
	let preview = $state<LandedCost | null>(null);
	let errs = $state<Record<string, string>>({});

	const base = $derived(`/api/companies/${cid}/stock/landed-costs`);
	const where = (id: string) => locName(locations, id, t('stk.main'));
	const itemName = (id: string) => items.find((i) => i.id === id)?.name ?? '—';
	const expense = $derived(expenses.find((x) => x.id === f.expense_id));
	/** Without the minus of a credit note. */
	const size = (x: string) => x.replace('-', '');
	const picked = $derived(receipts.filter((r) => f.movement_ids.includes(r.movement_id)));
	const receiptOf = (id: string) => receipts.find((r) => r.movement_id === id);

	async function load() {
		try {
			list = await get<LandedCost[]>(base);
			const want = page.url.searchParams.get('open');
			const hit = want && list.find((x) => x.id === want);
			if (hit) show(hit);
		} catch (e) {
			error = errorText(e);
		}
	}
	onMount(load);

	function show(x: LandedCost) {
		current = x;
		open = true;
	}

	async function start() {
		current = null;
		step = 1;
		preview = null;
		errs = {};
		q = '';
		f = { expense_id: '', amount: '', charge: 'freight', method: 'value', date: '', notes: '', movement_ids: [] };
		open = true;
		try {
			[expenses, receipts] = await Promise.all([
				get<{ expenses: LandedExpense[] }>(`${base}/expenses`).then((r) => r.expenses.filter((x) => Number(x.available))),
				get<{ receipts: StockReceipt[] }>(`/api/companies/${cid}/stock/receipts`).then((r) => r.receipts)
			]);
		} catch (e) {
			toastError(e);
		}
	}

	const last = latest();
	async function find(e: SubmitEvent) {
		e.preventDefault();
		try {
			const found = (await last(get<{ receipts: StockReceipt[] }>(`/api/companies/${cid}/stock/receipts?q=${encodeURIComponent(q.trim())}`))).receipts;
			// Chosen receipts stay listed while searching for more.
			receipts = [...picked, ...found.filter((r) => !f.movement_ids.includes(r.movement_id))];
		} catch (err) {
			toastError(err);
		}
	}

	function pickExpense(id: string) {
		const x = expenses.find((e) => e.id === id);
		// What a credit note is for: the receipts of its bill, by their price.
		if (x?.credit_note) [f.charge, f.method, f.movement_ids] = ['other', 'value', [...(x.movement_ids ?? [])]];
		else if (expense?.credit_note) f.movement_ids = [];
		f.expense_id = id;
		f.amount = size(x?.available ?? '');
	}

	/** What blocks leaving a step (local checks; the server repeats them). */
	function check(n: number): Record<string, string> {
		if (n === 1) {
			if (!f.expense_id) return { expense_id: 'required' };
			if (!isDecimal(f.amount.trim(), 2) || Number(f.amount) <= 0) return { amount: 'invalid_decimal' };
			if (expense && Number(f.amount) > Number(size(expense.available))) return { amount: 'out_of_range' };
		}
		if (n === 3 && !f.movement_ids.length) return { movement_ids: 'required' };
		return {};
	}

	const body = (dry: boolean) => ({
		expense_id: f.expense_id,
		charge: f.charge,
		method: f.method,
		amount: f.amount.trim() ? `${expense?.credit_note ? '-' : ''}${f.amount.trim()}` : undefined,
		date: f.date || undefined,
		movement_ids: f.movement_ids,
		notes: f.notes.trim() || undefined,
		preview: dry || undefined
	});

	async function go(n: number) {
		for (let s = 1; s < n; s++) {
			errs = check(s);
			if (Object.keys(errs).length) return void (step = s);
		}
		step = n;
		if (n === 4) {
			busy = true;
			preview = null;
			try {
				preview = await post<LandedCost>(base, body(true));
			} catch (e) {
				failed(e);
			} finally {
				busy = false;
			}
		}
	}

	/** A closed period: back to the step with the date, to pick one in an open period. */
	function failed(e: unknown) {
		errs = fieldErrors(e);
		if (e instanceof ApiError && e.error === 'period_locked') {
			errs = { date: 'period_locked' };
			step = 2;
		}
		toastError(e);
	}

	async function save() {
		if (!(await dateIsRight(f.date))) return;
		busy = true;
		try {
			const x = await post<LandedCost>(base, body(false));
			list = [x, ...(list ?? [])];
			current = x;
			toast(t('lot.landed_done'));
		} catch (e) {
			failed(e);
		} finally {
			busy = false;
		}
	}

	async function cancel() {
		if (!(await ask({ title: t('lot.cancel_landed'), body: t('lot.cancel_landed_body'), danger: true }))) return;
		busy = true;
		try {
			const x = await post<LandedCost>(`${base}/${current!.id}/cancel`);
			list = list!.map((y) => (y.id === x.id ? x : y));
			current = x;
			toast(t('stk.done_cancel'));
		} catch (e) {
			toastError(e);
		} finally {
			busy = false;
		}
	}

	const expenseOpts = $derived(
		expenses.map((x) => ({
			value: x.id,
			label: [x.supplier_name, x.document_number].filter(Boolean).join(' · '),
			hint: [x.credit_note ? t('exp.doc.credit_note') : '', date(x.date), x.description].filter(Boolean).join(' · '),
			badge: t('lot.available', { amount: money(size(x.available)) }),
			tone: 'ok' as const
		}))
	);
	const chargeOpts = CHARGES.map((c) => ({ value: c, label: t(`lot.ch.${c}`) }));
	const methodOpts = $derived(METHODS.map((m) => ({ value: m, label: t(`lot.by.${m}`), hint: t(`lot.byh.${m}`) })));
	const steps = $derived([
		{ label: t('lot.step_expense'), done: step > 1 },
		{ label: t('lot.step_charge'), done: step > 2 },
		{ label: t('lot.step_receipts'), done: step > 3 },
		{ label: t('lot.step_preview'), done: false }
	]);
	const pickedValue = $derived(sumAmounts(picked.map((r) => r.value)));
	const perUnit = (l: LandedCost['lines'][number]) => (Number(l.quantity) ? ((Number(l.value) + Number(l.amount)) / Number(l.quantity)).toFixed(2) : '0');
</script>

<div class="stack loose">
	{#if canWrite()}
		<div class="row end"><button type="button" class="btn primary" onclick={start}><Icon name="plus" size={18} />{t('lot.new_landed')}</button></div>
	{/if}

	<section class="card flush" aria-live="polite">
		{#if error}
			<div class="alert danger" role="alert">{error}</div>
		{:else if !list}
			<div class="stack" style="padding: 16px">{#each [1, 2] as i (i)}<div class="skeleton" style="height: 44px"></div>{/each}</div>
		{:else if !list.length}
			<div class="empty"><h3>{t('lot.no_landed')}</h3><p>{t('lot.no_landed_sub')}</p></div>
		{:else}
			<ul class="list">
				{#each list as x (x.id)}
					<li>
						<button type="button" class="list-item row-btn" onclick={() => show(x)}>
							<span class="grow stack tiny">
								<span class="strong">{t(`lot.ch.${x.charge}`)} · {money(x.amount)}</span>
								<span class="small muted"><span class="mono">{x.number}</span> · {date(x.date)} · {t(`lot.by.${x.method}`)} · {t('lot.receipts_n', { n: x.lines.length })}</span>
							</span>
							<span class="badge {x.status === 'posted' ? 'ok' : 'danger'}">{t(`lot.st.${x.status}`)}</span>
						</button>
					</li>
				{/each}
			</ul>
		{/if}
	</section>
	<p class="muted small">{t('lot.landed_note')}</p>
</div>

{#snippet allocation(x: LandedCost)}
	<div class="table-wrap">
		<table class="table">
			<thead>
				<tr>
					<th>{t('lot.receipt')}</th>
					<th class="num">{t('stk.quantity')}</th>
					<th class="num wide">{t('lot.receipt_value')}</th>
					<th class="num">{t('lot.allocated')}</th>
					<th class="num wide">{t('lot.unit_after')}</th>
				</tr>
			</thead>
			<tbody>
				{#each x.lines as l (l.movement_id)}
					{@const r = receiptOf(l.movement_id)}
					<tr>
						<td>
							<span class="stack tiny">
								<span>{r?.name ?? itemName(l.item_id)}</span>
								{#if r}<span class="small muted">{[date(r.date), r.reference].filter(Boolean).join(' · ')}</span>{/if}
							</span>
						</td>
						<td class="num">{num(l.quantity)}</td>
						<td class="num wide">{money(l.value)}</td>
						<td class="num strong nw">{money(l.amount)}</td>
						<td class="num wide">{money(perUnit(l))}</td>
					</tr>
				{/each}
				<tr class="strong"><td>{t('tot.total')}</td><td></td><td class="wide"></td><td class="num nw">{money(x.amount)}</td><td class="wide"></td></tr>
			</tbody>
		</table>
	</div>
{/snippet}

<Modal bind:open title={current ? current.number : t('lot.new_landed')} wide>
	{#if current}
		<div class="stack loose">
			<div class="row between">
				<span class="strong">{t(`lot.ch.${current.charge}`)} · {money(current.amount)}</span>
				<span class="badge {current.status === 'posted' ? 'ok' : 'danger'}">{t(`lot.st.${current.status}`)}</span>
			</div>
			<dl class="facts small">
				<dt>{t('items.date')}</dt><dd>{date(current.date)}</dd>
				<dt>{t('lot.method')}</dt><dd>{t(`lot.by.${current.method}`)}</dd>
				<dt>{t('lot.bill')}</dt><dd><a href="/c/{cid}/expenses?open={current.expense_id}">{t('lot.open_bill')}</a></dd>
				{#if current.created_by}<dt>{t('stk.created_by')}</dt><dd>{current.created_by}</dd>{/if}
				{#if current.notes}<dt>{t('stk.notes')}</dt><dd>{current.notes}</dd>{/if}
			</dl>
			{@render allocation(current)}
			{#if canWrite() && current.status === 'posted'}
				<div class="row end"><button type="button" class="btn ghost" disabled={busy} onclick={cancel}>{t('stk.cancel')}</button></div>
			{/if}
		</div>
	{:else}
		<div class="stack loose">
			<Stepper {steps} current={step} onpick={go} />
			<p class="small muted">{t('lot.landed_note')}</p>

			{#if step === 1}
				{#if expenses.length}
					<Picker id="lc-expense" label={t('lot.bill')} value={f.expense_id} options={expenseOpts} placeholder={t('lot.choose_bill')} onchange={pickExpense} error={errs.expense_id} />
					{#if expense}
						<div class="grid c2">
							<Field id="lc-amount" label={t('lot.amount')} bind:value={f.amount} inputmode="decimal" dir="ltr" hint={t(expense.credit_note ? 'lot.credit_hint' : 'lot.amount_hint', { cost: money(size(expense.cost)), allocated: money(size(expense.allocated)) })} error={errs.amount} />
						</div>
					{/if}
				{:else}
					<div class="alert info small">{t('lot.no_bills')}</div>
				{/if}
			{:else if step === 2}
				<Picker id="lc-charge" label={t('lot.charge')} bind:value={f.charge} options={chargeOpts} error={errs.charge} />
				<Picker id="lc-method" label={t('lot.method')} bind:value={f.method} options={methodOpts} error={errs.method} />
				<div class="grid c2">
					<Field id="lc-date" label={t('items.date')} type="date" bind:value={f.date} optional hint={t('lot.date_hint')} error={errs.date} />
					<Field id="lc-notes" label={t('stk.notes')} bind:value={f.notes} optional maxlength={1000} error={errs.notes} />
				</div>
			{:else if step === 3}
				<form class="row search" onsubmit={find}>
					<input class="grow" bind:value={q} placeholder={t('lot.receipts_ph')} aria-label={t('lot.receipts_ph')} autocomplete="off" />
					<button type="submit" class="btn"><Icon name="search" size={16} />{t('common.search')}</button>
				</form>
				{#if errs.movement_ids}<span class="err" role="alert">{t('lot.pick_receipts')}</span>{/if}
				<div class="pick-list stack tight" role="group" aria-label={t('lot.step_receipts')}>
					{#each receipts as r (r.movement_id)}
						<label class="check pick">
							<input type="checkbox" bind:group={f.movement_ids} value={r.movement_id} />
							<span class="grow stack tiny">
								<span>{r.name}{#if r.sku}{' '}<span class="muted mono small">{r.sku}</span>{/if}</span>
								<span class="small muted">{[date(r.date), `${num(r.quantity)} × ${money(r.unit_cost)}`, r.reference, locations.length > 1 ? where(r.location_id) : ''].filter(Boolean).join(' · ')}</span>
							</span>
							<span class="num small">{money(r.value)}</span>
						</label>
					{:else}
						<p class="muted small">{t('lot.no_receipts')}</p>
					{/each}
				</div>
				<p class="small strong">{t('lot.picked', { n: picked.length, amount: money(pickedValue) })}</p>
			{:else}
				{#if busy && !preview}
					<div class="skeleton" style="height: 120px"></div>
				{:else if preview}
					<p class="small">{t('lot.preview_sub', { amount: money(preview.amount), method: t(`lot.by.${preview.method}`) })}</p>
					{@render allocation(preview)}
				{:else if Object.keys(errs).length}
					<div class="alert danger" role="alert">{Object.entries(errs).map(([k, v]) => `${k}: ${tc('v', v)}`).join(' · ')}</div>
				{/if}
			{/if}

			<div class="row between">
				{#if step > 1}<button type="button" class="btn" onclick={() => (step -= 1)}>{t('common.back')}</button>{:else}<span></span>{/if}
				{#if step < 4}
					<button type="button" class="btn primary" disabled={step === 1 && !expenses.length} onclick={() => go(step + 1)}>{step === 3 ? t('lot.preview') : t('common.next')}</button>
				{:else}
					<button type="button" class="btn primary" disabled={busy || !preview} onclick={save}><Icon name="check" size={16} />{t('lot.post')}</button>
				{/if}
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
	.search {
		flex-wrap: nowrap;
	}
	.nw {
		white-space: nowrap;
	}
	/* Phones: what each receipt gets; the cost columns need the width. */
	@media (max-width: 639px) {
		.wide {
			display: none;
		}
	}
	.pick-list {
		max-height: 320px;
		overflow: auto;
		padding: var(--s1);
		border-radius: var(--radius);
		background: var(--surface-2);
	}
	.pick {
		flex: none; /* a scrolling column: rows keep their height */
		align-items: center;
		gap: var(--s1);
		padding: 6px 4px;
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
