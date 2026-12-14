<script lang="ts">
	// Supplier payments (docs/SUPPLIERS.md "Paying suppliers"): batches of approved bills paid by a bank file, a
	// step-by-step new batch (account and date, bills, review) and the payment rules (second approval, CSV layout).
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { goto } from '$app/navigation';
	import { get, post, put } from '#lib/api.ts';
	import { app, canWrite, errorText, fieldErrors, isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money, today } from '#lib/format.ts';
	import { sumAmounts } from '#lib/calc.ts';
	import type { BankOverview } from '#lib/bank.ts';
	import { CSV_FIELDS, payeeOf, tone, type Batch, type Bill, type CsvColumn, type PaymentSettings, type Supplier } from '#lib/suppliers.ts';
	import Field from '#lib/components/Field.svelte';
	import Picker from '#lib/components/Picker.svelte';
	import Stepper from '#lib/components/Stepper.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import History from '#lib/components/History.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import PayeePicker from '#lib/components/PayeePicker.svelte';

	const cid = $derived(page.params.cid!);
	const base = $derived(`/api/companies/${cid}/payment-batches`);
	let batches = $state<Batch[] | null>(null);
	let settings = $state<PaymentSettings | null>(null);
	let accounts = $state<BankOverview['accounts']>([]);
	let error = $state('');

	async function load() {
		try {
			const [r, bank] = await Promise.all([
				get<{ batches: Batch[]; settings: PaymentSettings }>(base),
				get<BankOverview>(`/api/companies/${cid}/bank/accounts`)
			]);
			batches = r.batches;
			settings = r.settings;
			accounts = bank.accounts.filter((a) => a.kind !== 'card' && !a.archived);
		} catch (e) {
			error = errorText(e);
		}
	}

	$effect(() => {
		base;
		untrack(load);
	});

	// --- New batch -----------------------------------------------------------------------------------------
	let open = $state(false);
	let step = $state(1);
	let form = $state({ account_id: '', execution_date: today(), due_by: today(), note: '', method: 'transfer' });
	let bills = $state<Bill[] | null>(null);
	let profiles = $state<Supplier[]>([]);
	let accountReady = $state(true);
	// A bill a batch can take: with the supplier's bank details for a transfer file, its profile for a cheque.
	const usable = (b: Bill) => (form.method === 'cheque' ? !!b.cheque_ready : b.ready);
	let picked = $state<string[]>([]);
	let errors = $state<Record<string, string>>({});
	let busy = $state(false);

	function start() {
		form = { account_id: accounts[0]?.id ?? '', execution_date: today(), due_by: plusDays(14), note: '', method: 'transfer' };
		step = 1;
		bills = null;
		picked = [];
		errors = {};
		open = true;
	}

	function plusDays(n: number) {
		const d = new Date(`${today()}T00:00:00Z`);
		d.setUTCDate(d.getUTCDate() + n);
		return d.toISOString().slice(0, 10);
	}

	async function loadBills() {
		bills = null;
		try {
			const [r, list] = await Promise.all([
				get<{ account: { ready: boolean }; bills: Bill[] }>(`${base}/bills?account_id=${form.account_id}&due_by=${form.due_by}`),
				get<Supplier[]>(`/api/companies/${cid}/suppliers`)
			]);
			profiles = list.filter((s) => s.id);
			bills = r.bills;
			accountReady = r.account.ready;
			picked = picked.filter((id) => r.bills.some((b) => b.id === id && b.ready));
		} catch (e) {
			toastError(e);
		}
	}

	const account = $derived(accounts.find((a) => a.id === form.account_id));
	const selected = $derived((bills ?? []).filter((b) => picked.includes(b.id)));
	const total = $derived(sumAmounts(selected.map((b) => b.amount)));
	const threshold = $derived(settings?.approval_threshold_aed ?? null);
	const needsApproval = $derived(!!threshold && account?.currency === 'AED' && Number(total) > Number(threshold));
	const steps = $derived([
		{ label: t('spay.step_account'), done: step > 1 },
		{ label: t('spay.step_bills'), done: step > 2, disabled: !form.account_id },
		{ label: t('spay.step_review'), disabled: !picked.length }
	]);

	async function go(n: number) {
		if (n === 2 && (!bills || step === 1)) await loadBills();
		step = n;
	}

	function toggle(id: string) {
		picked = picked.includes(id) ? picked.filter((x) => x !== id) : [...picked, id];
	}

	async function create() {
		busy = true;
		errors = {};
		try {
			const b = await post<Batch>(base, { account_id: form.account_id, execution_date: form.execution_date, expense_ids: picked, note: form.note.trim() || undefined, method: form.method });
			toast(t('spay.created', { number: b.number }));
			open = false;
			await goto(`/c/${cid}/supplier-payments/${b.id}`);
		} catch (e) {
			errors = fieldErrors(e);
			if (errors.execution_date || errors.account_id) step = 1;
			if (!Object.keys(errors).length) toastError(e);
		} finally {
			busy = false;
		}
	}

	// --- Payment rules -------------------------------------------------------------------------------------
	let rulesOpen = $state(false);
	let rules = $state({ threshold: '', delimiter: ',', header: true, columns: [] as CsvColumn[] });
	let rulesErrors = $state<Record<string, string>>({});
	const owner = $derived(app.company?.role === 'owner');

	function editRules() {
		if (!settings) return;
		rules = {
			threshold: settings.approval_threshold_aed ?? '',
			delimiter: settings.csv.delimiter,
			header: settings.csv.header,
			columns: settings.csv.columns.map((c) => ({ ...c }))
		};
		rulesErrors = {};
		rulesOpen = true;
	}

	async function saveRules(e: SubmitEvent) {
		e.preventDefault();
		busy = true;
		rulesErrors = {};
		try {
			settings = await put<PaymentSettings>(`${base}/settings`, {
				approval_threshold_aed: rules.threshold.trim() || null,
				csv: { delimiter: rules.delimiter, header: rules.header, columns: rules.columns.map((c) => ({ ...c, value: c.field === 'fixed' ? c.value : null })) }
			});
			toast(t('spay.settings_saved'));
			rulesOpen = false;
		} catch (err) {
			rulesErrors = fieldErrors(err);
			if (!Object.keys(rulesErrors).length) toastError(err);
		} finally {
			busy = false;
		}
	}

	const delimiters = $derived([
		{ value: ',', label: t('spay.delim.comma') },
		{ value: ';', label: t('spay.delim.semicolon') },
		{ value: '\t', label: t('spay.delim.tab') },
		{ value: '|', label: t('spay.delim.pipe') }
	]);
	const fieldOptions = $derived(CSV_FIELDS.map((f) => ({ value: f, label: tc('spay.f', f) })));
	const href = (b: Batch) => `/c/${cid}/supplier-payments/${b.id}`;
