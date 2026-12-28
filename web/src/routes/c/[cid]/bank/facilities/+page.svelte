<script lang="ts">
	// Bank facilities (docs/FACILITIES.md): credit lines and what uses them, loans with their schedules, letters of
	// credit settled by payment or a trust receipt, guarantees issued and received; the commitments report.
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { del, downloadBlob, get, getBlob, post, put } from '#lib/api.ts';
	import { changedMeanwhile } from '#lib/changed.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { canWrite, errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { dateIsRight } from '#lib/datecheck.ts';
	import { date, money, today } from '#lib/format.ts';
	import { decimalInput } from '#lib/calc.ts';
	import { parseSchedule } from '#lib/importers.ts';
	import { CURRENCIES, type Expense } from '#lib/types.ts';
	import { facilityEventCurrency, type BankOverview, type Facility, type FacilityKind } from '#lib/bank.ts';
	import Field from '#lib/components/Field.svelte';
	import Picker from '#lib/components/Picker.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import Amount from '#lib/components/Amount.svelte';
	import History from '#lib/components/History.svelte';
	import LinkedFiles from '#lib/components/LinkedFiles.svelte';

	const cid = $derived(page.params.cid!);
	const api = $derived(`/api/companies/${cid}/bank/facilities`);
	const KINDS: FacilityKind[] = ['loan', 'lc', 'guarantee', 'line'];
	let list = $state<Facility[] | null>(null);
	let overview = $state<BankOverview | null>(null);
	let error = $state('');
	let filter = $state<FacilityKind | 'all'>('all');
	let current = $state<Facility | null>(null);
	let detailOpen = $state(false);
	let formOpen = $state(false);
	let editing = $state<Facility | null>(null);
	let busy = $state(false);
	let errors = $state<Record<string, string>>({});
	let purchases = $state<Expense[]>([]);
	const bills = $derived(purchases.filter((x) => x.due_date && !x.credit_note && Number(x.open_balance ?? 0) > 0));
	// Purchase orders a letter of credit pays for (docs/FACILITIES.md); without the purchases area, none.
	let orders = $state<{ id: string; number: string; supplier_name?: string | null }[]>([]);

	type FormData = {
		kind: FacilityKind;
		name: string;
		bank: string;
		reference: string;
		account_id: string;
		line_id: string;
		currency: string;
		rate: string;
		amount: string;
		start: string;
		expiry: string;
		notes: string;
		loan_rate: string;
		method: string;
		every: string;
		day_count: string;
		variable: boolean;
		schedule: string;
		supplier: string;
		purchase_order_id: string;
		direction: string;
		guarantee_kind: string;
		counterparty: string;
		claim_expiry: string;
		margin_percent: string;
		commission_percent: string;
		commission_months: string;
	};
	const blank = (kind: FacilityKind = 'loan'): FormData => ({
		kind,
		name: '',
		bank: '',
		reference: '',
		account_id: '',
		line_id: '',
		currency: 'AED',
		rate: '',
		amount: '',
		start: today(),
		expiry: '',
		notes: '',
		loan_rate: '',
		method: 'annuity',
		every: '1',
		day_count: '30/360',
		variable: false,
		schedule: '',
		supplier: '',
		purchase_order_id: '',
		direction: 'issued',
		guarantee_kind: 'performance',
		counterparty: '',
		claim_expiry: '',
		margin_percent: '0',
		commission_percent: '0',
		commission_months: '3'
	});
	let form = $state<FormData>(blank());
	let ev = $state({ kind: '', date: today(), amount: '', expiry: '', expense_id: '', note: '', rate: '', day_count: 'act/360' });

	$effect(() => {
		const id = cid;
		untrack(() => load(id));
	});

	async function load(id = cid) {
		try {
			[list, overview] = await Promise.all([get<Facility[]>(`/api/companies/${id}/bank/facilities`), get<BankOverview>(`/api/companies/${id}/bank/accounts`)]);
			const open = page.url.searchParams.get('open');
			if (open && !current) {
				const f = list.find((x) => x.id === open);
				if (f) show(f);
			}
		} catch (e) {
			error = errorText(e);
		}
	}

	const shown = $derived((list ?? []).filter((f) => filter === 'all' || f.kind === filter));
	const lines = $derived((list ?? []).filter((f) => f.kind === 'line'));
	const accountName = (id?: string | null) => overview?.accounts.find((a) => a.id === id)?.name ?? '';
	const percentUsed = (f: Facility) => Math.min(100, Math.round((Number(f.utilised ?? 0) / Math.max(1, Number(f.amount))) * 100));

	function edit(f: Facility | null) {
		editing = f;
		form = f
			? {
					...blank(f.kind),
					name: f.name,
					bank: f.bank,
					reference: f.reference ?? '',
					account_id: f.account_id ?? '',
					line_id: f.line_id ?? '',
					currency: f.currency,
					rate: f.rate ?? '',
					amount: f.amount,
					start: f.start,
					expiry: f.expiry ?? '',
					notes: f.notes ?? '',
					loan_rate: f.loan?.rate ?? '',
					method: f.loan?.method ?? 'annuity',
					every: String(f.loan?.every || 1),
					day_count: f.loan?.day_count ?? '30/360',
					variable: f.loan?.variable ?? false,
					schedule: (f.loan?.schedule ?? []).map((r) => `${r.date},${r.principal},${r.interest}`).join('\n'),
					supplier: f.supplier ?? '',
					purchase_order_id: f.purchase_order_id ?? '',
					direction: f.direction ?? 'issued',
					guarantee_kind: f.guarantee_kind ?? 'performance',
					counterparty: f.counterparty ?? '',
					claim_expiry: f.claim_expiry ?? '',
					margin_percent: f.margin_percent,
					commission_percent: f.commission_percent,
					commission_months: String(f.commission_months || 3)
				}
			: blank(filter === 'all' ? 'loan' : filter);
		errors = {};
		formOpen = true;
		if (!orders.length) get<{ id: string; number: string; supplier_name?: string | null }[]>(`/api/companies/${cid}/purchase-orders`).then((o) => (orders = o), () => {});
	}

	async function save(e: SubmitEvent) {
		e.preventDefault();
		const f = form;
		const body = {
			kind: f.kind,
			name: f.name,
			bank: f.bank,
			reference: f.reference || undefined,
			account_id: f.account_id || undefined,
			line_id: f.kind !== 'line' ? f.line_id || undefined : undefined,
			// Of a loan or line only AED is asked; one entered in another currency stays in it.
			currency: !editing && (f.kind === 'loan' || f.kind === 'line') ? 'AED' : f.currency,
			rate: f.currency !== 'AED' && f.kind !== 'loan' ? decimalInput(f.rate) : undefined,
			amount: decimalInput(f.amount),
			start: f.start,
			expiry: f.expiry || undefined,
			notes: f.notes || undefined,
			link: editing?.link,
			loan:
				f.kind === 'loan'
					? { rate: decimalInput(f.loan_rate) || '0', method: f.method, every: Number(f.every), day_count: f.day_count, variable: f.variable, schedule: f.method === 'custom' ? parseSchedule(f.schedule) : [] }
					: undefined,
			supplier: f.kind === 'lc' ? f.supplier || undefined : undefined,
			purchase_order_id: f.kind === 'lc' ? f.purchase_order_id || undefined : undefined,
			direction: f.kind === 'guarantee' ? f.direction : undefined,
			guarantee_kind: f.kind === 'guarantee' ? f.guarantee_kind : undefined,
			counterparty: f.kind === 'guarantee' ? f.counterparty || undefined : undefined,
			claim_expiry: f.kind === 'guarantee' ? f.claim_expiry || undefined : undefined,
			margin_percent: decimalInput(f.margin_percent) || '0',
			commission_percent: f.kind === 'guarantee' ? decimalInput(f.commission_percent) || '0' : '0',
			commission_months: f.kind === 'guarantee' ? Number(f.commission_months) : 0
		};
		busy = true;
		try {
			const saved = editing ? await put<Facility>(`${api}/${editing.id}`, { ...body, updated_at: editing.updated_at }) : await post<Facility>(api, body);
			formOpen = false;
			toast(t('tr.f_saved'));
			await load();
			if (current?.id === saved.id) current = saved;
		} catch (err) {
			const id = editing?.id;
			if (id && (await changedMeanwhile(err, async () => edit(await get<Facility>(`${api}/${id}`))))) return;
			errors = fieldErrors(err);
			if (!Object.keys(errors).length) toastError(err);
		} finally {
			busy = false;
		}
	}

	async function remove(f: Facility) {
		if (!(await ask({ title: t('tr.f_delete'), body: f.name, confirm: t('common.delete'), danger: true }))) return;
		try {
			await del(`${api}/${f.id}`);
			detailOpen = false;
			current = null;
			toast(t('tr.f_deleted'));
			load();
		} catch (err) {
			toastError(err);
		}
	}

	async function show(f: Facility) {
		current = f;
		ev = { kind: '', date: today(), amount: '', expiry: '', expense_id: '', note: '', rate: '', day_count: 'act/360' };
		detailOpen = true;
		if (f.kind !== 'guarantee') {
			get<Expense[]>(`/api/companies/${cid}/expenses`).then(
				(all) => (purchases = all),
				() => {}
			);
		}
	}

	/** What can happen next to it (docs/FACILITIES.md "Events"). */
	const events = (f: Facility) =>
		f.status === 'closed'
			? []
			: f.kind === 'lc'
				? ['amended', 'documents', 'settled', 'trust_receipt', 'expired', 'cancelled']
				: f.kind === 'guarantee'
					? f.direction === 'received'
						? ['amended', 'extended', 'claimed', 'released', 'expired']
						: ['amended', 'extended', 'released', 'invoked', 'expired', 'cancelled']
					: f.kind === 'loan'
						? ['bill_paid', 'cancelled']
						: [];
	const needsAmount = (k: string) => ['released', 'invoked', 'claimed', 'documents', 'bill_paid', 'amended'].includes(k);
	const needsBill = (k: string) => ['documents', 'trust_receipt', 'bill_paid'].includes(k);
	const needsExpiry = (k: string) => ['amended', 'extended', 'trust_receipt'].includes(k);

	const amountCurrency = $derived(facilityEventCurrency(ev.kind, current?.currency ?? '', bills.find((b) => b.id === ev.expense_id)?.currency));

	async function record(e: SubmitEvent) {
		e.preventDefault();
		if (!current || !ev.kind || !amountCurrency || (needsBill(ev.kind) && !ev.expense_id)) return;
		if (!(await dateIsRight(ev.date))) return;
		busy = true;
		try {
			current = await post<Facility>(`${api}/${current.id}/events`, {
				kind: ev.kind,
				date: ev.date,
				amount: needsAmount(ev.kind) && ev.amount ? decimalInput(ev.amount) : undefined,
				amount_currency: ev.kind === 'bill_paid' ? amountCurrency : undefined,
				expiry: needsExpiry(ev.kind) && ev.expiry ? ev.expiry : undefined,
				expense_id: needsBill(ev.kind) ? ev.expense_id || undefined : undefined,
				note: ev.note || undefined,
				loan: ev.kind === 'trust_receipt' ? { rate: decimalInput(ev.rate) || '0', day_count: ev.day_count } : undefined
			});
			show(current);
			toast(t('tr.f_event_saved'));
			load();
		} catch (err) {
			const f = Object.values(fieldErrors(err));
			if (f.length) toast(tc('v', f[0]), 'err');
			else toastError(err);
		} finally {
			busy = false;
		}
	}

	async function undo() {
		if (!current || !(await ask({ title: t('tr.f_undo'), body: t('tr.f_undo_body'), confirm: t('tr.f_undo'), danger: true }))) return;
		try {
			current = await del<Facility>(`${api}/${current.id}/events/last`);
			show(current);
			load();
		} catch (err) {
			toastError(err);
		}
	}

	async function report(format: 'pdf' | 'xlsx') {
		try {
			downloadBlob(await getBlob(`${api}/report?format=${format}`), `facilities-${today()}.${format}`);
		} catch (err) {
			toastError(err);
		}
	}

	const figure = (f: Facility) =>
		f.kind === 'loan'
			? { label: t('tr.f_outstanding'), value: f.outstanding ?? '0', currency: 'AED' }
			: f.kind === 'line'
				? { label: t('tr.f_available'), value: f.available ?? '0', currency: 'AED' }
				: { label: t('tr.f_open'), value: f.open_amount ?? '0', currency: f.currency };
