<script lang="ts">
	// Settings → Tax, "VAT group return" (docs/TAX-FILING.md "VAT groups"): a member's owner lets the representative
	// prepare the group's return and FAF without an owner of this company signed in. Shown to a member only.
	import { onMount } from 'svelte';
	import { get, put } from '#lib/api.ts';
	import { isOwner, toast, toastError } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';

	type Grant = { available: boolean; on: boolean; member: boolean };
	let { cid }: { cid: string } = $props();
	let grant = $state<Grant | null>(null);
	let busy = $state(false);
	const path = $derived(`/api/companies/${cid}/vat-group/grant`);

	onMount(async () => {
		try {
			grant = await get<Grant>(path);
		} catch {
			grant = null; // not reachable for this member: nothing to show
		}
	});

	/** `box`: the switch, set back to what is saved when the change is refused. */
	async function save(box: HTMLInputElement) {
		const on = box.checked;
		busy = true;
		try {
			grant = await put<Grant>(path, { on });
			toast(t(on ? 'vg.grant_on' : 'vg.grant_off'));
		} catch (e) {
			if (grant) box.checked = grant.on;
			toastError(e);
		} finally {
			busy = false;
		}
	}
</script>

{#if grant && (grant.member || grant.on)}
	<section class="card stack">
		<div class="stack tight">
			<h2>{t('vg.grant_title')}</h2>
			<p class="small muted">{t('vg.grant_intro')}</p>
		</div>
		{#if !grant.available}
			<div class="alert warn" role="status">{t('vg.grant_unavailable')}</div>
		{:else}
			<label class="check top">
				<input type="checkbox" checked={grant.on} disabled={!isOwner() || busy} onchange={(e) => save(e.currentTarget)} aria-describedby="vg-grant-hint" />
				<span class="stack tight">
					<span>{t('vg.grant_switch')}</span>
					<span id="vg-grant-hint" class="small muted">{t('vg.grant_hint')}</span>
				</span>
			</label>
			{#if !isOwner()}<p class="small muted">{t('vg.grant_owner_only')}</p>{/if}
		{/if}
	</section>
{/if}

<style>
	.top {
		align-items: flex-start;
	}
</style>
