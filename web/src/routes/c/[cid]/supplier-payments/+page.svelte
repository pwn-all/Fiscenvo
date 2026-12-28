<script lang="ts">
	// Supplier payments (docs/SUPPLIERS.md "Paying suppliers"): batches of approved bills paid by a bank file, a
	// step-by-step new batch (account and date, bills, review) and the payment rules (second approval, CSV layout).
	// A utility bill batch is paid through the bank connection after the biller says what is due (docs/BANK-PAYMENTS.md).
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { goto } from '$app/navigation';
	import { ApiError, get, post, put } from '#lib/api.ts';
	import { latest } from '#lib/latest.ts';
	import { app, canWrite, errorText, fieldErrors, isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { dateIsRight } from '#lib/datecheck.ts';
	import { uaeToday } from '#lib/dates.ts';
	import { addDays, date, money } from '#lib/format.ts';
	import { sumAmounts } from '#lib/calc.ts';
	import type { BankOverview } from '#lib/bank.ts';
	import { CSV_FIELDS, bankTone, payeeOf, tone, type AmountDue, type BankOptions, type Batch, type Bill, type CsvColumn, type PaymentSettings, type Supplier } from '#lib/suppliers.ts';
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
	let form = $state({ account_id: '', execution_date: uaeToday(), due_by: uaeToday(), note: '', method: 'transfer' });
	let bills = $state<Bill[] | null>(null);
	let profiles = $state<Supplier[]>([]);
	let accountReady = $state(true);
	// A bill a batch can take: with the supplier's bank details for a transfer file, its profile for a cheque; a utility
	// bill only needs to be owed.
	const usable = (b: Bill) =>
		form.method === 'biller' ? b.state === 'unpaid' && Number(b.amount) > 0 : form.method === 'cheque' ? !!b.cheque_ready : b.ready;
	// What the account's bank connection offers (docs/BANK-PAYMENTS.md): utility bills when the owner allows it.
	let options = $state<BankOptions | null>(null);
	let biller = $state({ biller: '', consumer_number: '', bill_type: '', auth_code: '' });
	let due = $state<AmountDue | null>(null);
	let checking = $state(false);
	const billers = $derived(options?.enabled ? (options.bill_payments?.billers ?? []) : []);
	const chosenBiller = $derived(billers.find((b) => b.id === biller.biller));

	const lastOptions = latest();
	async function loadOptions() {
		options = null;
		try {
			options = await lastOptions(form.account_id ? get<BankOptions>(`${base}/bank?account_id=${form.account_id}`) : Promise.resolve(null));
		} catch {
			options = null; // no bridge, or not reachable: the other methods stay
		}
		if (form.account_id && form.method === 'biller' && !billers.length) form.method = 'transfer';
	}

	async function checkDue() {
		checking = true;
		errors = {};
		due = null;
		try {
			due = await post<AmountDue>(`${base}/bill-inquiry`, { account_id: form.account_id, ...billerBody() });
		} catch (e) {
			errors = fieldErrors(e);
			if (!Object.keys(errors).length) toastError(e);
		} finally {
			checking = false;
		}
	}

	function billerBody() {
		return {
			biller: biller.biller,
			consumer_number: biller.consumer_number.trim(),
			bill_type: chosenBiller?.needs_type ? biller.bill_type.trim() || undefined : undefined,
			auth_code: chosenBiller?.needs_auth_code ? biller.auth_code.trim() || undefined : undefined
		};
	}
	let picked = $state<string[]>([]);
	let errors = $state<Record<string, string>>({});
	let busy = $state(false);

	function start() {
		const today = uaeToday();
		form = { account_id: accounts[0]?.id ?? '', execution_date: today, due_by: addDays(today, 14), note: '', method: 'transfer' };
		step = 1;
		bills = null;
		picked = [];
		errors = {};
		biller = { biller: '', consumer_number: '', bill_type: '', auth_code: '' };
		due = null;
		open = true;
		loadOptions();
	}

	let billsError = $state('');
	/** The bills the account can pay: `true` when read. */
	async function loadBills() {
		bills = null;
		billsError = '';
		try {
			// An emptied due-by date lists every bill: left out, not sent blank.
			const q = new URLSearchParams({ account_id: form.account_id, ...(form.due_by ? { due_by: form.due_by } : {}) });
			const [r, list] = await Promise.all([get<{ account: { ready: boolean }; bills: Bill[] }>(`${base}/bills?${q}`), get<Supplier[]>(`/api/companies/${cid}/suppliers`)]);
			profiles = list.filter((s) => s.id);
			bills = r.bills;
			accountReady = r.account.ready;
			picked = picked.filter((id) => r.bills.some((b) => b.id === id && usable(b)));
			return true;
		} catch (e) {
			billsError = errorText(e);
			toastError(e);
			return false;
		}
	}

	const account = $derived(accounts.find((a) => a.id === form.account_id));
	const selected = $derived((bills ?? []).filter((b) => picked.includes(b.id)));
	const total = $derived(sumAmounts(selected.map((b) => b.amount)));
	const threshold = $derived(settings?.approval_threshold_aed ?? null);
	// The batch as the server would make it now (`?preview=true`): its credit notes set off, and whether another member
	// approves it, from the same amounts and rates as when it is made. It is the review of the exact request it answered
	// (`key`): one for another selection, account, method or date is no review (`reviewed`).
	type Preview = { status: string; currency: string; total: string; credits: string };
	let preview = $state<(Preview & { key: string }) | null>(null);
	const billerReady = $derived(form.method !== 'biller' || (!!chosenBiller && !!biller.consumer_number.trim()));
	// Bills picked, and an account with an IBAN for a bank file: the same for the Review step, Next and creating.
	const reviewable = $derived(selected.length > 0 && (accountReady || form.method !== 'transfer'));
	const steps = $derived([
		{ label: t('spay.step_account'), done: step > 1 },
		{ label: t('spay.step_bills'), done: step > 2, disabled: !form.account_id || !billerReady },
		{ label: t('spay.step_review'), disabled: !reviewable }
	]);

	async function go(n: number) {
		// Moves on only once the step's data is read: a failed read stays where it was, with the error.
		if (n === 2 && (!bills || step === 1) && !(await loadBills())) return;
		if (n === 3 && !(await check())) return;
		step = n;
	}

	/** The batch asked for, its note aside (it changes no figure, and is typed on the review). */
	function body() {
		return {
			account_id: form.account_id,
			execution_date: form.execution_date,
			// What the review totals: a bill picked from a list since reloaded without it is not sent.
			expense_ids: selected.map((b) => b.id),
			method: form.method,
			biller: form.method === 'biller' ? { ...billerBody(), name: chosenBiller?.name, amount_due: due?.amount_due } : undefined
		};
	}
	const key = $derived(JSON.stringify(body()));
	const reviewed = $derived(preview?.key === key ? preview : null);

	/** A refused batch's errors where they are typed: the account and date on step 1, the bills on step 2. */
	function refused(e: unknown) {
		errors = fieldErrors(e);
		if (errors.execution_date || errors.account_id || errors.method || Object.keys(errors).some((k) => k.startsWith('biller.'))) step = 1;
		if (!Object.keys(errors).length) toastError(e);
	}

	/** Works the batch out for the review: `true` only with the server's answer for the request as it still is. */
	async function check() {
		const asked = key;
		busy = true;
		errors = {};
		preview = null;
		try {
			const p = await post<Preview>(`${base}?preview=true`, body());
			if (asked !== key) return false; // the selection changed meanwhile: that answer reviews nothing
			preview = { ...p, key: asked };
			return true;
		} catch (e) {
			if (asked === key) refused(e);
			return false;
		} finally {
			busy = false;
		}
	}

	function toggle(id: string) {
		picked = picked.includes(id) ? picked.filter((x) => x !== id) : [...picked, id];
	}

	/** Makes the batch reviewed, only while it still works out to the total shown (`409 batch_changed`: reviewed again). */
	async function create() {
		if (!reviewed) return;
		if (!(await dateIsRight(form.execution_date))) return;
		busy = true;
		errors = {};
		try {
			const b = await post<Batch>(base, { ...body(), note: form.note.trim() || undefined, total: reviewed.total });
			toast(t('spay.created', { number: b.number }));
			open = false;
			await goto(`/c/${cid}/supplier-payments/${b.id}`);
		} catch (e) {
			refused(e);
			if (e instanceof ApiError && e.error === 'batch_changed') {
				busy = false;
				if (!(await check())) step = 2;
			}
		} finally {
			busy = false;
		}
	}

	// --- Payment rules -------------------------------------------------------------------------------------
	let rulesOpen = $state(false);
	let rules = $state({ threshold: '', delimiter: ',', header: true, columns: [] as CsvColumn[], bank_payments: false, bank_purpose: '' });
	let rulesErrors = $state<Record<string, string>>({});
	const owner = $derived(app.company?.role === 'owner');

	function editRules() {
		if (!settings) return;
		rules = {
			threshold: settings.approval_threshold_aed ?? '',
			delimiter: settings.csv.delimiter,
			header: settings.csv.header,
			columns: settings.csv.columns.map((c) => ({ ...c })),
			bank_payments: settings.bank_payments,
			bank_purpose: settings.bank_purpose ?? ''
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
				csv: { delimiter: rules.delimiter, header: rules.header, columns: rules.columns.map((c) => ({ ...c, value: c.field === 'fixed' ? c.value : null })) },
				bank_payments: rules.bank_payments,
				bank_purpose: rules.bank_purpose.trim() || null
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
								<td>
									<a href={href(b)} class="strong mono">{b.number}</a> <span class="small muted">{t('spay.bills_n', { n: b.bills })}</span>
									{#if b.bank}<span class="badge {b.bank.sandbox ? 'info' : ''}">{t('bpay.via_bank')}{b.bank.sandbox ? ` · ${t('bpay.sandbox')}` : ''}</span>{/if}
								</td>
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

<!-- What the server refused of the bills picked: on the bills step (a refused review) and on the review (a refused batch). -->
{#snippet billErrors()}
	{#if errors.expense_ids}<p class="small error-text">{tc('v', errors.expense_ids)}</p>{/if}
	{#each Object.entries(errors).filter(([k]) => k.startsWith('expense_ids.')) as [k, v] (k)}
		<p class="small error-text">{selected[Number(k.split('.')[1])]?.supplier_name}: {tc('v', v)}</p>
	{/each}
{/snippet}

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
					onchange={() => ((bills = null), (picked = []), loadOptions())}
				/>
				<Picker
					id="pb-method"
					label={t('chq.batch_method')}
					bind:value={form.method}
					options={[
						{ value: 'transfer', label: t('chq.batch_transfer'), hint: t('chq.batch_transfer_hint') },
						{ value: 'cheque', label: t('chq.batch_cheque'), hint: t('chq.batch_cheque_hint') },
						...(billers.length ? [{ value: 'biller', label: t('bpay.method_biller'), hint: t('bpay.method_biller_hint') }] : [])
					]}
					error={errors.method}
					onchange={() => ((picked = []), (bills = null))}
				/>
				{#if form.method === 'biller'}
					<!-- A utility bill: who is paid, and what the biller says is due (docs/BANK-PAYMENTS.md). -->
					<Picker
						id="pb-biller"
						label={t('bpay.biller')}
						bind:value={biller.biller}
						options={billers.map((b) => ({ value: b.id, label: b.name }))}
						error={errors['biller.biller']}
						onchange={() => (due = null)}
					/>
					<div class="grid c2">
						<Field id="pb-consumer" label={t('bpay.consumer')} bind:value={biller.consumer_number} dir="ltr" maxlength={40} error={errors['biller.consumer_number']} oninput={() => (due = null)} />
						{#if chosenBiller?.needs_type}<Field id="pb-type" label={t('bpay.bill_type')} bind:value={biller.bill_type} maxlength={40} error={errors['biller.bill_type']} />{/if}
						{#if chosenBiller?.needs_auth_code}
							<Field id="pb-pin" field="biller.auth_code" label={t('bpay.auth_code')} type="password" autocomplete="off" bind:value={biller.auth_code} maxlength={40} hint={t('bpay.auth_code_hint')} error={errors['biller.auth_code']} />
						{/if}
					</div>
					<div class="row wrap">
						<button class="btn" onclick={checkDue} disabled={checking || !billerReady}>{checking ? t('common.loading') : t('bpay.check_due')}</button>
						{#if due}
							<span class="small" aria-live="polite">
								{#if Number(due.amount_due) > 0}
									{t('bpay.due')}: <strong class="num">{money(due.amount_due, due.currency)}</strong>{#if due.bill_reference}{' · '}{t('bpay.due_ref', { ref: due.bill_reference })}{/if}{#if due.customer_name}{' · '}{due.customer_name}{/if}
								{:else}
									{t('bpay.nothing_due')}
								{/if}
							</span>
						{/if}
					</div>
				{/if}
				<div class="grid c2">
					<Field id="pb-date" label={t('spay.execution')} type="date" bind:value={form.execution_date} min={uaeToday()} hint={t('spay.execution_hint')} error={errors.execution_date} />
					<Field id="pb-due" label={t('spay.due_by')} type="date" bind:value={form.due_by} onblur={() => (bills = null)} />
				</div>
				<div class="row end"><button class="btn primary" onclick={() => go(2)} disabled={!form.account_id || !billerReady}>{t('common.next')}</button></div>
			{/if}
		{:else if step === 2}
			{#if billsError}
				<div class="alert danger" role="alert">{billsError}</div>
				<div class="row between">
					<button class="btn" onclick={() => go(1)}>{t('common.back')}</button>
					<button class="btn primary" onclick={loadBills}>{t('common.retry')}</button>
				</div>
			{:else if !bills}
				<div class="skeleton" style="height: 160px"></div>
			{:else}
				{#if !accountReady && form.method === 'transfer'}<div class="alert danger" role="alert">{t('spay.no_iban_account')}</div>{/if}
				{#if !bills.length}
					<p class="muted">{t('spay.no_bills')}</p>
				{:else}
					<div class="row between">
						<button class="btn sm ghost" onclick={() => (picked = bills!.filter(usable).map((b) => b.id))}>{t('spay.select_all')}</button>
						<span class="small strong num">{t('spay.selected', { n: selected.length, amount: money(total, account?.currency ?? 'AED') })}</span>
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
											<span class="small">
												<span class="badge {tone(b.state)}">{t('spay.in_batch', { number: b.batch.number })}</span>
												{#if b.batch.bank}<span class="badge {bankTone(b.batch.bank)}">{tc('bpay.st', b.batch.bank)}</span>{/if}
											</span>
										{:else if b.state === 'on_hold'}
											<!-- Held by its purchase order's matching until an admin releases it (docs/PURCHASING.md). -->
											<span class="small"><span class="badge {tone(b.state)}">{tc('spay.st', b.state)}</span> <a href="/c/{cid}/approvals?tab=documents">{t('wf.review')}</a></span>
										{:else if !b.iban && form.method === 'transfer'}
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
				{@render billErrors()}
				<div class="row between">
					<button class="btn" onclick={() => go(1)}>{t('common.back')}</button>
					<button class="btn primary" onclick={() => go(3)} disabled={!reviewable || busy}>{t('common.next')}</button>
				</div>
			{/if}
		{:else}
			<!-- Only the server's figures for this very request (`reviewed`): Review opens with them, Create needs them. -->
			<dl class="facts">
				<dt>{t('spay.account')}</dt><dd>{account?.name}</dd>
				<dt>{t('spay.date')}</dt><dd>{date(form.execution_date)}</dd>
				{#if reviewed && Number(reviewed.credits)}
					<dt>{t('spay.bills_total')}</dt><dd class="num">{money(sumAmounts([reviewed.total, reviewed.credits]), reviewed.currency)} · {t('spay.bills_n', { n: selected.length })}</dd>
					<dt>{t('spay.credits_off')}</dt><dd class="num"><span dir="ltr">− {money(reviewed.credits, reviewed.currency)}</span></dd>
					<dt>{t('spay.total')}</dt><dd class="num strong">{money(reviewed.total, reviewed.currency)}</dd>
				{:else if reviewed}
					<dt>{t('spay.total')}</dt><dd class="num strong">{money(reviewed.total, reviewed.currency)} · {t('spay.bills_n', { n: selected.length })}</dd>
				{:else}
					<dt>{t('spay.total')}</dt><dd><span class="skeleton" style="display: inline-block; inline-size: 8rem; block-size: 1em"></span></dd>
				{/if}
				{#if form.method === 'biller' && chosenBiller}
					<dt>{t('bpay.biller')}</dt><dd>{chosenBiller.name} · <span class="mono" dir="ltr">{biller.consumer_number}</span></dd>
					{#if due}<dt>{t('bpay.due')}</dt><dd class="num">{money(due.amount_due, due.currency)}</dd>{/if}
				{/if}
			</dl>
			{#if form.method === 'biller' && due && reviewed && Number(due.amount_due) !== Number(reviewed.total)}
				<div class="alert" role="status">{t('bpay.due_differs', { total: money(reviewed.total, reviewed.currency), due: money(due.amount_due, due.currency) })}</div>
			{/if}
			<Field id="pb-note" label={t('mail.message')} bind:value={form.note} optional maxlength={500} error={errors.note} />
			{#if form.method !== 'biller'}<p class="small muted">{t('spay.credits_hint')}</p>{/if}
			{#if reviewed?.status === 'pending' && threshold}<div class="alert" role="status">{t('spay.needs_approval', { amount: money(threshold, 'AED') })}</div>{/if}
			{@render billErrors()}
			<div class="row between">
				<button class="btn" onclick={() => go(2)}>{t('common.back')}</button>
				<button class="btn primary" onclick={create} disabled={busy || !reviewed}>{busy ? t('common.loading') : t('spay.create')}</button>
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
		<h3>{t('bpay.rules_title')}</h3>
		<label class="check"><input type="checkbox" bind:checked={rules.bank_payments} disabled={!owner} /><span>{t('bpay.allow')}</span></label>
		<p class="small muted">{t('bpay.allow_hint')}</p>
		<Field id="pr-purpose" label={t('bpay.purpose')} bind:value={rules.bank_purpose} optional maxlength={3} dir="ltr" hint={t('bpay.purpose_hint')} error={rulesErrors.bank_purpose} />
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
					<Field id="pr-h-{i}" field={`csv.columns.${i}.header`} label={t('spay.col_header')} bind:value={c.header} error={rulesErrors[`csv.columns.${i}.header`]} />
					<Picker id="pr-f-{i}" field={`csv.columns.${i}.field`} label={t('spay.col_field')} bind:value={c.field} options={fieldOptions} error={rulesErrors[`csv.columns.${i}.field`]} />
					{#if c.field === 'fixed'}
						<Field id="pr-v-{i}" field={`csv.columns.${i}.value`} label={t('spay.col_value')} bind:value={c.value} error={rulesErrors[`csv.columns.${i}.value`]} />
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