</script>

<svelte:head><title>{t('tr.f_title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<a class="small muted back" href="/c/{cid}/bank"><Icon name="chevron" size={14} />{t('bank.title')}</a>
			<h1>{t('tr.f_title')}</h1>
			<p class="muted small">{t('tr.f_sub')}</p>
		</div>
		<div class="row">
			<button class="btn" onclick={() => report('xlsx')}><Icon name="download" size={18} />{t('tr.f_report')}</button>
			<button class="btn ghost" onclick={() => report('pdf')}>PDF</button>
			{#if canWrite()}<button class="btn primary" onclick={() => edit(null)}><Icon name="plus" size={18} />{t('tr.f_add')}</button>{/if}
		</div>
	</div>

	<div class="tabs" role="tablist">
		{#each ['all', ...KINDS] as k (k)}
			<button role="tab" aria-selected={filter === k} onclick={() => (filter = k as FacilityKind | 'all')}>{tc('tr.f_kinds', k)}</button>
		{/each}
	</div>

	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !list}
		<div class="grid c3">{#each [1, 2, 3] as i (i)}<div class="skeleton" style="height: 150px"></div>{/each}</div>
	{:else if !shown.length}
		<section class="card empty">
			<h3>{t('tr.f_empty')}</h3>
			<p>{t('tr.f_empty_sub')}</p>
			{#if canWrite()}<button class="btn primary" style="margin-top: 16px" onclick={() => edit(null)}><Icon name="plus" size={18} />{t('tr.f_add')}</button>{/if}
		</section>
	{:else}
		<div class="cards">
			{#each shown as f, i (f.id)}
				{@const fig = figure(f)}
				<button type="button" class="card fac rise" style="--i: {i}" onclick={() => show(f)}>
					<span class="row between">
						<span class="badge">{tc('tr.f_kind', f.kind)}{#if f.kind === 'guarantee'}{' · '}{tc('tr.f_dir', f.direction ?? '')}{/if}</span>
						<span class="badge {f.status === 'open' ? 'ok' : ''}">{tc('tr.f_status', f.status)}</span>
					</span>
					<span class="strong ellipsis" dir="auto">{f.name}</span>
					<span class="small muted ellipsis" dir="auto">{[f.bank, f.reference, f.counterparty].filter(Boolean).join(' · ')}</span>
					<span class="small muted">{fig.label}</span>
					<span class="balance"><Amount value={fig.value} currency={fig.currency} /></span>
					{#if f.kind === 'line'}
						<span class="meter" aria-label={t('tr.f_used', { n: percentUsed(f) })}><span style="inline-size: {percentUsed(f)}%"></span></span>
					{/if}
					<span class="small muted">{#if f.expiry}{f.kind === 'loan' ? t('tr.f_matures', { date: date(f.expiry) }) : t('tr.f_expires', { date: date(f.expiry) })}{/if}</span>
				</button>
			{/each}
		</div>
	{/if}
</div>

<Modal bind:open={formOpen} title={editing ? t('tr.f_edit') : t('tr.f_add')} wide>
	<form class="stack" onsubmit={save} novalidate>
		{#if !editing}
			<Picker id="fa-kind" label={t('tr.f_kind_label')} bind:value={form.kind} options={KINDS.map((k) => ({ value: k, label: tc('tr.f_kind', k), hint: tc('tr.f_kind_hint', k) }))} />
		{/if}
		<div class="grid c2">
			<Field id="fa-name" label={t('tr.f_name')} bind:value={form.name} maxlength={100} error={errors.name} />
			<Field id="fa-bank" label={t('tr.f_bank')} bind:value={form.bank} maxlength={100} error={errors.bank} />
			<Field id="fa-ref" label={t('tr.f_reference')} bind:value={form.reference} optional maxlength={100} dir="ltr" error={errors.reference} />
			<Field
				id="fa-account"
				label={t('tr.f_account')}
				bind:value={form.account_id}
				optional
				options={[{ value: '', label: '—' }, ...(overview?.accounts ?? []).filter((a) => !a.archived && a.currency === 'AED').map((a) => ({ value: a.id, label: a.name }))]}
				hint={t('tr.f_account_hint')}
				error={errors.account_id}
			/>
			{#if form.kind !== 'line' && lines.length}
				<Field id="fa-line" label={t('tr.f_line')} bind:value={form.line_id} optional options={[{ value: '', label: '—' }, ...lines.map((l) => ({ value: l.id, label: l.name }))]} error={errors.line_id} />
			{/if}
			{#if form.kind === 'lc' || form.kind === 'guarantee'}
				<Field id="fa-currency" label={t('bank.currency')} bind:value={form.currency} options={CURRENCIES.map((c) => ({ value: c, label: c }))} error={errors.currency} />
				{#if form.currency !== 'AED'}<Field id="fa-rate" label={t('bank.rate', { currency: form.currency })} bind:value={form.rate} inputmode="decimal" dir="ltr" error={errors.rate} />{/if}
			{/if}
			<Field id="fa-amount" label={tc('tr.f_amount', form.kind)} bind:value={form.amount} inputmode="decimal" dir="ltr" error={errors.amount} />
			<Field id="fa-start" label={tc('tr.f_start', form.kind)} type="date" bind:value={form.start} error={errors.start} />
			<Field id="fa-expiry" label={tc('tr.f_expiry', form.kind)} type="date" bind:value={form.expiry} optional={form.kind === 'line'} error={errors.expiry} />
		</div>
		{#if form.kind === 'loan'}
			<div class="grid c2">
				<Field id="fa-lrate" field="loan.rate" label={t('tr.f_interest')} bind:value={form.loan_rate} inputmode="decimal" dir="ltr" error={errors['loan.rate']} />
				<Field id="fa-method" label={t('tr.f_method')} bind:value={form.method} options={['annuity', 'equal', 'bullet', 'custom'].map((m) => ({ value: m, label: tc('tr.f_methods', m) }))} error={errors['loan.method']} />
				{#if form.method === 'annuity' || form.method === 'equal'}
					<Field id="fa-every" label={t('tr.f_every')} bind:value={form.every} options={['1', '3', '6', '12'].map((m) => ({ value: m, label: tc('tr.f_every_n', m) }))} error={errors['loan.every']} />
				{/if}
				<Field id="fa-days" label={t('tr.f_day_count')} bind:value={form.day_count} options={['30/360', 'act/360', 'act/365'].map((d) => ({ value: d, label: d }))} />
			</div>
			<label class="check"><input type="checkbox" bind:checked={form.variable} /><span class="stack tight"><span>{t('tr.f_variable')}</span><span class="small muted">{t('tr.f_variable_hint')}</span></span></label>
			{#if form.method === 'custom'}
				<Field id="fa-schedule" label={t('tr.f_schedule')} type="textarea" rows={5} bind:value={form.schedule} hint={t('tr.f_schedule_hint')} error={errors['loan.schedule']} />
			{/if}
		{:else if form.kind === 'lc'}
			<div class="grid c2">
				<Field id="fa-supplier" label={t('tr.f_supplier')} bind:value={form.supplier} optional maxlength={200} />
				<Field
					id="fa-po" field="purchase_order_id"
					label={t('tr.f_po')}
					bind:value={form.purchase_order_id}
					optional
					options={[{ value: '', label: '—' }, ...orders.map((o) => ({ value: o.id, label: `${o.number}${o.supplier_name ? ` · ${o.supplier_name}` : ''}` }))]}
					error={errors.purchase_order_id}
				/>
				<Field id="fa-margin" label={t('tr.f_margin')} bind:value={form.margin_percent} inputmode="decimal" dir="ltr" error={errors.margin_percent} />
			</div>
		{:else if form.kind === 'guarantee'}
			<div class="grid c2">
				<Field id="fa-dir" label={t('tr.f_direction')} bind:value={form.direction} options={['issued', 'received'].map((d) => ({ value: d, label: tc('tr.f_dir', d) }))} error={errors.direction} />
				<Field
					id="fa-gkind"
					label={t('tr.f_gkind')}
					bind:value={form.guarantee_kind}
					options={['performance', 'advance_payment', 'tender', 'retention', 'financial', 'customs', 'labour', 'other'].map((g) => ({ value: g, label: tc('tr.f_gkinds', g) }))}
				/>
				<Field id="fa-cp" label={form.direction === 'issued' ? t('tr.f_beneficiary') : t('tr.f_given_by')} bind:value={form.counterparty} optional maxlength={200} />
				<Field id="fa-claim" label={t('tr.f_claim_expiry')} type="date" bind:value={form.claim_expiry} optional error={errors.claim_expiry} />
				{#if form.direction === 'issued'}
					<Field id="fa-margin" label={t('tr.f_margin')} bind:value={form.margin_percent} inputmode="decimal" dir="ltr" error={errors.margin_percent} />
					<Field id="fa-comm" label={t('tr.f_commission')} bind:value={form.commission_percent} inputmode="decimal" dir="ltr" error={errors.commission_percent} />
					<Field id="fa-comm-m" label={t('tr.f_commission_every')} bind:value={form.commission_months} options={['1', '3', '6', '12'].map((m) => ({ value: m, label: tc('tr.f_every_n', m) }))} />
				{/if}
			</div>
		{/if}
		<Field id="fa-notes" label={t('tr.f_notes')} type="textarea" rows={2} bind:value={form.notes} optional maxlength={1000} />
		<p class="small muted">{tc('tr.f_kind_how', form.kind)}</p>
		<div class="row end">
			<button type="button" class="btn ghost" onclick={() => (formOpen = false)}>{t('common.cancel')}</button>
			<button type="submit" class="btn primary" disabled={busy}>{t('common.save')}</button>
		</div>
	</form>
</Modal>

<Modal bind:open={detailOpen} title={current?.name ?? ''} wide>
	{#if current}
		{@const f = current}
		<div class="stack">
			<div class="row between">
				<span class="small muted">{[tc('tr.f_kind', f.kind), f.bank, f.reference, accountName(f.account_id)].filter(Boolean).join(' · ')}</span>
				{#if canWrite()}
					<span class="row">
						<button class="btn sm" onclick={() => ((detailOpen = false), edit(f))}><Icon name="edit" size={16} />{t('common.edit')}</button>
						<button class="btn sm ghost danger" onclick={() => remove(f)}><Icon name="trash" size={16} />{t('common.delete')}</button>
					</span>
				{/if}
			</div>
			<dl class="facts">
				{#if f.kind === 'loan'}
					<dt>{t('tr.f_principal')}</dt><dd class="num">{money(f.amount, 'AED')}</dd>
					<dt>{t('tr.f_drawn')}</dt><dd class="num">{money(f.drawn ?? '0', 'AED')}</dd>
					<dt>{t('tr.f_outstanding')}</dt><dd class="num strong">{money(f.outstanding ?? '0', 'AED')}</dd>
					<dt>{t('tr.f_current')}</dt><dd class="num">{money(f.current ?? '0', 'AED')}</dd>
					<dt>{t('tr.f_non_current')}</dt><dd class="num">{money(f.non_current ?? '0', 'AED')}</dd>
					<dt>{t('tr.f_accrued')}</dt><dd class="num">{money(f.accrued_interest ?? '0', 'AED')}</dd>
				{:else if f.kind === 'line'}
					<dt>{t('tr.f_limit')}</dt><dd class="num">{money(f.amount, 'AED')}</dd>
					<dt>{t('tr.f_utilised')}</dt><dd class="num">{money(f.utilised ?? '0', 'AED')}</dd>
					<dt>{t('tr.f_available')}</dt><dd class="num strong">{money(f.available ?? '0', 'AED')}</dd>
				{:else}
					<dt>{tc('tr.f_amount', f.kind)}</dt><dd class="num">{money(f.amount, f.currency)}</dd>
					<dt>{t('tr.f_open')}</dt><dd class="num strong">{money(f.open_amount ?? '0', f.currency)}</dd>
					{#if f.kind === 'lc'}<dt>{t('tr.f_drawn')}</dt><dd class="num">{money(f.drawn ?? '0', f.currency)}</dd>{/if}
					<dt>{t('tr.f_margin_held')}</dt><dd class="num">{money(f.margin_held, 'AED')}</dd>
				{/if}
				{#if f.expiry}<dt>{f.kind === 'loan' ? t('tr.f_maturity') : t('tr.f_expiry_on')}</dt><dd>{date(f.expiry)}</dd>{/if}
			</dl>

			{#if f.schedule?.length}
				<section class="stack tight">
					<h3>{t('tr.f_schedule_title')}</h3>
					<div class="table-wrap">
						<table class="table small compact">
							<thead><tr><th>{t('tr.date')}</th><th class="num">{t('tr.f_principal')}</th><th class="num">{t('tr.f_interest_col')}</th><th></th></tr></thead>
							<tbody>
								{#each f.schedule as r, n (n)}
									<tr><td>{date(r.date)}</td><td class="num">{money(r.principal, 'AED')}</td><td class="num">{money(r.interest, 'AED')}</td><td>{#if r.paid}<span class="badge ok">{t('tr.f_paid')}</span>{/if}</td></tr>
								{/each}
							</tbody>
						</table>
					</div>
				</section>
			{/if}

			<section class="stack tight">
				<h3>{t('tr.f_lines')}</h3>
				{#if !f.lines.length}
					<p class="small muted">{t('tr.f_lines_none')}</p>
				{:else}
					<ul class="list">
						{#each f.lines as l, n (n)}
							<li class="row between small"><span>{date(l.date)} · {tc('tr.part', l.part)}</span><Amount value={l.amount} currency="AED" signed /></li>
						{/each}
					</ul>
				{/if}
			</section>

			<section class="stack tight">
				<h3>{t('tr.f_events')}</h3>
				{#if f.events.length}
					<ul class="list">
						{#each f.events as e, n (n)}
							<li class="row between small">
								<span>{date(e.date)} · {tc('tr.f_event', e.kind)}{#if e.amount}{' · '}{@const unit = facilityEventCurrency(e.kind, f.currency, e.amount_currency ?? purchases.find((b) => b.id === e.expense_id)?.currency)}{unit ? money(e.amount, unit) : e.amount}{/if}{#if e.expiry}{' → '}{date(e.expiry)}{/if}{#if e.loan_id}{' · '}<button type="button" class="link" onclick={() => { const loan = list?.find((x) => x.id === e.loan_id); if (loan) show(loan); }}>{t('tr.f_open_loan')}</button>{/if}</span>
								<span class="muted">{e.by ?? ''}</span>
							</li>
						{/each}
					</ul>
				{/if}
				{#if canWrite() && events(f).length}
					<form class="stack tight card-inner" onsubmit={record}>
						<div class="grid c3">
							<Field id="fe-kind" label={t('tr.f_event_kind')} bind:value={ev.kind} oninput={() => { ev.expense_id = ''; ev.amount = ''; }} options={[{ value: '', label: t('common.select') }, ...events(f).map((k) => ({ value: k, label: tc('tr.f_event', k) }))]} />
							<Field id="fe-date" label={t('tr.date')} type="date" bind:value={ev.date} />
							{#if needsExpiry(ev.kind)}<Field id="fe-expiry" label={ev.kind === 'trust_receipt' ? t('tr.f_maturity') : t('tr.f_new_expiry')} type="date" bind:value={ev.expiry} optional={ev.kind === 'amended'} />{/if}
							{#if needsBill(ev.kind)}
								<Field
									id="fe-bill"
									label={t('tr.f_bill')}
									bind:value={ev.expense_id}
									oninput={() => (ev.amount = '')}
									options={[{ value: '', label: t('common.select') }, ...bills.filter((b) => ev.kind !== 'trust_receipt' || (b.currency === f.currency && f.events.some((e) => e.kind === 'documents' && e.expense_id === b.id && e.date <= ev.date))).map((b) => ({ value: b.id, label: `${b.supplier_name} · ${b.document_number ?? date(b.date)} · ${money(b.open_balance ?? '0', b.currency)}` }))]}
								/>
							{/if}
							{#if needsAmount(ev.kind) && amountCurrency}
								<Field id="fe-amount" label={t('tr.amount_in', { currency: amountCurrency })} bind:value={ev.amount} inputmode="decimal" dir="ltr" optional={ev.kind === 'amended'} />
							{/if}
							{#if ev.kind === 'trust_receipt'}
								<Field id="fe-rate" label={t('tr.f_interest')} bind:value={ev.rate} inputmode="decimal" dir="ltr" />
								<Field id="fe-days" label={t('tr.f_day_count')} bind:value={ev.day_count} options={['act/360', 'act/365', '30/360'].map((d) => ({ value: d, label: d }))} />
							{/if}
						</div>
						{#if ev.kind}<p class="small muted">{tc('tr.f_event_hint', ev.kind)}</p>{/if}
						<div class="row between">
							{#if f.events.length}<button type="button" class="btn sm ghost danger" onclick={undo}>{t('tr.f_undo')}</button>{:else}<span></span>{/if}
							<button type="submit" class="btn primary" disabled={busy || !ev.kind || !amountCurrency || (needsBill(ev.kind) && !ev.expense_id)}>{t('tr.f_record')}</button>
						</div>
					</form>
				{:else if canWrite() && f.events.length}
					<div><button type="button" class="btn sm ghost danger" onclick={undo}>{t('tr.f_undo')}</button></div>
				{/if}
			</section>
			<p class="small muted">{tc('tr.f_kind_how', f.kind)}</p>
			{#key f.id}<LinkedFiles {cid} kind="bank_facility" id={f.id} /><History {cid} kind="bank_facilities" id={f.id} />{/key}
		</div>
	{/if}
</Modal>

<style>
	.back {
		display: inline-flex;
		align-items: center;
		gap: 4px;
	}
	.back :global(svg) {
		transform: scaleX(-1);
	}
	:global([dir='rtl']) .back :global(svg) {
		transform: none;
	}
	.cards {
		display: grid;
		gap: var(--s2);
		grid-template-columns: repeat(auto-fill, minmax(260px, 1fr));
	}
	.fac {
		display: flex;
		flex-direction: column;
		gap: 6px;
		padding: var(--s3);
		text-align: start;
		font: inherit;
		color: inherit;
		cursor: pointer;
		min-width: 0;
	}
	.balance {
		font-size: clamp(1.4rem, 1.1rem + 1vw, 1.8rem);
	}
	.ellipsis {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.meter {
		display: block;
		block-size: 6px;
		border-radius: 999px;
		background: var(--surface-2);
		overflow: hidden;
	}
	.meter span {
		display: block;
		block-size: 100%;
		background: var(--accent);
	}
	.facts {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(150px, 1fr) minmax(110px, auto));
		gap: 6px 16px;
		margin: 0;
	}
	.facts dt {
		color: var(--muted);
	}
	.facts dd {
		margin: 0;
	}
	.card-inner {
		padding: var(--s2);
		border-radius: var(--radius);
		border: 1px solid var(--border);
	}
	.link {
		background: none;
		border: 0;
		padding: 0;
		color: var(--accent);
		font: inherit;
		cursor: pointer;
	}
	.table-wrap {
		max-height: 280px;
		overflow: auto;
	}
	.table-wrap td.num {
		white-space: nowrap;
	}
</style>
