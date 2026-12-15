<script lang="ts">
	import { page } from '$app/state';
	import { goto } from '$app/navigation';
	import { post } from '#lib/api.ts';
	import { toast } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import type { InvoiceInput } from '#lib/types.ts';
	import type { Order } from '#lib/orders.ts';
	import InvoiceEditor from '#lib/components/InvoiceEditor.svelte';

	const cid = $derived(page.params.cid!);

	async function save(input: InvoiceInput) {
		const o = await post<Order>(`/api/companies/${cid}/sales-orders`, input);
		toast(t('so.saved'));
		await goto(`/c/${cid}/orders/${o.id}`);
	}
</script>

<svelte:head><title>{t('so.new')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<a href="/c/{cid}/orders" class="small"><span class="back-arrow">←</span> {t('so.title')}</a>
			<h1>{t('so.new')}</h1>
		</div>
	</div>
	<InvoiceEditor {cid} mode="order" onsave={save} />
</div>
