<script lang="ts">
	// The company's documented policy for checking suppliers and supplies before input tax is deducted (FTA Decision
	// 13/2026 Art. 5(4); docs/SUPPLIERS.md "Verification"): who implements, reviews and supervises the checks, and
	// their powers and responsibilities. Owners and admins set it; the register of checks prints it.
	import { onMount } from 'svelte';
	import { get, put } from '#lib/api.ts';
	import { fieldErrors, isAdmin, level, toast, toastError } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { date } from '#lib/format.ts';
	import Field from './Field.svelte';
	import SetupCard from './SetupCard.svelte';
	import Stepper from './Stepper.svelte';

	let { cid }: { cid: string } = $props();

	type Role = 'implementer' | 'reviewer' | 'supervisor';
	type Policy = Record<Role, string | null> & { responsibilities: string | null; adopted_on: string | null; names: Record<Role, string | null>; complete: boolean };
	const ROLES: Role[] = ['implementer', 'reviewer', 'supervisor'];
	let saved = $state<Policy | null>(null);
	let members = $state<{ user_id: string; name: string }[]>([]);
	let open = $state(false);
	let step = $state(1);
	let busy = $state(false);
	let errs = $state<Record<string, string>>({});
	let form = $state({ implementer: '', reviewer: '', supervisor: '', responsibilities: '', adopted_on: '' });

	function reset(p: Policy) {
		form = { implementer: p.implementer ?? '', reviewer: p.reviewer ?? '', supervisor: p.supervisor ?? '', responsibilities: p.responsibilities ?? '', adopted_on: p.adopted_on ?? '' };
	}

	onMount(async () => {
		try {
			saved = await get<Policy>(`/api/companies/${cid}/tax-settings/verification`);
			reset(saved);
			if (isAdmin()) members = (await get<{ members: { user_id: string; name: string }[] }>(`/api/companies/${cid}/members`)).members;
		} catch {
			saved = null; // without the tax area the card stays hidden
		}
	});

	async function save() {
		busy = true;
		errs = {};
		try {
			const blank = (s: string) => s.trim() || null;
			saved = await put<Policy>(`/api/companies/${cid}/tax-settings/verification`, {
				implementer: blank(form.implementer),
				reviewer: blank(form.reviewer),
				supervisor: blank(form.supervisor),
				responsibilities: blank(form.responsibilities),
				adopted_on: blank(form.adopted_on)
			});
			reset(saved);
			toast(t('vp.saved'));
			(open = false), (step = 1);
		} catch (e) {
			errs = fieldErrors(e);
			if (!Object.keys(errs).length) toastError(e);
			else step = errs.responsibilities || errs.adopted_on ? 2 : 1;
		} finally {
			busy = false;
		}
	}

	const status = $derived(
		!saved
			? ''
			: saved.complete
				? ROLES.map((r) => `${t(`vp.${r}`)}: ${saved!.names[r] ?? t('vp.former_member')}`).join(' · ')
				: t('vp.status_missing')
	);
	const options = $derived([{ value: '', label: t('vp.nobody') }, ...members.map((m) => ({ value: m.user_id, label: m.name }))]);
</script>

{#if saved}
	<SetupCard id="verification-policy" icon="shield" title={t('vp.title')} {status} done={saved.complete} bind:open>
		{#if !isAdmin() || level('tax') !== 'full'}
			<p class="muted small">{status}</p>
			{#if saved.responsibilities}<p class="small">{saved.responsibilities}</p>{/if}
		{:else}
			<Stepper steps={[{ label: t('vp.step_people'), done: step > 1 }, { label: t('vp.step_duties') }]} current={step} onpick={(n) => (step = n)} />
			<form
				class="stack"
				novalidate
				onsubmit={(e) => {
					e.preventDefault();
					if (step === 1) step = 2;
					else save();
				}}
			>
				{#if step === 1}
					<p class="small muted">{t('vp.people_how')}</p>
					{#each ROLES as r (r)}
						<Field id="vp-{r}" label={t(`vp.${r}`)} bind:value={form[r]} {options} hint={t(`vp.${r}_hint`)} error={errs[r]} />
					{/each}
				{:else}
					<Field id="vp-duties" label={t('vp.responsibilities')} type="textarea" rows={6} bind:value={form.responsibilities} hint={t('vp.responsibilities_hint')} error={errs.responsibilities} />
					<Field id="vp-adopted" label={t('vp.adopted_on')} type="date" bind:value={form.adopted_on} optional error={errs.adopted_on} />
					{#if saved.adopted_on}<p class="small muted">{t('vp.adopted_was', { date: date(saved.adopted_on) })}</p>{/if}
				{/if}
				<div class="row end">
					{#if step > 1}<button type="button" class="btn" onclick={() => (step = 1)}>{t('common.back')}</button>{/if}
					<button type="submit" class="btn primary" disabled={busy}>{step === 1 ? t('common.next') : busy ? t('common.loading') : t('common.save')}</button>
				</div>
			</form>
		{/if}
	</SetupCard>
{/if}