</script>

<svelte:head><title>{t('spay.title')} · {t('app.name')}</title></svelte:head>

{#snippet badge(s: Batch['status'])}<span class="badge {tone(s)}">{tc('spay.st', s)}</span>{/snippet}

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('spay.title')}</h1>
			<p class="muted small">{t('spay.intro')}</p>
		</div>
		<div class="row">
			{#if isAdmin()}<button class="btn" onclick={editRules} disabled={!settings}><Icon name="sliders" size={18} />{t('spay.settings')}</button>{/if}
			{#if canWrite()}<button class="btn primary" onclick={start} disabled={!batches}><Icon name="plus" size={18} />{t('spay.new')}</button>{/if}
		</div>
	</div>

	{#if settings?.approval_threshold_aed}
		<p class="small muted">{t('spay.rule_line', { amount: money(settings.approval_threshold_aed, 'AED') })}</p>
	{/if}

	<section class="card flush" aria-live="polite">
		{#if error}
			<div class="alert danger" role="alert">{error}</div>
		{:else if !batches}
			<div class="stack" style="padding: 16px">{#each [1, 2, 3] as i (i)}<div class="skeleton" style="height: 40px"></div>{/each}</div>
		{:else if batches.length}
			<div class="table-wrap wide">
				<table class="table">
					<thead>
						<tr>
							<th>{t('spay.number')}</th>
							<th>{t('spay.account')}</th>
							<th>{t('spay.date')}</th>
							<th class="num">{t('spay.total')}</th>
							<th>{t('spay.status')}</th>
						</tr>
					</thead>
					<tbody>
						{#each batches as b (b.id)}
							<tr class="link" onclick={() => goto(href(b))}>
								<td><a href={href(b)} class="strong mono">{b.number}</a> <span class="small muted">{t('spay.bills_n', { n: b.bills })}</span></td>
								<td>{b.account_name ?? '—'}</td>
								<td>{date(b.execution_date)}</td>
								<td class="num">{money(b.total, b.currency)}</td>
								<td>{@render badge(b.status)}</td>
							</tr>
						{/each}
					</tbody>
				</table>
			</div>
			<ul class="list narrow">
				{#each batches as b (b.id)}
					<li>
						<a class="list-item" href={href(b)}>
							<div class="grow stack tight">
								<div class="row between"><span class="strong mono">{b.number}</span><span class="num strong">{money(b.total, b.currency)}</span></div>
								<div class="row between small muted"><span>{date(b.execution_date)} · {t('spay.bills_n', { n: b.bills })}</span>{@render badge(b.status)}</div>
							</div>
							<Icon name="chevron" size={18} />
						</a>
					</li>
				{/each}
			</ul>
		{:else}
			<div class="empty">
				<h3>{t('spay.empty')}</h3>
				<p>{t('spay.empty_sub')}</p>
				{#if canWrite()}<button class="btn primary" style="margin-top: 16px" onclick={start}><Icon name="plus" size={18} />{t('spay.new')}</button>{/if}
			</div>
		{/if}
	</section>
</div>

<Modal bind:open title={t('spay.new')}>
	<div class="stack">
		<Stepper {steps} current={step} onpick={go} />
		{#if step === 1}
			{#if !accounts.length}
				<div class="alert" role="status">{t('spay.no_accounts')} <a href="/c/{cid}/bank">{t('nav.bank')}</a></div>
			{:else}
				<Picker
					id="pb-account"
					label={t('spay.account')}
					bind:value={form.account_id}
					options={accounts.map((a) => ({ value: a.id, label: a.name, hint: [a.currency, a.iban ? `•••• ${a.iban.slice(-4)}` : t('bank.iban')].join(' · '), tone: a.iban ? undefined : 'warn' }))}
					error={errors.account_id}
					onchange={() => ((bills = null), (picked = []))}
				/>
				<Picker
					id="pb-method"
					label={t('chq.batch_method')}
					bind:value={form.method}
					options={[
						{ value: 'transfer', label: t('chq.batch_transfer'), hint: t('chq.batch_transfer_hint') },
						{ value: 'cheque', label: t('chq.batch_cheque'), hint: t('chq.batch_cheque_hint') }
					]}
					onchange={() => (picked = [])}
				/>
				<div class="grid c2">
					<Field id="pb-date" label={t('spay.execution')} type="date" bind:value={form.execution_date} hint={t('spay.execution_hint')} error={errors.execution_date} />
					<Field id="pb-due" label={t('spay.due_by')} type="date" bind:value={form.due_by} onblur={() => (bills = null)} />
				</div>
				<div class="row end"><button class="btn primary" onclick={() => go(2)} disabled={!form.account_id}>{t('common.next')}</button></div>
			{/if}
		{:else if step === 2}
			{#if !bills}
				<div class="skeleton" style="height: 160px"></div>
			{:else}
				{#if !accountReady && form.method !== 'cheque'}<div class="alert danger" role="alert">{t('spay.no_iban_account')}</div>{/if}
				{#if !bills.length}
					<p class="muted">{t('spay.no_bills')}</p>
				{:else}
					<div class="row between">
						<button class="btn sm ghost" onclick={() => (picked = bills!.filter(usable).map((b) => b.id))}>{t('spay.select_all')}</button>
						<span class="small strong num">{t('spay.selected', { n: picked.length, amount: money(total, account?.currency ?? 'AED') })}</span>
					</div>
					<ul class="list bills">
						{#each bills as b (b.id)}
							{@const payee = payeeOf(profiles, b)}
							{@const choose = !b.batch && !b.iban && !payee.linked && (payee.fits.length > 0 || payee.dangling)}
							<li>
								<label class="list-item pick" class:off={!usable(b)}>
									<input type="checkbox" checked={picked.includes(b.id)} disabled={!usable(b)} onchange={() => toggle(b.id)} />
									<span class="grow stack tight">
										<span class="strong">{b.supplier_name}</span>
										<span class="small muted">
											{b.number ?? '—'} · {date(b.date)}{#if b.due_date}{' · '}{t('sup.due', { date: date(b.due_date) })}{/if}{#if b.overdue}{' '}<span class="badge danger">{t('pay.overdue')}</span>{/if}
										</span>
										{#if b.batch}
											<span class="small"><span class="badge {tone(b.state)}">{t('spay.in_batch', { number: b.batch.number })}</span></span>
										{:else if b.state === 'on_hold'}
											<!-- Held by its purchase order's matching until an admin releases it (docs/PURCHASING.md). -->
											<span class="small"><span class="badge {tone(b.state)}">{tc('spay.st', b.state)}</span> <a href="/c/{cid}/approvals?tab=documents">{t('wf.review')}</a></span>
										{:else if !b.iban && form.method !== 'cheque'}
											<span class="small">
												<span class="badge warn">{t('spay.bill_no_iban')}</span>
												{#if payee.linked}<a href="/c/{cid}/suppliers/{b.supplier_id}">{t('spay.add_bank')}</a>{:else if !choose || (isAdmin() && !payee.fits.length)}<a href="/c/{cid}/suppliers">{t('spay.add_bank')}</a>{/if}
											</span>
											{#if choose}<span class="small muted">{t(isAdmin() ? 'spay.payee_admin' : 'spay.payee_ask_admin')}</span>{/if}
										{/if}
									</span>
									<span class="num strong">{money(b.amount, b.currency)}</span>
								</label>
								{#if choose && isAdmin() && payee.fits.length}
									<div class="payee-pick"><PayeePicker {cid} billId={b.id} fits={payee.fits} onsaved={loadBills} /></div>
								{/if}
							</li>
						{/each}
					</ul>
				{/if}
				{#if errors.expense_ids}<p class="small error-text">{tc('v', errors.expense_ids)}</p>{/if}
				<div class="row between">
					<button class="btn" onclick={() => go(1)}>{t('common.back')}</button>
					<button class="btn primary" onclick={() => go(3)} disabled={!picked.length || (!accountReady && form.method !== 'cheque')}>{t('common.next')}</button>
				</div>
			{/if}
		{:else}
			<dl class="facts">
				<dt>{t('spay.account')}</dt><dd>{account?.name}</dd>
				<dt>{t('spay.date')}</dt><dd>{date(form.execution_date)}</dd>
				<dt>{t('spay.total')}</dt><dd class="num strong">{money(total, account?.currency ?? 'AED')} · {t('spay.bills_n', { n: picked.length })}</dd>
			</dl>
			<Field id="pb-note" label={t('mail.message')} bind:value={form.note} optional />
			<p class="small muted">{t('spay.credits_hint')}</p>
			{#if needsApproval && threshold}<div class="alert" role="status">{t('spay.needs_approval', { amount: money(threshold, 'AED') })}</div>{/if}
			{#each Object.entries(errors).filter(([k]) => k.startsWith('expense_ids.')) as [k, v] (k)}
				<p class="small error-text">{selected[Number(k.split('.')[1])]?.supplier_name}: {tc('v', v)}</p>
			{/each}
			<div class="row between">
				<button class="btn" onclick={() => go(2)}>{t('common.back')}</button>
				<button class="btn primary" onclick={create} disabled={busy}>{busy ? t('common.loading') : t('spay.create')}</button>
			</div>
		{/if}
	</div>
</Modal>

<Modal bind:open={rulesOpen} title={t('spay.settings')}>
	<form class="stack" onsubmit={saveRules} novalidate>
		<Field
			id="pr-threshold"
			label={t('spay.threshold')}
			bind:value={rules.threshold}
			optional
			inputmode="decimal"
			dir="ltr"
			readonly={!owner}
			hint={t('spay.threshold_hint')}
			error={rulesErrors.approval_threshold_aed}
		/>
		<h3>{t('spay.csv_layout')}</h3>
		<p class="small muted">{t('spay.csv_intro')}</p>
		<div class="grid c2">
			<Picker id="pr-delim" label={t('spay.delimiter')} bind:value={rules.delimiter} options={delimiters} error={rulesErrors['csv.delimiter']} />
			<label class="check"><input type="checkbox" bind:checked={rules.header} /><span>{t('spay.header_row')}</span></label>
		</div>
		<ol class="stack tight cols">
			{#each rules.columns as c, i (i)}
				<li class="col">
					<span class="small muted n">{i + 1}</span>
					<Field id="pr-h-{i}" label={t('spay.col_header')} bind:value={c.header} error={rulesErrors[`csv.columns.${i}.header`]} />
					<Picker id="pr-f-{i}" label={t('spay.col_field')} bind:value={c.field} options={fieldOptions} error={rulesErrors[`csv.columns.${i}.field`]} />
					{#if c.field === 'fixed'}
						<Field id="pr-v-{i}" label={t('spay.col_value')} bind:value={c.value} error={rulesErrors[`csv.columns.${i}.value`]} />
					{/if}
					<button type="button" class="btn ghost icon sm" aria-label={t('spay.remove_column')} onclick={() => (rules.columns = rules.columns.filter((_, j) => j !== i))}><Icon name="x" size={16} /></button>
				</li>
			{/each}
		</ol>
		<button type="button" class="btn sm" onclick={() => (rules.columns = [...rules.columns, { header: '', field: 'creditor_name' }])} disabled={rules.columns.length >= 30}>
			<Icon name="plus" size={16} />{t('spay.add_column')}
		</button>
		<div class="row end">
			<button type="button" class="btn" onclick={() => (rulesOpen = false)}>{t('common.cancel')}</button>
			<button type="submit" class="btn primary" disabled={busy}>{t('common.save')}</button>
		</div>
	</form>
	<History {cid} kind="payment_batch_settings" id={cid} />
</Modal>

<style>
	.narrow {
		display: block;
	}
	.wide {
		display: none;
	}
	@media (min-width: 720px) {
		.narrow {
			display: none;
		}
		.wide {
			display: block;
		}
	}
	.bills {
		max-height: 50vh;
		overflow-y: auto;
		border: 1px solid var(--line);
		border-radius: var(--radius);
	}
	.pick {
		cursor: pointer;
		gap: var(--s1);
	}
	.pick.off {
		cursor: default;
		opacity: 0.75;
	}
	/* Under the bill's text: the list item's padding, the checkbox and the gap. */
	.payee-pick {
		padding-block: 0 14px;
		padding-inline: calc(var(--s2) + 24px) var(--s2);
	}
	@media (min-width: 640px) {
		.payee-pick {
			padding-inline: 52px 28px;
		}
	}
	.facts {
		display: grid;
		grid-template-columns: auto 1fr;
		gap: 6px var(--s2);
		margin: 0;
	}
	.facts dt {
		color: var(--muted);
	}
	.facts dd {
		margin: 0;
	}
	.cols {
		list-style: none;
		padding: 0;
		margin: 0;
	}
	.col {
		display: grid;
		grid-template-columns: auto 1fr 1fr auto;
		gap: var(--s1);
		align-items: end;
	}
	.col :global(.field) {
		margin: 0;
	}
	.n {
		padding-block-end: 12px;
	}
	@media (max-width: 639px) {
		.col {
			grid-template-columns: 1fr auto;
		}
		.n {
			display: none;
		}
	}
	.error-text {
		color: var(--danger);
	}
	.check {
		display: flex;
		gap: 8px;
		align-items: center;
	}
</style>
