<script lang="ts">
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import type { EinvoiceStatus } from '#lib/types.ts';

	let {
		status,
		payment,
		overdue = false,
		einvoice,
		kind = 'invoice',
		debitNote = false
	}: {
		status: 'draft' | 'issued';
		payment: 'unpaid' | 'partial' | 'paid';
		overdue?: boolean;
		einvoice?: EinvoiceStatus;
		kind?: 'invoice' | 'credit_note';
		debitNote?: boolean;
	} = $props();

	const einvClass: Record<EinvoiceStatus, string> = {
		not_sent: '',
		submitted: 'info',
		accepted: 'ok',
		rejected: 'danger',
		failed: 'danger'
	};
</script>

<span class="row badges">
	{#if debitNote}<span class="badge info">{t('dn.badge')}</span>{/if}
	{#if status === 'draft'}
		<span class="badge">{t('status.draft')}</span>
	{:else}
		{#if kind === 'invoice'}
			{#if overdue && payment !== 'paid'}
				<span class="badge danger">{t('inv.overdue')}</span>
			{:else}
				<span class="badge {payment === 'paid' ? 'ok' : payment === 'partial' ? 'warn' : ''}">{tc('pay', payment)}</span>
			{/if}
		{:else}
			<span class="badge {payment === 'paid' ? '' : 'accent'}">{tc('cr.state', payment)}</span>
		{/if}
		{#if einvoice && einvoice !== 'not_sent'}
			<span class="badge {einvClass[einvoice]}">{tc('einv', einvoice)}</span>
		{/if}
	{/if}
</span>

<style>
	.badges {
		gap: 4px;
	}
</style>
