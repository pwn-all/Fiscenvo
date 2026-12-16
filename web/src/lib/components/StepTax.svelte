<script lang="ts">
	import { untrack } from 'svelte';
	import { get } from '#lib/api.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { isLei, isTrn } from '#lib/validators.ts';
	import { allowed } from '#lib/state.svelte.ts';
	import type { CompanyProfile } from '#lib/types.ts';
	import Field from './Field.svelte';

	let { profile = $bindable(), errors = {} }: { profile: CompanyProfile; errors?: Record<string, string> } = $props();

	type Gleif = { lei: string; legal_name: string; status: string; country: string; registration_status: string };
	let gleif = $state<Gleif | null>(null);
	let gleifState = $state<'idle' | 'busy' | 'missing'>('idle');

	// TIN mirrors the first 10 TRN digits until the user types their own; a VAT group member's VAT TRN is the group's,
	// so its TIN comes from its own Corporate Tax TRN (MoF Mandatory Fields v1.1 §2).
	let derivedTin = untrack(() => profile.trn?.slice(0, 10) ?? '');
	function onTrn() {
		profile.trn = (profile.trn ?? '').replace(/\D/g, '');
		profile.ct_trn = profile.ct_trn?.replace(/\D/g, '');
		if (!profile.tin || profile.tin === derivedTin) {
			const ct = /^\d{15}$/.test(profile.ct_trn ?? '') ? profile.ct_trn : undefined;
			const from = ct ?? (profile.vat_group || !isTrn(profile.trn) ? undefined : profile.trn);
			derivedTin = from?.slice(0, 10) ?? '';
			profile.tin = derivedTin;
		}
	}

	async function verifyLei() {
		const lei = (profile.lei ?? '').trim().toUpperCase();
		profile.lei = lei;
		if (!isLei(lei)) return;
		gleifState = 'busy';
		gleif = null;
		try {
			gleif = await get<Gleif>(`/api/lookup/lei/${encodeURIComponent(lei)}`);
			gleifState = 'idle';
		} catch {
			gleifState = 'missing';
		}
	}

	const mismatch = $derived(
		!!gleif && gleif.legal_name.trim().toLowerCase() !== profile.legal_name.trim().toLowerCase()
	);
</script>

<div class="stack">
	<label class="check">
		<input type="checkbox" bind:checked={profile.vat_registered} />
		<span>{t('f.vat_registered')}</span>
	</label>
	{#if !profile.vat_registered}
		<Field id="co-vat_expected_on" type="date" optional label={t('reg.grounds')} hint={t('reg.grounds_hint')}
			bind:value={profile.vat_expected_on} error={errors.vat_expected_on} />
	{/if}
	<label class="check">
		<input type="checkbox" bind:checked={profile.vat_group} onchange={onTrn} />
		<span>{t('mnd.vat_group')}</span>
	</label>
	<div class="grid c2">
		<Field
			id="co-trn"
			label={t('f.trn')}
			bind:value={profile.trn}
			optional={!profile.vat_registered}
			inputmode="numeric"
			maxlength={15}
			dir="ltr"
			hint={t('h.trn')}
			error={errors.trn}
			oninput={onTrn}
		/>
		<Field
			id="co-tin"
			label={t('f.tin')}
			bind:value={profile.tin}
			optional={!profile.vat_group}
			inputmode="numeric"
			maxlength={10}
			dir="ltr"
			hint={profile.vat_group ? t('mnd.tin_group_hint') : t('h.tin')}
			error={errors.tin}
		/>
		<Field id="co-ct_trn" label={t('f.ct_trn')} bind:value={profile.ct_trn} optional inputmode="numeric" maxlength={15} dir="ltr" hint={t('h.ct_trn')} error={errors.ct_trn} oninput={onTrn} />
		<Field id="co-duns" label={t('f.duns')} bind:value={profile.duns} optional inputmode="numeric" maxlength={9} dir="ltr" hint={t('h.duns')} error={errors.duns} />
		<div class="span2 stack tight">
			<div class="lei">
				<div class="grow">
					<Field id="co-lei" label={t('f.lei')} bind:value={profile.lei} optional maxlength={20} dir="ltr" hint={t('h.lei')} error={errors.lei} oninput={() => (gleif = null)} />
				</div>
				{#if allowed('gleif')}
					<button type="button" class="btn" onclick={verifyLei} disabled={!isLei((profile.lei ?? '').toUpperCase()) || gleifState === 'busy'}>
						{gleifState === 'busy' ? t('lei.verifying') : t('lei.verify')}
					</button>
				{/if}
			</div>
			<div aria-live="polite">
				{#if !allowed('gleif')}
					<p class="small muted">{t('res.lei_off')}</p>
				{:else if gleif}
					<div class="alert {mismatch ? 'warn' : 'ok'} stack tight">
						<span>{t('lei.found', { name: gleif.legal_name, country: gleif.country, status: gleif.status })}</span>
						{#if mismatch}
							<span>{t('lei.mismatch')}</span>
							<div><button type="button" class="btn sm" onclick={() => (profile.legal_name = gleif!.legal_name)}>{t('lei.use_name')}</button></div>
						{/if}
					</div>
				{:else if gleifState === 'missing'}
					<div class="alert danger">{t('lei.not_found')}</div>
				{/if}
			</div>
		</div>
	</div>
	<Field id="co-designated_zone" label={t('dz.company_zone')} bind:value={profile.designated_zone} optional maxlength={100} hint={t('dz.company_zone_hint')} error={errors.designated_zone} />
	<details class="agent" open={!!(profile.tax_agency_name || profile.tax_agent_name)}>
		<summary>{t('faf.agent_section')}</summary>
		<div class="stack tight">
			<p class="small muted">{t('faf.agent_hint')}</p>
			<div class="grid c2">
				<Field id="co-tax_agency_name" label={t('faf.tax_agency_name')} bind:value={profile.tax_agency_name} optional error={errors.tax_agency_name} />
				<Field id="co-tan" label={t('faf.tan')} bind:value={profile.tan} optional maxlength={20} dir="ltr" error={errors.tan} />
				<Field id="co-tax_agent_name" label={t('faf.tax_agent_name')} bind:value={profile.tax_agent_name} optional error={errors.tax_agent_name} />
				<Field id="co-taan" label={t('faf.taan')} bind:value={profile.taan} optional maxlength={20} dir="ltr" error={errors.taan} />
			</div>
		</div>
	</details>
</div>

<style>
	.agent summary {
		cursor: pointer;
		font-weight: 600;
		padding-block: var(--s1);
	}
	.lei {
		display: flex;
		gap: var(--s1);
		align-items: flex-start;
	}
	.lei .btn {
		margin-block-start: 26px;
	}
</style>
