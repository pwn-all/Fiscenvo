<script lang="ts">
	// Chart of accounts with balances, where the statements show each account (its sub-type), custom accounts and the
	// accounting basis (admins).
	import { post, put } from '#lib/api.ts';
	import { fieldErrors, isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { money } from '#lib/format.ts';
	import { SUBTYPES, accountName, type Account, type AccountType, type Basis } from '#lib/ledger.ts';
	import Field from '#lib/components/Field.svelte';

	let {
		cid,
		accounts,
		basis,
		limit,
		mode,
		onchange
	}: { cid: string; accounts: Account[]; basis: Basis; limit: number; mode: 'chart' | 'settings'; onchange: () => void } = $props();
	const base = $derived(`/api/companies/${cid}/ledger`);
	const TYPES: AccountType[] = ['asset', 'liability', 'equity', 'income', 'expense'];

	let chosen = $state<Basis | null>(null);
	const selected = $derived(chosen ?? basis);
	let account = $state({ code: '', name: '', type: 'expense' as AccountType });
	let errors = $state<Record<string, string>>({});

	async function saveBasis() {
		try {
			await put(`${base}/settings`, { basis: selected });
			toast(t('lg.settings_saved'));
			chosen = null;
			onchange();
		} catch (e) {
			toastError(e);
		}
	}

	// Where the statements show an account (B114): current or not, cash, finance costs, investing income…
	async function classify(a: Account, subtype: string) {
		try {
			await put(`${base}/accounts/${a.code}`, { subtype });
			toast(t('st.classified'));
			onchange();
		} catch (e) {
			toastError(e);
		}
	}

	let busy = $state(false);
	async function addAccount(e: SubmitEvent) {
		e.preventDefault();
		errors = {};
		if (busy) return;
		busy = true;
		try {
			await post(`${base}/accounts`, account);
			toast(t('lg.account_added'));
			account = { code: '', name: '', type: 'expense' };
			onchange();
		} catch (err) {
			errors = fieldErrors(err);
			toastError(err);
		} finally {
			busy = false;
		}
	}
</script>

<div class="stack loose">
	{#if mode === 'settings'}
	<section class="card stack">
		<h2>{t('lg.basis')}</h2>
		<fieldset class="stack tight" disabled={!isAdmin()}>
			{#each ['accrual', 'cash'] as const as b (b)}
				<label class="check option">
					<input type="radio" name="lg-basis" value={b} checked={selected === b} onchange={() => (chosen = b)} />
					<span class="stack tiny"><span class="strong">{t(`lg.basis.${b}`)}</span><span class="small muted">{t(`lg.basis.${b}_hint`, { limit: money(String(limit)) })}</span></span>
				</label>
			{/each}
		</fieldset>
		{#if isAdmin() && chosen && chosen !== basis}<div class="row end"><button class="btn primary" onclick={saveBasis}>{t('common.save')}</button></div>{/if}
		<p class="small muted">{t('lg.basis.note')}</p>
	</section>
	{:else}

	<section class="card flush">
		<p class="small muted pad">{t('st.subtype_hint')}</p>
		<div class="table-wrap">
			<table class="table">
				<thead><tr><th>{t('lg.code')}</th><th>{t('lg.account')}</th><th>{t('lg.type')}</th><th>{t('st.classification')}</th><th class="num">{t('lg.balance')}</th></tr></thead>
				<tbody>
					{#each accounts as a (a.code)}
						<tr>
							<td class="code">{a.code}</td>
							<td>{accountName(a)} {#if a.custom}<span class="badge info">{t('lg.custom')}</span>{/if}</td>
							<td class="muted">{t(`lg.type.${a.type}`)}</td>
							<td>
								{#if isAdmin()}
									<select class="sub" aria-label="{t('st.classification')} {a.code}" value={a.subtype} onchange={(e) => classify(a, e.currentTarget.value)}>
										{#each SUBTYPES[a.type] as x (x)}<option value={x}>{tc('st.subtype', x)}</option>{/each}
									</select>
								{:else}
									<span class="muted">{tc('st.subtype', a.subtype)}</span>
								{/if}
							</td>
							<td class="num">{Number(a.balance) ? money(a.balance) : ''}</td>
						</tr>
					{/each}
				</tbody>
			</table>
		</div>
	</section>

	{#if isAdmin()}
		<form class="card stack" onsubmit={addAccount} novalidate>
			<h2>{t('lg.add_account')}</h2>
			<div class="grid c3">
				<Field id="acc-code" label={t('lg.code')} bind:value={account.code} inputmode="numeric" dir="ltr" maxlength={4} hint={t('lg.code_hint')} error={errors.code} />
				<Field id="acc-name" label={t('lg.account')} bind:value={account.name} error={errors.name} />
				<Field id="acc-type" label={t('lg.type')} bind:value={account.type} options={TYPES.map((x) => ({ value: x, label: t(`lg.type.${x}`) }))} error={errors.type} />
			</div>
			<div class="row end"><button class="btn primary" disabled={busy}>{t('lg.add_account')}</button></div>
		</form>
	{/if}
	{/if}
</div>

<style>
	.option {
		align-items: flex-start;
		padding: 12px 14px;
		border-radius: var(--radius);
		background: var(--surface-2);
	}
	.option input {
		margin-block-start: 3px;
	}
	.stack.tiny {
		gap: 2px;
	}
	.code {
		font-variant-numeric: tabular-nums;
		color: var(--muted);
	}
	select.sub {
		min-inline-size: 11rem;
		padding-block: 4px;
	}
	.pad {
		padding: var(--s3) var(--s3) var(--s2);
		margin: 0;
	}
</style>
