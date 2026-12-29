<script lang="ts">
	// Reconcile one bank line: accept a suggestion, create an expense, post to an account, ignore,
	// ask the AI, or undo. Keyboard: Enter accepts the first suggestion, I ignores, J goes to the next line.
	import { onMount } from 'svelte';
	import { ApiError, del, get, post } from '#lib/api.ts';
	import { decimalInput, sumAmounts } from '#lib/calc.ts';
	import { canWrite, errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money } from '#lib/format.ts';
	import type { Expense, ExpenseInput } from '#lib/types.ts';
	import type { AiBankSuggestion, BankAccount, BankLink, BankSuggestion, BankTx, LedgerAccount } from '#lib/bank.ts';
	import { accountName } from '#lib/ledger.ts';
	import ExpenseForm from './ExpenseForm.svelte';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';
	import DimsPicker from './DimsPicker.svelte';
	import Amount from './Amount.svelte';
	import History from './History.svelte';
	import LinkedFiles from './LinkedFiles.svelte';
	import BankFind from './BankFind.svelte';

	let {
		cid,
		tx,
		account,
		ledger,
		aiEnabled = false,
		onchange,
		onnext
	}: {
		cid: string;
		tx: BankTx;
		account: BankAccount;
		ledger: LedgerAccount[];
		aiEnabled?: boolean;
		onchange: (tx: BankTx) => void;
		onnext?: () => void;
	} = $props();

	const base = $derived(`/api/companies/${cid}/bank/transactions/${tx.id}`);
	const incoming = $derived(Number(tx.amount) > 0);
	/** From before the account's opening day: its opening balance holds the line. */
	const inOpening = $derived(!!account.opening_date && tx.date < account.opening_date);
	let suggestions = $state<BankSuggestion[] | null>(null);
	let busy = $state(false);
	let mode = $state<'none' | 'expense' | 'post' | 'find' | 'invoice'>('none');
	let ai = $state<AiBankSuggestion | null>(null);
	let target = $state('');
	let note = $state('');
	// Income accounts (4xxx) carry a VAT treatment: out of scope unless chosen otherwise (docs/TAX-FILING.md).
	let incomeVat = $state('out_of_scope');
	const income = $derived(/^4/.test(target));
	let alsoRule = $state(false);
	let ruleText = $state('');
	let prefill = $state<Partial<ExpenseInput>>({});
	// Split over several accounts (docs/BANK.md "Split lines"): rows of account, amount and, for income, its VAT.
	let split = $state(false);
	let rows = $state<{ account: string; amount: string; vat: string; dims?: Record<string, string> }[]>([]);
	const isIncome = (code: string) => /^4/.test(code);
	// Income and expense accounts take tracking dimension values (B115).
	const isPl = (code: string) => /^[4-9]/.test(code);
	let dims = $state<Record<string, string>>({});
	let dimErrs = $state<Record<string, string>>({});
	const splitTotal = $derived(sumAmounts(rows.map((r) => r.amount)));
	const lineTotal = $derived(Math.abs(Number(tx.amount)).toFixed(2));
	// Zero-rated income after the e-invoicing go-live needs an e-invoice, or a reason why there is none (B065).
	let needsEinvoice = $state(false);
	let reason = $state('');
	let customers = $state<{ id: string; name: string }[]>([]);
	let customer = $state('');
	let invoiceText = $state('');
	const REASONS = ['consumer', 'financial_services', 'sovereign', 'airline_ticket', 'airline_ancillary', 'airway_bill', 'tax_group'];

	// Quick picks first, then the full chart.
	const QUICK = ['7100', '3200', '3000', '2100', '2600', '4100', '6300'];
	const options = $derived([
		...ledger.filter((a) => QUICK.includes(a.code) || /^10[1-9]\d$/.test(a.code)).filter((a) => a.code !== account.ledger_code),
		...ledger.filter((a) => !QUICK.includes(a.code) && !/^10[1-9]\d$/.test(a.code))
	].map((a) => ({ value: a.code, label: `${a.code} · ${accountName(a)}` })));
	const nameOf = (code?: string | null) => {
		const a = ledger.find((x) => x.code === code);
		return a ? accountName(a) : (code ?? '');
	};

	onMount(() => {
		if (tx.status === 'unmatched') loadSuggestions();
	});

	async function loadSuggestions() {
		try {
			suggestions = await get<BankSuggestion[]>(`${base}/suggestions`);
		} catch (e) {
			suggestions = [];
			toastError(e);
		}
	}

	async function act(fn: () => Promise<BankTx>, message: string) {
		busy = true;
		try {
			const updated = await fn();
			onchange(updated);
			toast(message);
		} catch (e) {
			toastError(e);
		} finally {
			busy = false;
		}
	}

	/** The document this line created, once undoing it asked whether that goes too (`409 created_document`). */
	let created = $state<{ id: string; updated_at: string; kind: 'expense' | 'invoice'; label: string | null; date: string; amount: string; currency: string; action: 'delete' | 'reverse' | 'credit' } | null>(null);
	async function undo(answer?: 'remove' | 'keep') {
		busy = true;
		try {
			// The answer is about the document shown: if the line has another by now, the question comes again.
			const updated = await post<BankTx>(`${base}/reset`, answer && created && { created_document: answer, document: { id: created.id, updated_at: created.updated_at } });
			const done = !created ? t('bank.undone') : t(answer === 'keep' ? 'bank.undone_kept' : `bank.undone_${created.action}`, { label: created.label ?? '' });
			onchange(updated);
			toast(done);
		} catch (e) {
			if (e instanceof ApiError && e.error === 'created_document') created = e.data.document as typeof created;
			else toastError(e);
		} finally {
			busy = false;
		}
	}

	const icon = (kind: BankLink['kind'] | 'payout' | 'batch' | 'transfer' | 'facility') =>
		kind === 'invoice' || kind === 'payment'
			? 'file'
			: kind === 'cheque'
				? 'receipt'
			: kind === 'claim' || kind.startsWith('payroll')
				? 'wallet'
				: kind === 'payout'
					? 'globe'
					: kind === 'batch' || kind === 'transfer'
						? 'send'
						: kind === 'facility'
							? 'chart'
							: 'receipt';
	/** A variable-rate instalment's interest as the bank's statement shows it: it is accepted only with it. */
	let interest = $state('');
	// A set of recorded payments (a deposit of cheques, a provider's day) is sent as its links.
	const accept = (s: BankSuggestion) =>
		act(
			() =>
				post<BankTx>(`${base}/match`, {
					links: s.links ?? [{ kind: s.kind, id: s.id, amount: s.currency ? s.amount : undefined, employee_id: s.employee_id, payment_id: s.payment_id, part: s.part, interest: s.interest_required ? decimalInput(interest) : undefined }]
				}),
			t('bank.matched')
		);

	function startSplit() {
		split = true;
		rows = [
			{ account: target, amount: '', vat: 'out_of_scope' },
			{ account: '', amount: '', vat: 'out_of_scope' }
		];
	}

	async function removeEntry() {
		busy = true;
		try {
			await del(base);
			toast(t('tr.entry_removed'));
			onchange({ ...tx, status: 'ignored' });
		} catch (e) {
			toastError(e);
		} finally {
			busy = false;
		}
	}

	async function openInvoice() {
		mode = 'invoice';
		invoiceText = tx.description;
		if (!customers.length) {
			try {
				customers = (await get<{ id: string; name: string }[]>(`/api/companies/${cid}/customers`)).map((c) => ({ id: c.id, name: c.name }));
			} catch (e) {
				toastError(e);
			}
		}
	}

	async function issueInvoice(e: SubmitEvent) {
		e.preventDefault();
		if (!customer) return;
		await act(async () => {
			const r = await post<{ transaction: BankTx; number: string }>(`${base}/invoice/issue`, { customer_id: customer, description: invoiceText });
			return r.transaction;
		}, t('tr.invoice_issued'));
	}

	async function postToAccount(e: SubmitEvent) {
		e.preventDefault();
		if (split ? rows.some((r) => !r.account) : !target) return;
		const body = split
			? { lines: rows.map((r) => ({ account: r.account, amount: decimalInput(r.amount), vat: isIncome(r.account) ? r.vat : undefined, dims: isPl(r.account) ? r.dims : undefined })), note: note || undefined }
			: { account: target, note: note || undefined, vat: income ? incomeVat : undefined, dims: isPl(target) ? dims : undefined };
		dimErrs = {};
		const rule = !split && alsoRule
			? { contains: ruleText.trim(), direction: incoming ? 'in' : 'out', account: target, vat: income ? incomeVat : undefined, auto: true }
			: null;
		if (rule && rule.contains.length < 2) return void (dimErrs = { contains: rule.contains ? 'too_short' : 'required' });
		busy = true;
		try {
			const updated = await post<BankTx>(`${base}/categorise`, { ...body, einvoice_reason: reason || undefined });
			onchange(updated);
			toast(split ? t('tr.split_saved') : t('bank.categorised_to', { account: nameOf(target) }));
			// The rule on its own: refused, the line is posted all the same.
			if (rule)
				await post(`/api/companies/${cid}/bank/rules`, rule).then(
					() => toast(t('bank.rule_saved')),
					(err) => toast(t('bank.rule_failed', { reason: errorText(err) }), 'err')
				);
		} catch (err) {
			// Zero-rated income after the go-live: say why there is no e-invoice, or issue one from the line.
			if (err instanceof ApiError && err.fields?.vat === 'needs_einvoice') needsEinvoice = true;
			else if (err instanceof ApiError && err.fields?.account === 'confirm_transfer') {
				await loadSuggestions();
				toast(t('v.confirm_transfer'));
			} else {
				dimErrs = fieldErrors(err);
				toastError(err);
			}
		} finally {
			busy = false;
		}
	}

	function startExpense(fromAi?: Record<string, string>) {
		const cents = Math.round(Math.abs(Number(tx.amount)) * 100);
		const net = Math.round((cents * 100) / 105);
		prefill = {
			date: tx.date,
			supplier_name: tx.counterparty ?? '',
			description: tx.description.slice(0, 500),
			net_amount: (net / 100).toFixed(2),
			vat_amount: ((cents - net) / 100).toFixed(2),
			treatment: 'standard',
			...(fromAi as Partial<ExpenseInput>),
			currency: account.currency,
			exchange_rate: account.exchange_rate ?? undefined
		};
		mode = 'expense';
	}

	async function saveExpense(body: ExpenseInput): Promise<Expense> {
		const r = await post<{ transaction: BankTx; expense: Expense }>(`${base}/expense`, body);
		onchange(r.transaction);
		return r.expense;
	}

	async function askAi() {
		busy = true;
		try {
			ai = await post<AiBankSuggestion>(`${base}/ai`);
			if (ai.account) {
				target = ai.account;
				mode = 'post';
			}
		} catch (e) {
			toastError(e);
		} finally {
			busy = false;
		}
	}

	function onkey(e: KeyboardEvent) {
		const el = e.target as HTMLElement;
		if (busy || mode !== 'none' || ['INPUT', 'SELECT', 'TEXTAREA', 'BUTTON'].includes(el.tagName)) return;
		if (e.key === 'Enter' && suggestions?.[0] && tx.status === 'unmatched' && canWrite()) {
			e.preventDefault();
			if (suggestions[0].interest_required && !interest.trim()) document.getElementById('br-interest-0')?.focus();
			else accept(suggestions[0]);
		} else if (e.key.toLowerCase() === 'i' && tx.status === 'unmatched' && canWrite()) {
			act(() => post<BankTx>(`${base}/ignore`, { ignored: true }), t('bank.status.ignored'));
		} else if (e.key.toLowerCase() === 'j' && onnext) {
			onnext();
		}
	}
