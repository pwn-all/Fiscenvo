<script lang="ts">
	// A supplier's checks before input tax is deducted (FTA Decision 13/2026 Art. 3 and 5; docs/SUPPLIERS.md
	// "Verification"): what its purchases need, the check in force and when it runs out, the changes of its address and
	// representative, and a step-by-step record of a check with its evidence files. Accountants and above record and
	// correct checks; each keeps its history.
	import { untrack } from 'svelte';
	import { get, post, put } from '#lib/api.ts';
	import { changedMeanwhile, present } from '#lib/changed.ts';
	import { errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money, today } from '#lib/format.ts';
	import { isDate } from '#lib/validators.ts';
	import { checkLevel, ibanOutcome, type IbanCheck as BankCheck, type SupplierCheck, type VerificationState } from '#lib/suppliers.ts';
	import Field from './Field.svelte';
	import History from './History.svelte';
	import IbanCheck from './IbanCheck.svelte';
	import Icon from './Icon.svelte';
	import LinkedFiles from './LinkedFiles.svelte';
	import Modal from './Modal.svelte';
	import Picker from './Picker.svelte';
	import Stepper from './Stepper.svelte';

	let { cid, supplierId, hasAddress, write }: { cid: string; supplierId: string; hasAddress: boolean; write: boolean } = $props();

	type Data = { checks: (SupplierCheck & { id: string })[]; state: VerificationState; changes: { address: number; staff: number } };
	const STEPS = ['vf.step_identity', 'vf.step_place', 'vf.step_risks', 'vf.step_enhanced', 'vf.step_review'] as const;
	let data = $state<Data | null>(null);
	let error = $state('');
	let open = $state(false);
	let step = $state(1);
	let busy = $state(false);
	let errs = $state<Record<string, string>>({});
	let editing = $state<string | null>(null);
	let shown = $state<string | null>(null);
	let bankCheck = $state<BankCheck | null>(null);
	const blank = (): SupplierCheck => ({
		performed_on: today(),
		person: 'legal',
		incorporation: false,
		identity_document: false,
		met: false,
		premises: null,
		premises_fit: false,
		risk_address: false,
		risk_staff: false,
		risk_volume: false,
		risk_explanation: '',
		bank_confirmation: false,
		public_review: false,
		notes: ''
	});
	let form = $state<SupplierCheck>(blank());

	async function load() {
		try {
			data = await get<Data>(`/api/companies/${cid}/suppliers/${supplierId}/checks`);
		} catch (e) {
			error = errorText(e);
		}
	}
	$effect(() => {
		void supplierId;
		untrack(load);
	});

	function start(c?: SupplierCheck & { id: string }) {
		editing = c?.id ?? null;
		form = c ? { ...blank(), ...c, risk_explanation: c.risk_explanation ?? '', notes: c.notes ?? '' } : blank();
		// What the history shows applies (Art. 3(3)(a)): more than two changes in 12 months.
		if (!c && data) (form.risk_address = data.changes.address > 2), (form.risk_staff = data.changes.staff > 2);
		(step = 1), (errs = {}), (open = true);
	}

	function check(n: number) {
		const e: Record<string, string> = {};
		if (n === 1 && !isDate(form.performed_on)) e.performed_on = form.performed_on ? 'invalid_date' : 'required';
		if (n === 3 && (form.risk_address || form.risk_staff || form.risk_volume) && !form.risk_explanation?.trim()) e.risk_explanation = 'required';
		errs = e;
		return !Object.keys(e).length;
	}
	const next = () => check(step) && (step += 1);
	const jump = (n: number) => (n < step || check(step)) && (step = n);

	async function save() {
		busy = true;
		const body = { ...$state.snapshot(form), risk_explanation: form.risk_explanation?.trim() || null, notes: form.notes?.trim() || null };
		const base = `/api/companies/${cid}/suppliers/${supplierId}/checks`;
		try {
			const saved = editing ? await put<SupplierCheck & { id: string }>(`${base}/${editing}`, body) : await post<SupplierCheck & { id: string }>(base, body);
			toast(t('vf.saved'));
			open = false;
			shown = saved.id;
			await load();
		} catch (e) {
			const id = editing;
			if (id && (await changedMeanwhile(e, async () => (await load(), start(present(data?.checks, id)))))) return;
			errs = fieldErrors(e);
			if (!Object.keys(errs).length) toastError(e);
			else step = errs.performed_on || errs.person ? 1 : errs.premises ? 2 : 3;
		} finally {
			busy = false;
		}
	}

	const tone = (s: VerificationState) => (s.level === 'none' ? (s.expired ? 'danger' : 'warn') : s.due_soon || !s.sufficient ? 'warn' : 'ok');
	const statusText = (s: VerificationState) =>
		s.level !== 'none'
			? (s.sufficient ? t(`vf.level.${s.level}`) : t('vf.not_enough')) + ' · ' + t('vf.valid_until', { date: date(s.valid_until!) })
			: s.expired
				? t('vf.expired_on', { date: date(s.valid_until!) })
				: t('vf.not_checked');
	const yesNo = (b: boolean) => (b ? t('common.yes') : t('common.no'));
	const preview = $derived(checkLevel(form));
