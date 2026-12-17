<script lang="ts">
	// Payroll → Settings → Through the bank (owners and admins): the bank connection, the AED account salaries
	// are paid from, and the employer as MOHRE knows it, step by step. Only what the connection offers is asked.
	import { put } from '#lib/api.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import type { PayrollBank } from '#lib/payroll.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';
	import Picker from './Picker.svelte';
	import SetupCard from './SetupCard.svelte';
	import Stepper from './Stepper.svelte';

	let { cid, bank, onchange }: { cid: string; bank: PayrollBank; onchange: (b: PayrollBank) => void } = $props();

	let open = $state(false);
	let step = $state(1);
	let busy = $state(false);
	let errs = $state<Record<string, string>>({});
	let form = $state({ connection: '', account: '', registration_number: '', emirates_id: '' });
	const STEPS = ['pbk.step_bank', 'pbk.step_account', 'pbk.step_employer'] as const;

	$effect(() => {
		if (!open) return;
		const s = bank.settings;
		form = { connection: s.connection ?? '', account: s.account ?? '', registration_number: s.registration_number ?? '', emirates_id: s.emirates_id ?? '' };
		step = 1;
		errs = {};
	});

	const chosen = $derived(bank.connections.find((c) => c.id === form.connection));
	const accounts = $derived((chosen?.accounts ?? []).filter((a) => a.currency.toUpperCase() === 'AED'));
	const files = $derived(!!chosen?.features.includes('payroll_files'));
	const ministry = $derived(!!chosen && (chosen.features.includes('wps_status') || chosen.features.includes('wage_verification')));
	const current = $derived(bank.connections.find((c) => c.id === bank.settings.connection));
	const status = $derived(
		current
			? t('pbk.status_on', { bank: current.name, what: bank.features.map((f) => tc('pbk.cap', f)).join(', ') || '—' })
			: bank.connections.length
				? t('pbk.status_off')
				: t('pbk.status_none')
	);

	function next() {
		errs = {};
		if (step === 1 && !form.connection) errs.connection = 'required';
		if (Object.keys(errs).length) return;
		if (step < STEPS.length) step += 1;
		else save();
	}

	async function save(remove = false) {
		busy = true;
		errs = {};
		try {
			const body = remove ? { connection: null } : { connection: form.connection, account: files ? form.account || null : null, registration_number: ministry ? form.registration_number : null, emirates_id: ministry ? form.emirates_id : null };
			onchange(await put<PayrollBank>(`/api/companies/${cid}/payroll/bank/settings`, body));
			toast(remove ? t('pbk.removed') : t('pbk.saved'));
			open = false;
		} catch (e) {
			errs = fieldErrors(e);
			if (errs.connection) step = 1;
			else if (errs.account) step = 2;
			toastError(e);
		} finally {
			busy = false;
		}
	}
</script>

<SetupCard id="pbk" icon="bank" title={t('pbk.title')} {status} done={!!current} bind:open>
	<p class="muted">{t('pbk.intro')}</p>
	{#if !bank.connections.length}
		<div class="row between wrap">
			<p class="small grow">{t('pbk.no_connections')}</p>
			<a class="btn" href="/c/{cid}/bank"><Icon name="bank" size={18} />{t('pbk.open_bank')}</a>
		</div>
	{:else}
		<Stepper steps={STEPS.map((k, i) => ({ label: t(k), done: i + 1 < step, disabled: i > 0 && !form.connection }))} current={step} onpick={(n) => (n < step || form.connection) && (step = n)} />
		<form
			class="stack"
			novalidate
			onsubmit={(e) => {
				e.preventDefault();
				next();
			}}
		>
			{#if step === 1}
				<Picker
					id="pbk-connection"
					label={t('pbk.connection')}
					bind:value={form.connection}
					options={bank.connections.map((c) => ({ value: c.id, label: c.name, hint: c.features.map((f) => tc('pbk.cap', f)).join(' · '), badge: c.sandbox ? t('pbk.sandbox') : t('pbk.live'), tone: c.sandbox ? 'info' : 'warn' }))}
					error={errs.connection}
					onchange={() => (form.account = '')}
				/>
			{:else if step === 2}
				{#if !files}
					<p class="small muted">{t('pbk.no_files')}</p>
				{:else if !accounts.length}
					<div class="alert warn" role="status">{t('pbk.no_aed_accounts')}</div>
				{:else}
					<Picker id="pbk-account" label={t('pbk.account')} bind:value={form.account} options={accounts.map((a) => ({ value: a.id, label: a.name, hint: a.id }))} hint={t('pbk.account_hint')} error={errs.account} />
				{/if}
			{:else if !ministry}
				<p class="small muted">{t('pbk.no_ministry')}</p>
			{:else}
				<div class="grid c2">
					<Field id="pbk-reg" label={t('pbk.registration')} bind:value={form.registration_number} dir="ltr" autocomplete="off" hint={t('pbk.registration_hint')} error={errs.registration_number} />
					<Field id="pbk-eid" field="emirates_id" label={t('pbk.emirates_id')} bind:value={form.emirates_id} dir="ltr" inputmode="numeric" autocomplete="off" placeholder="784-0000-0000000-0" hint={t('pbk.emirates_id_hint')} error={errs.emirates_id} />
				</div>
			{/if}
			<div class="row between wrap">
				<span class="row">
					{#if step > 1}<button type="button" class="btn" onclick={() => (step -= 1)}>{t('common.back')}</button>{/if}
					{#if step === STEPS.length && current}<button type="button" class="btn ghost danger" onclick={() => save(true)} disabled={busy}>{t('pbk.remove')}</button>{/if}
				</span>
				<button type="submit" class="btn primary" disabled={busy}>{step < STEPS.length ? t('common.next') : busy ? t('common.loading') : t('common.save')}</button>
			</div>
		</form>
	{/if}
</SetupCard>
