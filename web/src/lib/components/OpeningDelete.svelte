<script lang="ts">
	// Deletes an invoice or a bill brought over wrongly with the opening balances, so that the import can bring the right one
	// (docs/MIGRATION.md "Correcting what was brought over"). Owners and admins, with a reason.
	import { post } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import Icon from './Icon.svelte';

	let { cid, doc, ondeleted }: { cid: string; doc: { id: string; updated_at: string }; ondeleted: () => unknown } = $props();
	let busy = $state(false);

	async function remove() {
		const reason = await ask({ title: t('ob.delete_title'), body: t('ob.delete_body'), confirm: t('common.delete'), danger: true, reason: t('ob.reason') });
		if (typeof reason !== 'string') return;
		busy = true;
		try {
			await post(`/api/companies/${cid}/opening-items/${doc.id}/delete`, { reason, updated_at: doc.updated_at });
			toast(t('ob.deleted'));
			ondeleted();
		} catch (e) {
			toastError(e);
		} finally {
			busy = false;
		}
	}
</script>

{#if isAdmin()}
	<div class="card row between wrap no-print">
		<span class="small muted grow">{t('ob.delete_hint')}</span>
		<button class="btn sm ghost danger" type="button" onclick={remove} disabled={busy}><Icon name="trash" size={16} />{t('common.delete')}</button>
	</div>
{/if}
