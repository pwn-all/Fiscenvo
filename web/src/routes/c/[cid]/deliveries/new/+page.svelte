<script lang="ts">
	import { page } from '$app/state';
	import { goto } from '$app/navigation';
	import { post } from '#lib/api.ts';
	import { toast } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import type { Delivery } from '#lib/orders.ts';
	import DeliveryForm from '#lib/components/DeliveryForm.svelte';

	const cid = $derived(page.params.cid!);

	async function save(body: object) {
		const d = await post<Delivery>(`/api/companies/${cid}/delivery-notes`, body);
		toast(t('dlv.created_toast'));
		await goto(`/c/${cid}/deliveries/${d.id}`);
	}
</script>

<svelte:head><title>{t('dlv.new')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<a href="/c/{cid}/deliveries" class="small"><span class="back-arrow">←</span> {t('dlv.title')}</a>
			<h1>{t('dlv.new')}</h1>
			<p class="muted small">{t('dlv.new_intro')}</p>
		</div>
	</div>
	<DeliveryForm {cid} onsave={save} />
</div>
