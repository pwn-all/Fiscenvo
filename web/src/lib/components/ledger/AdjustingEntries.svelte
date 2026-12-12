<script lang="ts">
	// "Corrections by adjusting entries only" (docs/LEDGER.md "Corrections by adjusting entries"): an owner or admin
	// switches it; the server checks the role again and keeps the change in the history and the audit log.
	import { put } from '#lib/api.ts';
	import { isAdmin, level, toast, toastError } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';

	let { cid, on, onchange }: { cid: string; on: boolean; onchange: () => void } = $props();
	let busy = $state(false);

	async function toggle(e: Event) {
		const box = e.currentTarget as HTMLInputElement;
		busy = true;
		try {
			await put(`/api/companies/${cid}/ledger/settings`, { adjusting_entries_only: box.checked });
			toast(box.checked ? t('lg.adjusting.saved_on') : t('lg.adjusting.saved_off'));
			onchange();
		} catch (err) {
			box.checked = on;
			toastError(err);
		} finally {
			busy = false;
		}
	}
</script>

<section class="card stack">
	<div class="row between">
		<h2>{t('lg.adjusting.title')}</h2>
		<span class="badge {on ? 'ok' : ''}">{on ? t('lg.adjusting.state_on') : t('lg.adjusting.state_off')}</span>
	</div>
	<p class="small muted">{t('lg.adjusting.intro')}</p>
	{#if isAdmin() && level('accounting') === 'full'}
		<label class="check"><input type="checkbox" checked={on} disabled={busy} onchange={toggle} /><span>{t('lg.adjusting.label')}</span></label>
	{/if}
	<p class="small muted">{t('lg.adjusting.recommended')}</p>
</section>
