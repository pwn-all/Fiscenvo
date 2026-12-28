<script lang="ts">
	// A bank reconciliation statement (docs/BANK.md "Reconciliation statements"): the bank's balance on a date against
	// the ledger's, with the book entries not on the statement yet and the statement lines not in the books. Signed off
	// with no difference, it locks the lines it covers until an owner reopens it.
	import { untrack } from 'svelte';
	import { downloadBlob, get, getBlob, post } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { canWrite, errorText, fieldErrors, isOwner, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, dateTime, money, today } from '#lib/format.ts';
	import { decimalInput } from '#lib/calc.ts';
	import type { BankAccount, Reconciliation, ReconItem } from '#lib/bank.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';

	let { cid, account }: { cid: string; account: BankAccount } = $props();
	const bank = $derived(`/api/companies/${cid}/bank`);
	// svelte-ignore state_referenced_locally
	let form = $state({ date: today(), balance: account.statement_balance ?? '' });
	let preview = $state<Reconciliation | null>(null);
	let revision = 0;
	$effect(() => {
		cid;
		account.id;
		form.date;
		form.balance;
		revision += 1;
		preview = null;
		errors = {};
	});
	let saved = $state<Reconciliation[]>([]);
	let errors = $state<Record<string, string>>({});
	let busy = $state(false);
	let error = $state('');
	const items = (x: ReconItem[] | number) => (Array.isArray(x) ? x : []);

	$effect(() => {
		const id = account.id;
		untrack(() => loadSaved(id));
	});

	async function loadSaved(id = account.id) {
		try {
			const rows = await get<Reconciliation[]>(`${bank}/reconciliations?account_id=${id}`);
			if (account.id === id) saved = rows;
		} catch (e) {
			error = errorText(e);
		}
	}

	async function check(e?: SubmitEvent) {
		e?.preventDefault();
		const requested = revision;
		preview = null;
		busy = true;
		try {
			const qs = new URLSearchParams({ date: form.date, statement_balance: decimalInput(form.balance) || '0' });
			const result = await get<Reconciliation>(`${bank}/accounts/${account.id}/reconciliation?${qs}`);
			if (requested !== revision) return;
			preview = result;
			errors = {};
		} catch (err) {
			if (requested !== revision) return;
			errors = fieldErrors(err);
			if (!Object.keys(errors).length) toastError(err);
		} finally {
			busy = false;
		}
	}

	async function signOff() {
		if (busy || !preview?.preview_hash || preview.account_id !== account.id || Number(preview.difference) !== 0) return;
		const { date, statement_balance, preview_hash } = preview;
		busy = true;
		preview = null;
		try {
			await post(`${bank}/accounts/${account.id}/reconciliations`, { date, statement_balance, preview_hash });
			toast(t('tr.rec_signed'));
			loadSaved();
		} catch (err) {
			errors = fieldErrors(err);
			if (!Object.keys(errors).length) toastError(err);
		} finally {
			busy = false;
		}
	}

	async function reopen(r: Reconciliation) {
		if (!(await ask({ title: t('tr.rec_reopen'), body: t('tr.rec_reopen_body', { date: date(r.date) }), confirm: t('tr.rec_reopen'), danger: true }))) return;
		try {
			await post(`${bank}/reconciliations/${r.id}/reopen`);
			preview = null;
			toast(t('tr.rec_reopened'));
			loadSaved();
		} catch (err) {
			toastError(err);
		}
	}

	async function download(r: Reconciliation, format: 'pdf' | 'xlsx') {
		try {
			downloadBlob(await getBlob(`${bank}/reconciliations/${r.id}?format=${format}`), `bank-reconciliation-${r.code}-${r.date}.${format}`);
		} catch (err) {
			toastError(err);
		}
	}
</script>

