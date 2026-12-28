<script lang="ts">
	// The dashboard's bank card (docs/BANK.md "Balances and totals"): every account in use with its balance, and the total
	// in AED. The books' figure shows only where it differs, so an account that is reconciled has nothing to explain.
	// `compact`: the totals alone, above the Bank page's own list of accounts.
	import { t } from '#lib/i18n/index.svelte.ts';
	import { date, isolated, money } from '#lib/format.ts';
	import { equalDecimals } from '#lib/calc.ts';
	import type { BankBalances } from '#lib/bank.ts';
	import Amount from './Amount.svelte';
	import Icon, { type IconName } from './Icon.svelte';

	let { cid, data, compact = false }: { cid: string; data: BankBalances; compact?: boolean } = $props();

	const ICONS: Record<string, IconName> = { bank: 'bank', cash: 'wallet', clearing: 'repeat', card: 'receipt' };
	// Not in a bank: floats, payment providers, and cards, whose negative balance is shown as what is owed.
	const OTHER = ['cash', 'clearing', 'card'] as const;
	const accounts = $derived((['bank', ...OTHER] as const).flatMap((k) => data.accounts.filter((a) => a.kind === k)));
	const others = $derived(OTHER.filter((k) => data.accounts.some((a) => a.kind === k)));
	const owed = (kind: string, value: string) => (kind === 'card' ? String(-Number(value)) : value);
	const unmatched = $derived(data.accounts.reduce((n, a) => n + a.unmatched, 0));
</script>

{#snippet sums()}
	<div class="sums">
		<div class="stack tiny">
			<span class="total"><Amount value={data.totals.bank} animate /></span>
			<span class="small muted">{t('dash.bank_total')}</span>
			{#if data.books && !equalDecimals(data.books.bank, data.totals.bank)}
				<span class="small muted">{t('dash.bank_books', { amount: money(data.books.bank) })}</span>
			{/if}
		</div>
		<div class="row chips">
			{#each others as k (k)}<span class="chip">{t(`dash.bank_${k}`, { amount: money(owed(k, data.totals[k])) })}</span>{/each}
			{#if unmatched}<span class="chip warn">{t('bank.to_reconcile', { n: unmatched })}</span>{/if}
		</div>
	</div>
{/snippet}

{#if compact}
	<section class="card compact" aria-label={t('dash.bank')}>{@render sums()}</section>
{:else}
	<section class="card bank rise" style="--i: 3" aria-labelledby="dash-bank">
		<div class="card-top">
			<h2 id="dash-bank">{t('dash.bank')}</h2>
			<a class="go" href="/c/{cid}/bank" aria-label={t('dash.bank_open')}><Icon name="arrow" size={18} /></a>
		</div>
		{#if !accounts.length && !data.unassigned}
			<p class="muted">{t('bank.no_accounts')}. {t('bank.no_accounts_sub')}</p>
			<a class="btn start" href="/c/{cid}/bank"><Icon name="plus" size={18} />{t('bank.add_account')}</a>
		{:else}
			{@render sums()}
			<ul class="accounts">
				{#each accounts as a (a.id)}
					<li>
						<a href="/c/{cid}/bank?account={a.id}">
							<span class="icon"><Icon name={ICONS[a.kind]!} size={18} /></span>
							<span class="stack tiny grow">
								<span class="name">{a.name}</span>
								<span class="small muted">{[a.bank || null, a.iban ? `•••• ${a.iban.slice(-4)}` : null, a.unmatched ? t('bank.to_reconcile', { n: a.unmatched }) : a.from_books && a.kind !== 'cash' ? t('dash.bank_from_books') : a.last_date ? t('bank.last_line', { date: date(a.last_date) }) : a.kind === 'cash' ? null : t('dash.bank_no_statement')].filter((x) => x != null).map(isolated).join(' · ')}</span>
							</span>
							<span class="stack tiny figures">
								<span class="strong">{money(owed(a.kind, a.balance), a.currency)}</span>
								{#if a.kind === 'card'}<span class="small muted">{t('bank.card_owed')}</span>{/if}
								{#if a.currency !== 'AED'}<span class="small muted">≈ {money(owed(a.kind, a.balance_aed))}</span>{/if}
								{#if a.books && !equalDecimals(a.books, a.balance_aed)}<span class="small muted">{t('dash.bank_books', { amount: money(owed(a.kind, a.books)) })}</span>{/if}
							</span>
						</a>
					</li>
				{/each}
				{#if data.unassigned}
					<li>
						<a href="/c/{cid}/bank">
							<span class="icon"><Icon name="alert" size={18} /></span>
							<span class="stack tiny grow">
								<span class="name">{t('dash.bank_unassigned')}</span>
								<span class="small muted">{t('dash.bank_unassigned_sub')}</span>
							</span>
							<span class="figures strong">{money(data.unassigned)}</span>
						</a>
					</li>
				{/if}
			</ul>
		{/if}
	</section>
{/if}

<style>
	.bank {
		grid-area: bank;
		display: flex;
		flex-direction: column;
		gap: var(--s2);
	}
	.compact {
		margin-block-end: var(--s2);
	}
	.card-top {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: var(--s1);
	}
	.card-top h2 {
		font-size: 1.25rem;
		font-weight: 450;
	}
	.stack.tiny {
		gap: 2px;
		min-width: 0;
	}
	.sums {
		display: flex;
		flex-wrap: wrap;
		align-items: flex-end;
		justify-content: space-between;
		gap: var(--s2);
	}
	.total {
		font-size: clamp(1.9rem, 1.3rem + 1.6vw, 2.8rem);
		line-height: 1.1;
	}
	.chips {
		flex-wrap: wrap;
	}
	.chip {
		display: inline-flex;
		align-items: center;
		min-height: 30px;
		padding: 4px 12px;
		border-radius: 999px;
		background: var(--surface-2);
		font-size: 0.8rem;
		font-weight: 500;
	}
	.chip.warn {
		background: var(--warn-soft);
		color: var(--warn);
	}
	.accounts {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(min(300px, 100%), 1fr));
		gap: 0 var(--s4);
		margin: 0;
		padding: 0;
		list-style: none;
	}
	.accounts a {
		display: flex;
		align-items: center;
		gap: 12px;
		height: 100%;
		padding: 12px 0;
		border-block-start: 1px solid var(--border);
		color: inherit;
		text-decoration: none;
	}
	.accounts a:hover .name:first-child {
		text-decoration: underline;
	}
	.icon {
		display: grid;
		place-items: center;
		width: 40px;
		height: 40px;
		flex: none;
		border-radius: 14px;
		background: var(--surface-2);
	}
	.name {
		overflow-wrap: anywhere;
	}
	.figures {
		flex: none;
		text-align: end;
		white-space: nowrap;
	}
	.start {
		align-self: flex-start;
	}
	@media (max-width: 639px) {
		.bank {
			padding: var(--s2) 0;
			border: 0;
			border-radius: 0;
			background: none;
			box-shadow: none;
		}
		.card-top h2 {
			font-size: 1.05rem;
		}
	}
</style>