</script>

<svelte:window onkeydown={onkey} />

<div class="stack">
	<div class="head">
		<div class="stack tight grow">
			<span class="strong">{tx.description || '—'}</span>
			<span class="small muted">
				{date(tx.date)} · {account.name}{#if tx.counterparty}{' · '}{tx.counterparty}{/if}{#if tx.reference}{' · '}<span class="mono">{tx.reference}</span>{/if}
			</span>
			{#if tx.booked_on}<span class="small muted">{t('bank.booked_on', { date: date(tx.booked_on) })}</span>{/if}
		</div>
		<span class="amount" class:in={incoming}><Amount value={tx.amount} currency={account.currency} signed /></span>
	</div>

	{#if tx.status !== 'unmatched'}
		<div class="card-inner stack tight">
			{#if tx.status === 'matched'}
				<span class="label">{t('bank.matched_to')}</span>
				{#each tx.links as l (l.kind + l.id + (l.payment_id ?? ''))}
					<a class="row" href={l.kind === 'invoice' || l.kind === 'payment' ? `/c/${cid}/invoices/${l.id}` : l.kind === 'cheque' ? `/c/${cid}/bank?view=cheques&cheque=${l.id}` : `/c/${cid}/${l.kind === 'claim' ? 'claims' : 'expenses'}?open=${l.id}`}>
						<Icon name={icon(l.kind)} size={16} />{tc('bank.kind', l.kind)} {l.label}
					</a>
				{/each}
				{#if tx.difference}
					<span class="small">{t('tr.difference_posted', { amount: money(String(-Number(tx.difference.amount)), account.currency), account: `${tx.difference.account} · ${nameOf(tx.difference.account)}` })}</span>
				{/if}
			{:else if tx.status === 'categorised' && tx.splits?.length}
				<span class="label">{t('tr.split_to')}</span>
				{#each tx.splits as x, i (i)}
					<span class="row between small"><span>{x.account} · {nameOf(x.account)}{#if x.vat}{' · '}{tc('bank.income_vat', x.vat)}{/if}</span><Amount value={x.amount} currency={account.currency} /></span>
				{/each}
				{#if tx.facility}<a class="small" href="/c/{cid}/bank/facilities?open={tx.facility.id}">{tc('tr.part', tx.facility.part)}</a>{/if}
			{:else if tx.status === 'categorised'}
				<span>{t('bank.categorised_to', { account: `${tx.account} · ${nameOf(tx.account)}` })}</span>
				{#if /^4/.test(tx.account ?? '')}<span class="small muted">{tc('bank.income_vat', tx.vat ?? 'exempt')}</span>{/if}
				{#if tx.einvoice_reason}<span class="small muted">{tc('tr.reason', tx.einvoice_reason)}</span>{/if}
				{#if tx.facility}<a class="small" href="/c/{cid}/bank/facilities?open={tx.facility.id}">{tc('tr.part', tx.facility.part)}</a>{/if}
				{#if tx.note}<span class="small muted">{tx.note}</span>{/if}
			{:else}
				<span class="muted">{t(inOpening ? 'bank.in_opening' : 'bank.ignored_note')}</span>
			{/if}
			{#if tx.by}<span class="badge">{tc('bank.by', tx.by)}</span>{/if}
			{#if canWrite() && created}
				<div class="alert warn stack tight" role="alert">
					<span>{t(`bank.created_${created.kind}`, { label: created.label ?? '', amount: money(created.amount, created.currency), date: date(created.date) })}</span>
					<div class="row wrap">
						<button class="btn sm danger" disabled={busy} onclick={() => undo('remove')} {@attach (el) => el.focus()}>{t(`bank.created_${created.action}`)}</button>
						<button class="btn sm" disabled={busy} onclick={() => undo('keep')}>{t('bank.created_keep')}</button>
						<button class="btn sm ghost" disabled={busy} onclick={() => (created = null)}>{t('common.cancel')}</button>
					</div>
				</div>
			{:else if canWrite() && !(tx.status === 'ignored' && inOpening)}
				<div class="row end">
					<button class="btn sm" disabled={busy} onclick={() => undo()}>
						<Icon name="refresh" size={16} />{tx.status === 'ignored' ? t('bank.unignore') : t('bank.undo')}
					</button>
				</div>
			{/if}
		</div>
	{:else if mode === 'find'}
		<BankFind {cid} {tx} {account} {ledger} onmatched={(x) => { onchange(x); mode = 'none'; }} oncancel={() => (mode = 'none')} />
	{:else if mode === 'invoice'}
		<form class="stack tight card-inner" onsubmit={issueInvoice}>
			<p class="small muted">{t('tr.invoice_hint')}</p>
			<Field id="br-customer" label={t('tr.customer')} bind:value={customer} options={[{ value: '', label: t('common.select') }, ...customers.map((c) => ({ value: c.id, label: c.name }))]} />
			<Field id="br-inv-text" label={t('tr.invoice_text')} bind:value={invoiceText} maxlength={500} />
			<div class="row end">
				<button type="button" class="btn ghost" onclick={() => (mode = 'none')}>{t('common.cancel')}</button>
				<button type="submit" class="btn primary" disabled={busy || !customer}>{t('tr.invoice_issue')}</button>
			</div>
		</form>
	{:else if mode === 'expense'}
		<ExpenseForm
			{cid}
			{prefill}
			total={Math.abs(Number(tx.amount)).toFixed(2)}
			bankKind={account.kind}
			save={saveExpense}
			onsaved={() => toast(t('bank.matched'))}
			oncancel={() => (mode = 'none')}
		/>
	{:else}
		<section class="stack tight">
			<h3>{t('bank.suggestions')}</h3>
			{#if !suggestions}
				<div class="skeleton" style="height: 56px"></div>
			{:else if !suggestions.length}
				<p class="muted small">{t('bank.no_suggestions')}</p>
			{:else}
				<ul class="list sugg">
					{#each suggestions as s, i (s.kind + s.id + (s.part ?? '') + (s.employee_id ?? '') + (s.payment_id ?? '') + (s.links?.map((l) => l.payment_id).join() ?? ''))}
						<li class="row">
							<Icon name={icon(s.kind)} size={18} />
							<span class="grow stack tight">
								<span class="strong">{s.label}</span>
								<span class="small muted">{s.links ? t('mny.set', { n: s.links.length }) : s.kind === 'facility' ? `${tc('tr.part', s.part ?? '')} · ${date(s.detail)}` : s.kind === 'payment' || s.kind === 'transfer' ? `${tc('bank.kind', s.kind)} · ${s.detail}` : s.detail} · {s.reasons.map((r) => tc('bank.reason', r)).join(', ')}</span>
								{#if s.interest_required}<span class="small muted">{t('tr.sugg_interest')}</span>{/if}
							</span>
							<span class="badge {s.confidence === 'high' ? 'ok' : s.confidence === 'medium' ? 'warn' : ''}">{tc('bank.conf', s.confidence)}</span>
							<span class="num small"><Amount value={s.amount} currency={s.currency ?? account.currency} /></span>
							{#if canWrite()}
								{#if s.interest_required}
									<input id="br-interest-{i}" class="amt" inputmode="decimal" dir="ltr" aria-label={t('tr.find_interest')} placeholder={t('tr.f_interest_col')} bind:value={interest} onkeydown={(e) => e.key === 'Enter' && interest.trim() && !busy && accept(s)} />
								{/if}
								<button class="btn sm {i === 0 ? 'primary' : ''}" disabled={busy || (s.interest_required && !interest.trim())} onclick={() => accept(s)}>{t('bank.accept')}</button>
							{/if}
						</li>
					{/each}
				</ul>
			{/if}
		</section>

		{#if ai}
			<div class="alert" role="status">
				{t('bank.ai_says', { kind: tc('bank.ai', ai.kind) })}{#if ai.notes}{' — '}{ai.notes}{/if}
				{#if ai.expense}<button class="btn sm" onclick={() => startExpense(ai!.expense)}>{t('bank.use')}</button>{/if}
			</div>
		{/if}

		{#if canWrite()}
			{#if mode === 'post'}
				<form class="stack tight card-inner" onsubmit={postToAccount}>
					{#if !split}
						<Field id="br-account" label={t('bank.account')} bind:value={target} options={[{ value: '', label: t('common.select') }, ...options]} />
						{#if income}
							<Field
								id="br-income-vat"
								label={t('bank.income_vat')}
								bind:value={incomeVat}
								options={(['out_of_scope', 'exempt', 'zero'] as const).map((v) => ({ value: v, label: tc('bank.income_vat', v) }))}
								hint={t('bank.income_vat_hint')}
							/>
						{/if}
						{#if isPl(target)}<div class="dims"><DimsPicker {cid} id="br-dims" bind:value={dims} required="bank" error={dimErrs.dims} /></div>{/if}
					{:else}
						{#each rows as r, i (i)}
							<div class="split-row" class:vat={isIncome(r.account)}>
								<Field id="br-split-{i}" label={t('bank.account')} bind:value={r.account} options={[{ value: '', label: t('common.select') }, ...options]} />
								<Field id="br-split-amt-{i}" label={t('tr.amount')} bind:value={r.amount} inputmode="decimal" dir="ltr" />
								{#if isIncome(r.account)}
									<Field id="br-split-vat-{i}" label={t('bank.income_vat')} bind:value={r.vat} options={(['out_of_scope', 'exempt', 'zero'] as const).map((v) => ({ value: v, label: tc('bank.income_vat', v) }))} />
								{/if}
								{#if rows.length > 2}<button type="button" class="btn ghost icon sm" aria-label={t('common.delete')} onclick={() => rows.splice(i, 1)}><Icon name="trash" size={16} /></button>{/if}
							</div>
							{#if isPl(r.account)}<div class="dims"><DimsPicker {cid} id="br-split-dims-{i}" bind:value={r.dims} required="bank" error={dimErrs[`lines.${i}.dims`]} /></div>{/if}
						{/each}
						<div class="row between">
							<button type="button" class="btn sm ghost" disabled={rows.length >= 20} onclick={() => rows.push({ account: '', amount: '', vat: 'out_of_scope' })}><Icon name="plus" size={16} />{t('tr.add_split')}</button>
							<span class="small" class:err={splitTotal !== lineTotal}>{t('tr.split_total', { total: money(splitTotal, account.currency), line: money(lineTotal, account.currency) })}</span>
						</div>
					{/if}
					{#if needsEinvoice}
						<div class="alert warn stack tight" role="alert">
							<span>{t('tr.needs_einvoice')}</span>
							<Field id="br-reason" label={t('tr.reason_label')} bind:value={reason} options={[{ value: '', label: t('common.select') }, ...REASONS.map((r) => ({ value: r, label: tc('tr.reason', r) }))]} />
							{#if incoming && !split}<div><button type="button" class="btn sm" onclick={openInvoice}><Icon name="file" size={16} />{t('tr.invoice_from_line')}</button></div>{/if}
						</div>
					{/if}
					<Field id="br-note" label={t('bank.note')} bind:value={note} optional maxlength={500} />
					{#if !split}
						<label class="check"><input type="checkbox" bind:checked={alsoRule} onchange={() => (ruleText ||= (tx.counterparty || tx.description).split(/\s+/).slice(0, 2).join(' '))} /><span>{t('bank.also_rule')}</span></label>
						{#if alsoRule}<Field id="br-rule" label={t('bank.rule_text')} bind:value={ruleText} error={dimErrs.contains} />{/if}
					{/if}
					<div class="row between">
						{#if !split}<button type="button" class="btn sm ghost" onclick={startSplit}><Icon name="sliders" size={16} />{t('tr.split')}</button>{:else}<button type="button" class="btn sm ghost" onclick={() => (split = false)}>{t('tr.one_account')}</button>{/if}
						<div class="row">
							<button type="button" class="btn ghost" onclick={() => ((mode = 'none'), (split = false), (needsEinvoice = false))}>{t('common.cancel')}</button>
							<button type="submit" class="btn primary" disabled={busy || (split ? splitTotal !== lineTotal || rows.some((r) => !r.account) : !target) || (needsEinvoice && !reason)}>{t('common.save')}</button>
						</div>
					</div>
				</form>
			{:else}
				<div class="row actions">
					<button class="btn" onclick={() => (mode = 'find')}><Icon name="search" size={18} />{t('tr.find')}</button>
					{#if !incoming}<button class="btn" onclick={() => startExpense()}><Icon name="receipt" size={18} />{t('bank.create_expense')}</button>{/if}
					<button class="btn" onclick={() => (mode = 'post')}><Icon name="chart" size={18} />{t('bank.categorise')}</button>
					{#if aiEnabled}<button class="btn" disabled={busy} onclick={askAi}><Icon name="chat" size={18} />{t('bank.ask_ai')}</button>{/if}
					<button class="btn ghost" disabled={busy} onclick={() => act(() => post<BankTx>(`${base}/ignore`, { ignored: true }), t('bank.status.ignored'))}>
						{t('bank.ignore')}
					</button>
					{#if tx.manual}<button class="btn ghost danger" disabled={busy} onclick={removeEntry}><Icon name="trash" size={18} />{t('tr.entry_remove')}</button>{/if}
				</div>
			{/if}
		{/if}
	{/if}

	{#if incoming && canWrite()}
		<div><a class="btn sm" href="/c/{cid}/justify?tx={tx.id}"><Icon name="file" size={16} />{t('crm.justify')}</a></div>
	{/if}
	{#key tx.id}<LinkedFiles {cid} kind="bank_transaction" id={tx.id} /><History {cid} kind="bank_transactions" id={tx.id} />{/key}
	<div class="row between foot">
		<span class="small muted keys">{t('bank.keys')}</span>
		{#if onnext}<button class="btn sm ghost" onclick={onnext}>{t('bank.next')}<Icon name="chevron" size={16} /></button>{/if}
	</div>
</div>

<style>
	.head {
		display: flex;
		align-items: flex-start;
		gap: var(--s2);
	}
	.amount {
		font-size: 1.6rem;
		white-space: nowrap;
	}
	.in {
		color: var(--ok);
	}
	.card-inner {
		padding: var(--s2);
		border-radius: var(--radius);
		background: var(--surface-2);
	}
	.sugg li {
		gap: 10px;
		padding: 10px 0;
		flex-wrap: nowrap;
	}
	.sugg .amt {
		inline-size: 9rem;
		text-align: end;
	}
	.actions {
		gap: 8px;
	}
	.split-row {
		display: grid;
		grid-template-columns: minmax(0, 2fr) minmax(0, 1fr) auto;
		gap: 8px;
		align-items: end;
	}
	.split-row.vat {
		grid-template-columns: minmax(0, 2fr) minmax(0, 1fr) minmax(0, 1fr) auto;
	}
	.dims:empty {
		display: none;
	}
	.dims {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(150px, 1fr));
		gap: 8px;
	}
	.err {
		color: var(--danger);
	}
	.foot {
		padding-block-start: var(--s1);
		border-block-start: 1px solid var(--border);
	}
	@media (max-width: 639px) {
		.keys {
			display: none;
		}
		.sugg li {
			flex-wrap: wrap;
		}
		.split-row,
		.split-row.vat {
			grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
		}
	}
</style>