<div class="stack">
	<p class="small muted">{t('tr.rec_intro')}</p>
	<form class="grid c3 head" onsubmit={check} novalidate>
		<Field id="rc-date" label={t('tr.rec_date')} type="date" bind:value={form.date} error={errors.date} />
		<Field id="rc-balance" label={t('tr.rec_balance', { currency: account.currency })} bind:value={form.balance} inputmode="decimal" dir="ltr" error={errors.statement_balance ? tc('tr.rec_err', errors.statement_balance) : undefined} hint={account.kind === 'card' ? t('tr.rec_card_hint') : undefined} />
		<div class="go"><button type="submit" class="btn" disabled={busy}><Icon name="refresh" size={16} />{t('tr.rec_check')}</button></div>
	</form>
	{#if errors.account}<div class="alert warn" role="alert">{tc('tr.rec_err', errors.account)}</div>{/if}

	{#if preview}
		<section class="card-inner stack tight">
			<div class="row between"><span>{t('tr.rec_statement')}</span><span class="num strong">{money(preview.statement_balance, account.currency)}</span></div>
			{#if items(preview.unmatched).length}
				<span class="label">{t('tr.rec_unmatched')}</span>
				<ul class="list items">
					{#each items(preview.unmatched) as i, n (n)}
						<li class="row between small"><span class="ellipsis" dir="auto">{date(i.date)} · {i.description} <span class="badge">{tc('bank.status', i.kind)}</span></span><span class="num">{money(String(-Number(i.amount)), account.currency)}</span></li>
					{/each}
				</ul>
			{/if}
			{#if items(preview.outstanding).length}
				<span class="label">{t('tr.rec_outstanding')}</span>
				<ul class="list items">
					{#each items(preview.outstanding) as i, n (n)}
						<li class="row between small"><span class="ellipsis" dir="auto">{date(i.date)} · {i.reference ? `${i.reference} · ` : ''}{i.description}</span><span class="num">{money(i.amount, account.currency)}</span></li>
					{/each}
				</ul>
			{/if}
			<div class="row between"><span>{t('tr.rec_ledger', { code: preview.code })}</span><span class="num strong">{money(preview.ledger_balance, account.currency)}</span></div>
			<div class="row between total" class:ok={Number(preview.difference) === 0} class:bad={Number(preview.difference) !== 0}>
				<span>{t('tr.rec_difference')}</span><span class="num strong">{money(preview.difference, account.currency)}</span>
			</div>
			{#if preview.start}<span class="small muted">{t('tr.rec_start', { date: date(preview.start) })}</span>{/if}
			{#if canWrite()}
				<div class="row end">
					<button class="btn primary" disabled={busy || !preview.preview_hash || Number(preview.difference) !== 0} onclick={signOff}><Icon name="check" size={16} />{t('tr.rec_sign')}</button>
				</div>
			{/if}
		</section>
	{/if}

	<section class="stack tight">
		<h3>{t('tr.rec_saved')}</h3>
		{#if error}
			<p class="small err" role="alert">{error}</p>
		{:else if !saved.length}
			<p class="muted small">{t('tr.rec_none')}</p>
		{:else}
			<ul class="list">
				{#each saved as r (r.id)}
					<li class="row saved">
						<span class="grow stack tight">
							<span class="strong">{t('tr.rec_as_at', { date: date(r.date) })} · {money(r.statement_balance, account.currency)}</span>
							<span class="small muted">{r.by ? t('tr.rec_by', { name: r.by, at: dateTime(r.at ?? '') }) : ''}{#if r.reopened_by}{' · '}{t('tr.rec_reopened_by', { name: r.reopened_by })}{/if}</span>
						</span>
						<span class="badge {r.status === 'locked' ? 'ok' : ''}">{tc('tr.rec_status', r.status ?? '')}</span>
						<button class="btn sm ghost" onclick={() => download(r, 'pdf')}>PDF</button>
						<button class="btn sm ghost" onclick={() => download(r, 'xlsx')}>XLSX</button>
						{#if isOwner() && r.status === 'locked'}<button class="btn sm ghost danger" onclick={() => reopen(r)}>{t('tr.rec_reopen')}</button>{/if}
					</li>
				{/each}
			</ul>
		{/if}
	</section>
</div>

<style>
	.head {
		align-items: end;
	}
	.go {
		padding-block-end: 4px;
	}
	.card-inner {
		padding: var(--s2);
		border-radius: var(--radius);
		background: var(--surface-2);
	}
	.items li {
		padding: 4px 0;
		gap: 12px;
		flex-wrap: nowrap;
	}
	.ellipsis {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		min-width: 0;
	}
	.total {
		padding-block-start: 8px;
		border-block-start: 1px solid var(--border);
	}
	.ok {
		color: var(--ok);
	}
	.bad {
		color: var(--danger);
	}
	.saved {
		gap: 8px;
		padding: 8px 0;
	}
	.err {
		color: var(--danger);
	}
</style>
