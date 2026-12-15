<script lang="ts">
	// Settings → E-invoicing, "Registration at A-Cube" (docs/E-INVOICING.md "A-Cube"): the company as A-Cube has it
	// registered (its legal entity: onboarding status, the registry data it took from EmaraTax, the Peppol capabilities
	// it publishes), read on request as it calls A-Cube; an admin can have the capabilities published again.
	import { get, post } from '#lib/api.ts';
	import { isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { dateTime } from '#lib/format.ts';
	import Icon from './Icon.svelte';

	type Reg = {
		found: boolean;
		status?: string | null;
		enabled?: boolean | null;
		name_en?: string | null;
		vat_trn?: string | null;
		capabilities?: string[];
		smp_sync_at?: string | null;
		differs?: string[];
	};
	let { cid }: { cid: string } = $props();
	let reg = $state<Reg | null>(null);
	let busy = $state<'' | 'read' | 'sync'>('');
	const path = $derived(`/api/companies/${cid}/einvoicing/registration`);

	async function run(kind: 'read' | 'sync') {
		busy = kind;
		try {
			const r = kind === 'read' ? await get<{ registration: Reg | null }>(path) : await post<{ registration: Reg | null }>(`${path}/sync`);
			reg = r.registration ?? { found: false };
			if (kind === 'sync') toast(t('asp.reg.synced'));
		} catch (e) {
			toastError(e);
		} finally {
			busy = '';
		}
	}
</script>

<section class="card stack">
	<div class="stack tight">
		<h2>{t('asp.reg.title')}</h2>
		<p class="small muted">{t('asp.reg.intro')}</p>
	</div>
	{#if reg && !reg.found}
		<div class="alert warn" role="status">{t('asp.reg.not_found')}</div>
	{:else if reg}
		<dl class="facts">
			<dt>{t('asp.reg.status')}</dt>
			<dd><span class="badge {reg.status === 'Active' && reg.enabled ? 'ok' : 'warn'}">{tc('asp.reg.state', reg.status ?? '')}</span></dd>
			{#if reg.name_en}<dt>{t('asp.reg.name')}</dt><dd>{reg.name_en}</dd>{/if}
			{#if reg.vat_trn}<dt>{t('asp.reg.trn')}</dt><dd class="mono" dir="ltr">{reg.vat_trn}</dd>{/if}
			<dt>{t('asp.reg.capabilities')}</dt>
			<dd>{#each reg.capabilities ?? [] as c (c)}<span class="badge tag" dir="ltr">{c}</span>{:else}<span class="muted">{t('asp.reg.none')}</span>{/each}</dd>
			<dt>{t('asp.reg.published')}</dt>
			<dd>{reg.smp_sync_at ? dateTime(reg.smp_sync_at) : t('asp.reg.never')}</dd>
		</dl>
		{#if reg.differs?.length}
			<div class="alert warn" role="status">{t('asp.reg.differs', { fields: reg.differs.map((f) => tc('asp.reg.field', f)).join(', ') })}</div>
		{/if}
	{/if}
	<div class="row">
		<button type="button" class="btn" onclick={() => run('read')} disabled={!!busy}><Icon name="refresh" size={18} />{busy === 'read' ? t('common.loading') : t('asp.reg.check')}</button>
		{#if isAdmin() && reg?.found}
			<button type="button" class="btn" onclick={() => run('sync')} disabled={!!busy}>{busy === 'sync' ? t('common.loading') : t('asp.reg.sync')}</button>
		{/if}
	</div>
</section>

<style>
	.facts {
		display: grid;
		grid-template-columns: max-content 1fr;
		gap: var(--s1) var(--s3);
		margin: 0;
	}
	.facts dd {
		margin: 0;
		display: flex;
		flex-wrap: wrap;
		gap: var(--s1);
		min-width: 0;
		overflow-wrap: anywhere;
	}
</style>
