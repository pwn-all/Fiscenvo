<script lang="ts">
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import type { EinvoiceEnv, EinvoiceStatus, InvoiceKind } from '#lib/types.ts';

	let {
		status,
		payment,
		overdue = false,
		einvoice,
		einvoiceEnv = 'live',
		kind = 'invoice',
		debitNote = false,
		creditNote = false,
		deemed = false,
		einvoiceLate = false,
		excluded = null
	}: {
		status: 'draft' | 'issued';
		payment: 'unpaid' | 'partial' | 'paid' | 'written_off';
		overdue?: boolean;
		einvoice?: EinvoiceStatus;
		/** A sandbox or test transmission is not a real one: said next to its status. */
		einvoiceEnv?: EinvoiceEnv;
		kind?: InvoiceKind;
		debitNote?: boolean;
		/** A self-billed document that is a credit note. */
		creditNote?: boolean;
		/** A deemed supply: nothing is paid, so no payment state. */
		deemed?: boolean;
		/** Past the day to issue and transmit it, not transmitted; or excluded from e-invoicing (MD 243/2025 Art. 4). */
		einvoiceLate?: boolean;
		excluded?: string | null;
	} = $props();

	const einvClass: Record<EinvoiceStatus, string> = {
		not_sent: '',
		queued: 'warn',
		submitted: 'info',
		accepted: 'ok',
		rejected: 'danger',
		failed: 'danger'
	};
</script>

<span class="row badges">
	{#if debitNote}<span class="badge info">{t('dn.badge')}</span>{/if}
	{#if kind === 'self_billed'}<span class="badge info">{creditNote ? t('sb.credit_title') : t('sb.tab')}</span>{/if}
	{#if status === 'draft'}
		<span class="badge">{t('status.draft')}</span>
	{:else}
		{#if kind === 'self_billed' || deemed}
			<!-- A purchase: paid through the expense it was booked as; a deemed supply: nobody pays it. -->
		{:else if kind === 'invoice'}
			{#if overdue && payment !== 'paid' && payment !== 'written_off'}
				<span class="badge danger">{t('inv.overdue')}</span>
			{:else}
				<span class="badge {payment === 'paid' ? 'ok' : payment === 'partial' || payment === 'written_off' ? 'warn' : ''}">{tc('pay', payment)}</span>
			{/if}
		{:else}
			<span class="badge {payment === 'paid' ? '' : 'accent'}">{tc('cr.state', payment)}</span>
		{/if}
		{#if einvoice && einvoice !== 'not_sent'}
			<span class="badge {einvClass[einvoice]}">{tc('einv', einvoice)}</span>
			{#if einvoiceEnv !== 'live' && einvoice !== 'queued'}<span class="badge warn">{tc('einv.env', einvoiceEnv)}</span>{/if}
		{/if}
		{#if einvoiceLate}<span class="badge danger">{t('mnd.late')}</span>{/if}
		{#if excluded}<span class="badge" title={tc('mnd.excl', excluded)}>{t('mnd.excluded')}</span>{/if}
	{/if}
</span>

<style>
	.badges {
		gap: 4px;
	}
</style>
