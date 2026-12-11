<script lang="ts">
	// The company's excise registration, step by step: registration, activities, the judgements the app
	// cannot make, review. Admins edit; everyone else reads the status.
	import { put } from '#lib/api.ts';
	import { fieldErrors, isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { date } from '#lib/format.ts';
	import { isDate } from '#lib/validators.ts';
	import { EXCISE_ACTIVITIES, type ExciseProfile } from '#lib/excise.ts';
	import Field from './Field.svelte';
	import SetupCard from './SetupCard.svelte';
	import Stepper from './Stepper.svelte';

	let { cid, profile = $bindable() }: { cid: string; profile: ExciseProfile } = $props();

	const STEPS = ['ex.step_registration', 'ex.step_activities', 'ex.step_judgement', 'ex.step_review'] as const;
	let open = $state(false);
	let step = $state(1);
	let busy = $state(false);
	let errs = $state<Record<string, string>>({});
	// svelte-ignore state_referenced_locally
	let form = $state({ ...profile, trn: profile.trn ?? '', registered_from: profile.registered_from ?? '', activities: [...profile.activities] });

	const status = $derived(
		profile.registered ? t('ex.status_on', { trn: profile.trn ?? '—', date: date(profile.registered_from ?? '') }) : t('ex.status_off')
	);

	function check(n: number) {
		const e: Record<string, string> = {};
		if (n === 1 && form.registered) {
			if (!/^1\d{14}$/.test(form.trn.replace(/\D/g, ''))) e.trn = form.trn.trim() ? 'invalid' : 'required';
			if (!isDate(form.registered_from)) e.registered_from = form.registered_from ? 'invalid_date' : 'required';
		}
		if (n === 2 && form.registered && !form.activities.length) e.activities = 'required';
		errs = e;
		return !Object.keys(e).length;
	}

	function next() {
		if (!check(step)) return;
		// Not registered: nothing more to ask.
		step = form.registered ? step + 1 : STEPS.length;
	}

	function jump(n: number) {
		if (n < step || check(step)) step = n;
	}

	function toggle(a: string, on: boolean) {
		form.activities = on ? [...form.activities, a] : form.activities.filter((x) => x !== a);
	}

	async function save() {
		busy = true;
		try {
			const body = form.registered
				? { ...form, trn: form.trn.replace(/\D/g, ''), registered_from: form.registered_from }
				: { registered: false, activities: [], export_evidence: false };
			profile = await put<ExciseProfile>(`/api/companies/${cid}/excise/settings`, body);
			toast(t('ex.saved'));
			open = false;
			step = 1;
		} catch (e) {
			errs = fieldErrors(e);
			toastError(e);
			if (errs.trn || errs.registered_from) step = 1;
			else if (errs.activities) step = 2;
		} finally {
			busy = false;
		}
	}
</script>

<SetupCard id="excise" icon="receipt" title={t('ex.settings_title')} {status} done={profile.registered} bind:open>
	{#if !isAdmin()}
		<p class="muted small">{status}</p>
	{:else}
		<Stepper steps={STEPS.map((k, i) => ({ label: t(k), done: i + 1 < step, disabled: !form.registered && i > 0 && i < 3 }))} current={step} onpick={jump} />
		<form
			class="stack"
			novalidate
			onsubmit={(e) => {
				e.preventDefault();
				if (step < STEPS.length) next();
				else save();
			}}
		>
			{#if step === 1}
				<label class="check">
					<input type="checkbox" bind:checked={form.registered} />
					<span class="stack tiny"><span>{t('ex.registered')}</span><span class="hint">{t('ex.registered_hint')}</span></span>
				</label>
				{#if form.registered}
					<div class="grid c2">
						<Field id="ex-trn" label={t('ex.trn')} bind:value={form.trn} inputmode="numeric" dir="ltr" maxlength={20} placeholder="100xxxxxxxxxxxx" error={errs.trn} />
						<Field id="ex-from" label={t('ex.registered_from')} type="date" bind:value={form.registered_from} hint={t('ex.registered_from_hint')} error={errs.registered_from} />
					</div>
				{/if}
			{:else if step === 2}
				<fieldset class="stack tight">
					<legend class="small muted">{t('ex.activities')}</legend>
					{#each EXCISE_ACTIVITIES as a (a)}
						<label class="check"><input type="checkbox" checked={form.activities.includes(a)} onchange={(e) => toggle(a, e.currentTarget.checked)} /><span>{t(`ex.act.${a}`)}</span></label>
					{/each}
					{#if errs.activities}<span class="err" role="alert">{t('v.required')}</span>{/if}
				</fieldset>
				<p class="small muted">{t('ex.zones_note')}</p>
			{:else if step === 3}
				<label class="check">
					<input type="checkbox" bind:checked={form.export_evidence} />
					<span class="stack tiny"><span>{t('ex.export_evidence')}</span><span class="hint">{t('ex.export_evidence_hint')}</span></span>
				</label>
				<p class="small muted">{t('ex.stockpiling_note')}</p>
			{:else}
				<dl class="review">
					<dt>{t('ex.registered')}</dt>
					<dd>{form.registered ? t('common.yes') : t('common.no')}</dd>
					{#if form.registered}
						<dt>{t('ex.trn')}</dt>
						<dd class="mono" dir="ltr">{form.trn}</dd>
						<dt>{t('ex.registered_from')}</dt>
						<dd>{date(form.registered_from)}</dd>
						<dt>{t('ex.activities')}</dt>
						<dd>{form.activities.map((a) => t(`ex.act.${a}` as 'ex.act.importer')).join(' · ')}</dd>
						<dt>{t('ex.export_evidence')}</dt>
						<dd>{form.export_evidence ? t('common.yes') : t('common.no')}</dd>
					{/if}
				</dl>
			{/if}
			<div class="row end">
				{#if step > 1}<button type="button" class="btn" onclick={() => (step = form.registered ? step - 1 : 1)}>{t('common.back')}</button>{/if}
				<button type="submit" class="btn primary" disabled={busy}>{step < STEPS.length ? t('common.next') : busy ? t('common.loading') : t('common.save')}</button>
			</div>
		</form>
	{/if}
</SetupCard>

<style>
	fieldset {
		border: 0;
		padding: 0;
		margin: 0;
	}
	.stack.tiny {
		gap: 2px;
	}
	.review {
		display: grid;
		grid-template-columns: minmax(0, 1fr) minmax(0, 1.4fr);
		gap: var(--s1) var(--s2);
		margin: 0;
	}
	.review dt {
		color: var(--muted);
	}
	.review dd {
		margin: 0;
	}
</style>