</script>

<section class="card stack" aria-labelledby="vf-title">
	<div class="row between">
		<h2 class="title" id="vf-title"><Icon name="shield" size={20} />{t('vf.title')}</h2>
		{#if write && hasAddress && data}<button type="button" class="btn sm primary" onclick={() => start()}><Icon name="plus" size={16} />{t('vf.record')}</button>{/if}
	</div>
	{#if error}
		<p class="small err" role="alert">{error}</p>
	{:else if !data}
		<div class="skeleton" style="height: 60px"></div>
	{:else}
		<p class="row wrap"><span class="badge state {tone(data.state)}">{statusText(data.state)}</span></p>
		<p class="small">{t(`vf.req.${data.state.requirement}`)}</p>
		<p class="small muted">{t('vf.volumes', { v1: money(data.state.previous_12m), v2: money(data.state.next_12m) })}</p>
		{#if data.changes.address > 2 || data.changes.staff > 2}
			<p class="alert warn small">{t('vf.changes_warn', { address: data.changes.address, staff: data.changes.staff })}</p>
		{:else if data.changes.address || data.changes.staff}
			<p class="small muted">{t('vf.changes', { address: data.changes.address, staff: data.changes.staff })}</p>
		{/if}
		{#if write && !hasAddress}<p class="small muted">{t('vf.need_address')}</p>{/if}
		<IbanCheck {cid} path="suppliers" id={supplierId} {write} bind:last={bankCheck} />
		{#if data.checks.length}
			<ul class="list checks">
				{#each data.checks as c (c.id)}
					<li>
						<details open={shown === c.id}>
							<summary class="row wrap">
								<span class="strong">{date(c.performed_on)}</span>
								<span class="badge {c.level === 'none' ? 'warn' : 'ok'}">{t(`vf.level.${c.level ?? 'none'}`)}</span>
								{#if c.valid_until}<span class="small muted">{t('vf.valid_until', { date: date(c.valid_until) })}</span>{/if}
								{#if c.by_name}<span class="small muted">· {c.by_name}</span>{/if}
							</summary>
							<div class="stack tight body">
								<dl class="answers small">
									<dt>{t('vf.person')}</dt><dd>{t(`vf.person.${c.person}`)}</dd>
									{#if c.person === 'legal'}<dt>{t('vf.incorporation')}</dt><dd>{yesNo(c.incorporation)}</dd>{:else}<dt>{t('vf.met')}</dt><dd>{yesNo(c.met)}</dd>{/if}
									<dt>{t(c.person === 'legal' ? 'vf.identity_rep' : 'vf.identity_own')}</dt><dd>{yesNo(c.identity_document)}</dd>
									<dt>{t('vf.premises')}</dt><dd>{c.premises ? t(`vf.premises.${c.premises}`) : t('vf.premises.none')}{#if c.premises_fit}{' · '}{t('vf.premises_fit_short')}{/if}</dd>
									{#if c.risk_address || c.risk_staff || c.risk_volume}<dt>{t('vf.risks')}</dt><dd>{c.risk_explanation ?? '—'}</dd>{/if}
									<dt>{t('vf.bank_confirmation')}</dt><dd>{yesNo(c.bank_confirmation)}</dd>
									<dt>{t('vf.public_review')}</dt><dd>{yesNo(c.public_review)}</dd>
									{#if c.notes}<dt>{t('vf.notes')}</dt><dd>{c.notes}</dd>{/if}
								</dl>
								{#if write}<div><button type="button" class="btn sm" onclick={() => start(c)}>{t('common.edit')}</button></div>{/if}
								<LinkedFiles {cid} kind="supplier_check" id={c.id} />
								<History {cid} kind="supplier_checks" id={c.id} />
							</div>
						</details>
					</li>
				{/each}
			</ul>
		{:else}
			<p class="small muted">{t('vf.none_yet')}</p>
		{/if}
	{/if}
</section>

<Modal bind:open title={editing ? t('vf.edit_title') : t('vf.record_title')} wide>
	<Stepper steps={STEPS.map((k, i) => ({ label: t(k), done: i + 1 < step }))} current={step} onpick={jump} />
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
			<p class="small muted">{t('vf.identity_how')}</p>
			<div class="grid c2">
				<Field id="vf-on" label={t('vf.performed_on')} type="date" bind:value={form.performed_on} error={errs.performed_on} />
				<Picker id="vf-person" label={t('vf.person')} bind:value={form.person} options={[{ value: 'legal', label: t('vf.person.legal') }, { value: 'natural', label: t('vf.person.natural') }]} error={errs.person} />
			</div>
			{#if form.person === 'legal'}
				<label class="check"><input type="checkbox" bind:checked={form.incorporation} /><span>{t('vf.incorporation_q')}</span></label>
				<label class="check"><input type="checkbox" bind:checked={form.identity_document} /><span>{t('vf.identity_rep_q')}</span></label>
			{:else}
				<label class="check"><input type="checkbox" bind:checked={form.identity_document} /><span>{t('vf.identity_own_q')}</span></label>
				<label class="check"><input type="checkbox" bind:checked={form.met} /><span>{t('vf.met_q')}</span></label>
			{/if}
		{:else if step === 2}
			<Picker
				id="vf-premises"
				label={t('vf.premises_q')}
				value={form.premises ?? ''}
				onchange={(v) => (form.premises = (v || null) as SupplierCheck['premises'])}
				options={[
					{ value: 'electronic', label: t('vf.premises.electronic') },
					{ value: 'visit', label: t('vf.premises.visit') },
					{ value: '', label: t('vf.premises.none') }
				]}
				error={errs.premises}
			/>
			<label class="check"><input type="checkbox" bind:checked={form.premises_fit} /><span>{t('vf.premises_fit_q')}</span></label>
		{:else if step === 3}
			<p class="small muted">{t('vf.risks_how')}</p>
			<label class="check"><input type="checkbox" bind:checked={form.risk_address} disabled={!!data && data.changes.address > 2} /><span>{t('vf.risk_address_q')}</span></label>
			<label class="check"><input type="checkbox" bind:checked={form.risk_staff} disabled={!!data && data.changes.staff > 2} /><span>{t('vf.risk_staff_q')}</span></label>
			<label class="check"><input type="checkbox" bind:checked={form.risk_volume} /><span>{t('vf.risk_volume_q')}</span></label>
			{#if form.risk_address || form.risk_staff || form.risk_volume}
				<Field id="vf-risk-why" label={t('vf.risk_explanation')} type="textarea" rows={3} bind:value={form.risk_explanation as string} hint={t('vf.risk_explanation_hint')} error={errs.risk_explanation} />
			{/if}
		{:else if step === 4}
			<p class="small muted">{data ? t(data.state.requirement === 'enhanced' ? 'vf.enhanced_needed' : 'vf.enhanced_optional') : ''}</p>
			<label class="check"><input type="checkbox" bind:checked={form.bank_confirmation} /><span>{t('vf.bank_confirmation_q')}</span></label>
			{#if bankCheck}
				<p class="small {bankCheck.warn ? 'alert warn' : 'muted'}">
					{t(bankCheck.warn ? 'ibc.step_warn' : 'ibc.step_hint', { date: date(bankCheck.checked_at), result: t(`ibc.result.${ibanOutcome(bankCheck).key}`) })}
					{#if bankCheck.sandbox}{t('ibc.sandbox_note')}{/if}
				</p>
			{/if}
			<label class="check"><input type="checkbox" bind:checked={form.public_review} /><span>{t('vf.public_review_q')}</span></label>
			<Field id="vf-notes" label={t('vf.notes')} type="textarea" rows={3} bind:value={form.notes as string} optional />
		{:else}
			<div class="alert {preview === 'none' ? 'warn' : 'ok'}">{t(`vf.preview.${preview}`)}</div>
			<p class="small muted">{t('vf.evidence_after')}</p>
		{/if}
		<div class="row end">
			{#if step > 1}<button type="button" class="btn" onclick={() => (step -= 1)}>{t('common.back')}</button>{/if}
			<button type="submit" class="btn primary" disabled={busy}>{step < STEPS.length ? t('common.next') : busy ? t('common.loading') : t('common.save')}</button>
		</div>
	</form>
</Modal>

<style>
	.state {
		white-space: normal; /* a sentence, not a word */
	}
	.title {
		display: flex;
		align-items: center;
		gap: 8px;
		font-size: 1.1rem;
		margin: 0;
	}
	.wrap {
		flex-wrap: wrap;
		gap: 6px;
	}
	.checks {
		list-style: none;
		margin: 0;
		padding: 0;
	}
	.checks li {
		padding-block: 8px;
		border-block-end: 1px solid var(--border);
	}
	summary {
		cursor: pointer;
	}
	.body {
		margin-block-start: var(--s1);
	}
	.answers {
		display: grid;
		grid-template-columns: minmax(0, 1fr) minmax(0, 1.2fr);
		gap: 4px var(--s2);
		margin: 0;
	}
	.answers dt {
		color: var(--muted);
	}
	.answers dd {
		margin: 0;
		overflow-wrap: anywhere;
	}
	.err {
		color: var(--danger);
	}
</style>
