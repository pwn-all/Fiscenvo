<script lang="ts">
	// Reconcile one bank line: accept a suggestion, create an expense, post to an account, ignore,
	// ask the AI, or undo. Keyboard: Enter accepts the first suggestion, I ignores, J goes to the next line.
	import { onMount } from 'svelte';
	import { get, post } from '#lib/api.ts';
	import { canWrite, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date } from '#lib/format.ts';
	import type { Expense, ExpenseInput } from '#lib/types.ts';
	import type { AiBankSuggestion, BankAccount, BankLink, BankSuggestion, BankTx, LedgerAccount } from '#lib/bank.ts';
	import ExpenseForm from './ExpenseForm.svelte';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';
	import Amount from './Amount.svelte';
	import History from './History.svelte';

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
	let suggestions = $state<BankSuggestion[] | null>(null);
	let busy = $state(false);
	let mode = $state<'none' | 'expense' | 'post'>('none');
	let ai = $state<AiBankSuggestion | null>(null);
	let target = $state('');
	let note = $state('');
	// Income accounts (4xxx) carry a VAT treatment: exempt (box 5) unless chosen otherwise (docs/TAX-FILING.md).
	let incomeVat = $state('exempt');
	const income = $derived(/^4/.test(target));
	let alsoRule = $state(false);
	let ruleText = $state('');
	let prefill = $state<Partial<ExpenseInput>>({});

	// Quick picks first, then the full chart.
	const QUICK = ['7100', '3200', '3000', '2100', '2600', '4100', '6300'];
	const options = $derived([
		...ledger.filter((a) => QUICK.includes(a.code) || /^10[1-9]\d$/.test(a.code)).filter((a) => a.code !== account.ledger_code),
		...ledger.filter((a) => !QUICK.includes(a.code) && !/^10[1-9]\d$/.test(a.code))
	].map((a) => ({ value: a.code, label: `${a.code} · ${a.name}` })));
	const accountName = (code?: string | null) => ledger.find((a) => a.code === code)?.name ?? code ?? '';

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

	const icon = (kind: BankLink['kind'] | 'payout' | 'batch' | 'transfer') =>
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
						: 'receipt';
	// A set of recorded payments (a deposit of cheques, a provider's day) is sent as its links.
	const accept = (s: BankSuggestion) =>
		act(() => post<BankTx>(`${base}/match`, { links: s.links ?? [{ kind: s.kind, id: s.id, employee_id: s.employee_id, payment_id: s.payment_id }] }), t('bank.matched'));

	async function postToAccount(e: SubmitEvent) {
		e.preventDefault();
		if (!target) return;
		await act(async () => {
			const updated = await post<BankTx>(`${base}/categorise`, { account: target, note: note || undefined, vat: income ? incomeVat : undefined });
			if (alsoRule && ruleText.trim().length >= 2) {
				await post(`/api/companies/${cid}/bank/rules`, { contains: ruleText.trim(), direction: incoming ? 'in' : 'out', account: target, auto: true });
				toast(t('bank.rule_saved'));
			}
			return updated;
		}, t('bank.categorised_to', { account: accountName(target) }));
	}

	function startExpense(fromAi?: Record<string, string>) {
		const cents = Math.round(Math.abs(Number(tx.amount)) * 100);
		const net = Math.round((cents * 100) / 105);
		prefill = {
			date: tx.date,
			supplier_name: tx.counterparty ?? '',
			description: tx.description.slice(0, 500),
			currency: account.currency,
			exchange_rate: account.exchange_rate ?? undefined,
			net_amount: (net / 100).toFixed(2),
			vat_amount: ((cents - net) / 100).toFixed(2),
			treatment: 'standard',
			...(fromAi as Partial<ExpenseInput>)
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
			accept(suggestions[0]);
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
				{date(tx.date)} · {account.name}{#if tx.counterparty} · {tx.counterparty}{/if}{#if tx.reference} · <span class="mono">{tx.reference}</span>{/if}
			</span>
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
			{:else if tx.status === 'categorised'}
				<span>{t('bank.categorised_to', { account: `${tx.account} · ${accountName(tx.account)}` })}</span>
				{#if /^4/.test(tx.account ?? '')}<span class="small muted">{tc('bank.income_vat', tx.vat ?? 'exempt')}</span>{/if}
				{#if tx.note}<span class="small muted">{tx.note}</span>{/if}
			{:else}
				<span class="muted">{t('bank.ignored_note')}</span>
			{/if}
			{#if tx.by}<span class="badge">{tc('bank.by', tx.by)}</span>{/if}
			{#if canWrite()}
				<div class="row end">
					<button class="btn sm" disabled={busy} onclick={() => act(() => post<BankTx>(`${base}/reset`), t('bank.undone'))}>
						<Icon name="refresh" size={16} />{tx.status === 'ignored' ? t('bank.unignore') : t('bank.undo')}
					</button>
				</div>
			{/if}
		</div>
	{:else if mode === 'expense'}
		<ExpenseForm
			{cid}
			{prefill}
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
					{#each suggestions as s, i (s.kind + s.id + (s.employee_id ?? '') + (s.payment_id ?? '') + (s.links?.map((l) => l.payment_id).join() ?? ''))}
						<li class="row">
							<Icon name={icon(s.kind)} size={18} />
							<span class="grow stack tight">
								<span class="strong">{s.label}</span>
								<span class="small muted">{s.links ? t('mny.set', { n: s.links.length }) : s.kind === 'payment' || s.kind === 'transfer' ? `${tc('bank.kind', s.kind)} · ${s.detail}` : s.detail} · {s.reasons.map((r) => tc('bank.reason', r)).join(', ')}</span>
							</span>
							<span class="badge {s.confidence === 'high' ? 'ok' : s.confidence === 'medium' ? 'warn' : ''}">{tc('bank.conf', s.confidence)}</span>
							<span class="num small"><Amount value={s.amount} currency={account.currency} /></span>
							{#if canWrite()}
								<button class="btn sm {i === 0 ? 'primary' : ''}" disabled={busy} onclick={() => accept(s)}>{t('bank.accept')}</button>
							{/if}
						</li>
					{/each}
				</ul>
			{/if}
		</section>

		{#if ai}
			<div class="alert" role="status">
				{t('bank.ai_says', { kind: tc('bank.ai', ai.kind) })}{#if ai.notes} — {ai.notes}{/if}
				{#if ai.expense}<button class="btn sm" onclick={() => startExpense(ai!.expense)}>{t('bank.use')}</button>{/if}
			</div>
		{/if}

		{#if canWrite()}
			{#if mode === 'post'}
				<form class="stack tight card-inner" onsubmit={postToAccount}>
					<Field id="br-account" label={t('bank.account')} bind:value={target} options={[{ value: '', label: t('common.select') }, ...options]} />
					{#if income}
						<Field
							id="br-income-vat"
							label={t('bank.income_vat')}
							bind:value={incomeVat}
							options={(['exempt', 'zero', 'out_of_scope'] as const).map((v) => ({ value: v, label: tc('bank.income_vat', v) }))}
							hint={t('bank.income_vat_hint')}
						/>
					{/if}
					<Field id="br-note" label={t('bank.note')} bind:value={note} optional maxlength={500} />
					<label class="check"><input type="checkbox" bind:checked={alsoRule} onchange={() => (ruleText ||= (tx.counterparty || tx.description).split(/\s+/).slice(0, 2).join(' '))} /><span>{t('bank.also_rule')}</span></label>
					{#if alsoRule}<Field id="br-rule" label={t('bank.rule_text')} bind:value={ruleText} />{/if}
					<div class="row end">
						<button type="button" class="btn ghost" onclick={() => (mode = 'none')}>{t('common.cancel')}</button>
						<button type="submit" class="btn primary" disabled={busy || !target}>{t('common.save')}</button>
					</div>
				</form>
			{:else}
				<div class="row actions">
					{#if !incoming}<button class="btn" onclick={() => startExpense()}><Icon name="receipt" size={18} />{t('bank.create_expense')}</button>{/if}
					<button class="btn" onclick={() => (mode = 'post')}><Icon name="chart" size={18} />{t('bank.categorise')}</button>
					{#if aiEnabled}<button class="btn" disabled={busy} onclick={askAi}><Icon name="chat" size={18} />{t('bank.ask_ai')}</button>{/if}
					<button class="btn ghost" disabled={busy} onclick={() => act(() => post<BankTx>(`${base}/ignore`, { ignored: true }), t('bank.status.ignored'))}>
						{t('bank.ignore')}
					</button>
				</div>
			{/if}
		{/if}
	{/if}

	{#if incoming && canWrite()}
		<div><a class="btn sm" href="/c/{cid}/justify?tx={tx.id}"><Icon name="file" size={16} />{t('crm.justify')}</a></div>
	{/if}
	{#key tx.id}<History {cid} kind="bank_transactions" id={tx.id} />{/key}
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
	.actions {
		gap: 8px;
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
	}
</style>
