<script lang="ts">
	// A line entered by hand (docs/BANK.md "Cash floats and entries"): money spent or received, posted to an account,
	// or a transfer from or to another own account (a float topped up from the bank). A purchase with its tax invoice
	// is entered in Purchases, paid from the float.
	import { post } from '#lib/api.ts';
	import { fieldErrors, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { dateIsRight } from '#lib/datecheck.ts';
	import { today } from '#lib/format.ts';
	import { entryAmount, type BankAccount, type BankTx, type LedgerAccount } from '#lib/bank.ts';
	import { accountName } from '#lib/ledger.ts';
	import Field from './Field.svelte';
	import Picker from './Picker.svelte';

	let {
		cid,
		account,
		accounts,
		ledger,
		onsaved,
		oncancel
	}: { cid: string; account: BankAccount; accounts: BankAccount[]; ledger: LedgerAccount[]; onsaved: (tx: BankTx) => void; oncancel: () => void } = $props();

	type Kind = 'spend' | 'receive' | 'top_up' | 'move_out';
	let kind = $state<Kind>('spend');
	let form = $state({ date: today(), amount: '', description: '', counterparty: '', target: '', vat: 'out_of_scope', other: '' });
	let errors = $state<Record<string, string>>({});
	let busy = $state(false);
	const transfer = $derived(kind === 'top_up' || kind === 'move_out');
	const out = $derived(kind === 'spend' || kind === 'move_out');
	const others = $derived(accounts.filter((a) => a.id !== account.id && !a.archived && a.currency === account.currency));
	const targets = $derived(ledger.filter((a) => a.code !== account.ledger_code && !/^10\d\d$|^20[2-4]\d$/.test(a.code)).map((a) => ({ value: a.code, label: `${a.code} · ${accountName(a)}` })));

	async function save(e: SubmitEvent) {
		e.preventDefault();
		const typed = entryAmount(form.amount, out);
		errors = 'error' in typed ? { amount: typed.error } : {};
		if ('error' in typed || !(await dateIsRight(form.date))) return;
		busy = true;
		try {
			const tx = await post<BankTx>(`/api/companies/${cid}/bank/accounts/${account.id}/entries`, {
				date: form.date,
				amount: typed.amount,
				description: form.description,
				counterparty: form.counterparty || undefined,
				account: transfer ? undefined : form.target || undefined,
				vat: !transfer && /^4/.test(form.target) ? form.vat : undefined,
				transfer_account_id: transfer ? form.other || undefined : undefined
			});
			onsaved(tx);
		} catch (err) {
			errors = fieldErrors(err);
			if (!Object.keys(errors).length) toastError(err);
		} finally {
			busy = false;
		}
	}
</script>

<form class="stack" onsubmit={save} novalidate>
	<Picker
		id="be-kind"
		label={t('tr.entry_kind')}
		bind:value={kind}
		options={(['spend', 'receive', 'top_up', 'move_out'] as const).map((k) => ({ value: k, label: tc('tr.entry', k), hint: tc('tr.entry_hint', k) }))}
	/>
	<div class="grid c2">
		<Field id="be-date" label={t('tr.date')} type="date" bind:value={form.date} error={errors.date} />
		<Field id="be-amount" label={t('tr.amount_in', { currency: account.currency })} bind:value={form.amount} inputmode="decimal" dir="ltr" error={errors.amount} />
	</div>
	<Field id="be-desc" label={t('tr.description')} bind:value={form.description} maxlength={500} error={errors.description} />
	{#if transfer}
		<Field
			id="be-other" field="transfer_account_id"
			label={kind === 'top_up' ? t('tr.from_account') : t('tr.to_account')}
			bind:value={form.other}
			options={[{ value: '', label: t('common.select') }, ...others.map((a) => ({ value: a.id, label: `${a.ledger_code} · ${a.name}` }))]}
			error={errors.transfer_account_id}
			hint={t('tr.transfer_hint')}
		/>
	{:else}
		<Field id="be-counterparty" label={t('tr.counterparty')} bind:value={form.counterparty} optional maxlength={200} error={errors.counterparty} />
		<Field id="be-target" field="account" label={t('bank.account')} bind:value={form.target} options={[{ value: '', label: t('tr.reconcile_later') }, ...targets]} error={errors.account} />
		{#if /^4/.test(form.target)}
			<Field
				id="be-vat"
				label={t('bank.income_vat')}
				bind:value={form.vat}
				options={(['out_of_scope', 'exempt', 'zero'] as const).map((v) => ({ value: v, label: tc('bank.income_vat', v) }))}
				error={errors.vat}
			/>
		{/if}
		{#if kind === 'spend'}<p class="small muted">{t('tr.purchase_hint')}</p>{/if}
	{/if}
	<div class="row end">
		<button type="button" class="btn ghost" onclick={oncancel}>{t('common.cancel')}</button>
		<button type="submit" class="btn primary" disabled={busy}>{t('common.save')}</button>
	</div>
</form>
