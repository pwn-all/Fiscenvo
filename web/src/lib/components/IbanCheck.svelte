<script lang="ts">
	// "Verify with your bank" (docs/BANK-CONNECTORS.md "IBAN verification"): the company's bank connection checks a UAE
	// IBAN of a supplier (FTA Decision 13/2026 Art. 3(4)) or of an employee (before the WPS file) and the account title
	// it belongs to. Shown only where a bank connection offers it or an earlier answer exists; a mismatch warns, nothing
	// is blocked. The same question is answered from the last 24 hours without asking the bank again.
	import { untrack } from 'svelte';
	import { get, post } from '#lib/api.ts';
	import { errorText, toast, toastError } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { dateTime } from '#lib/format.ts';
	import { ibanOutcome, type IbanCheck, type IbanState } from '#lib/suppliers.ts';
	import Icon from './Icon.svelte';

	let {
		cid,
		path,
		id,
		write,
		last = $bindable(null)
	}: { cid: string; path: 'suppliers' | 'employees'; id: string; write: boolean; last?: IbanCheck | null } = $props();

	let data = $state<IbanState | null>(null);
	let error = $state('');
	let busy = $state(false);
	const url = $derived(`/api/companies/${cid}/${path}/${id}/iban-check`);

	$effect(() => {
		const u = url;
		untrack(async () => {
			try {
				data = await get<IbanState>(u);
				last = data.last;
			} catch (e) {
				error = errorText(e);
			}
		});
	});

	async function verify() {
		busy = true;
		try {
			const c = await post<IbanCheck & { cached?: boolean }>(url);
			if (data) data.last = c;
			last = c;
			toast(t(c.cached ? 'ibc.cached' : 'ibc.done'));
		} catch (e) {
			// The bank turned the service off for this client: the button goes until tomorrow.
			if (data && (e as { error?: string }).error === 'bank_not_supported') data.available = false;
			toastError(e);
		} finally {
			busy = false;
		}
	}

	const outcome = $derived(data?.last ? ibanOutcome(data.last) : null);
</script>

{#if error}
	<p class="small err" role="alert">{error}</p>
{:else if data?.iban && (data.available || data.last)}
	<div class="stack tight box" aria-live="polite">
		<div class="row between wrap">
			<span class="row strong small"><Icon name="bank" size={16} />{t('ibc.title')}</span>
			{#if write && data.available}
				<button type="button" class="btn sm" onclick={verify} disabled={busy}>{busy ? t('ibc.checking') : t('ibc.verify')}</button>
			{/if}
		</div>
		<p class="small muted mono"><bdi>{data.iban}</bdi></p>
		{#if data.last && outcome}
			<p class="row wrap">
				<span class="badge {outcome.tone}">{t(`ibc.result.${outcome.key}`)}</span>
				{#if data.last.sandbox}<span class="badge">{t('ibc.sandbox')}</span>{/if}
			</p>
			<dl class="answers small">
				{#if data.last.account_title}<dt>{t('ibc.account_title')}</dt><dd><bdi>{data.last.account_title}</bdi></dd>{/if}
				{#if data.last.bank_name}<dt>{t('ibc.bank')}</dt><dd>{data.last.bank_name}{data.last.bic ? ` · ${data.last.bic}` : ''}</dd>{/if}
				{#if data.last.reference}<dt>{t('ibc.reference')}</dt><dd class="mono"><bdi>{data.last.reference}</bdi></dd>{/if}
				<dt>{t('ibc.checked')}</dt><dd>{dateTime(data.last.checked_at)}{data.last.by_name ? ` · ${data.last.by_name}` : ''}</dd>
			</dl>
			{#if data.last.warn}<p class="alert warn small">{t(path === 'suppliers' ? 'ibc.warn_supplier' : 'ibc.warn_employee')}</p>{/if}
			{#if data.last.sandbox}<p class="small muted">{t('ibc.sandbox_note')}</p>{/if}
		{:else}
			<p class="small muted">{t(path === 'suppliers' ? 'ibc.hint_supplier' : 'ibc.hint_employee')}</p>
			{#if data.sandbox}<p class="small muted">{t('ibc.sandbox_note')}</p>{/if}
		{/if}
	</div>
{/if}

<style>
	.box {
		padding: var(--s2);
		border: 1px solid var(--border);
		border-radius: var(--radius, 12px);
	}
	.row.strong {
		gap: 6px;
		align-items: center;
	}
	.wrap {
		flex-wrap: wrap;
		gap: 6px;
	}
	.answers {
		display: grid;
		grid-template-columns: minmax(0, 1fr) minmax(0, 1.4fr);
		gap: 4px var(--s2);
		margin: 0;
	}
	.answers dt {
		color: var(--muted);
	}
	.answers dd {
		margin: 0;
		overflow-wrap: anywhere;
	}
	.err {
		color: var(--danger);
	}
</style>
