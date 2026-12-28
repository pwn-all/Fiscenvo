<script lang="ts">
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { get, put } from '#lib/api.ts';
	import { errorText, isAdmin, toast } from '#lib/state.svelte.ts';
	import { overCredit } from '#lib/overcredit.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import type { Invoice, InvoiceInput } from '#lib/types.ts';
	import type { Order } from '#lib/orders.ts';
	import InvoiceEditor from '#lib/components/InvoiceEditor.svelte';

	const cid = $derived(page.params.cid!);
	const id = $derived(page.params.id!);
	let order = $state<Order | null>(null);
	let error = $state('');

	async function load() {
		order = await get<Order>(`/api/companies/${cid}/sales-orders/${id}`);
	}
	$effect(() => {
		void [cid, id];
		untrack(() => load().catch((e) => (error = errorText(e))));
	});

	// The server allows edits while draft, or confirmed with nothing delivered or invoiced yet.
	const editable = $derived(
		!!order && (order.status === 'draft' || (order.status === 'confirmed' && !order.deliveries.some((d) => d.status !== 'cancelled') && !order.invoices.some((i) => !i.deposit)))
	);

	async function save(input: InvoiceInput) {
		// A confirmed order raised past the customer's credit limit or hold: an owner or admin may go ahead with a reason.
		const prompt = { title: t('rcv.override_title'), reason: t('rcv.override_reason'), confirm: t('common.confirm') };
		const path = `/api/companies/${cid}/sales-orders/${id}`;
		if (!(await overCredit((reason) => put<Order>(path, { ...input, updated_at: order?.updated_at, credit_override_reason: reason }), isAdmin(), prompt))) return undefined;
		toast(t('so.saved'));
		return `/c/${cid}/orders/${id}`;
	}
</script>

<svelte:head><title>{t('so.edit')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<a href="/c/{cid}/orders/{id}" class="small"><span class="back-arrow">←</span> {order?.number ?? t('so.title')}</a>
			<h1>{t('so.edit')}</h1>
		</div>
	</div>
	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !order}
		<div class="skeleton" style="height: 320px"></div>
	{:else if !editable}
		<div class="alert warn">{t('so.locked')}</div>
	{:else}
		{#key order.updated_at}<InvoiceEditor {cid} invoice={order as unknown as Invoice} mode="order" onsave={save} onreload={load} />{/key}
	{/if}
</div>
