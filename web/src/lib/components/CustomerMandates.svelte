<script lang="ts">
	// A customer's direct-debit mandates (docs/DIRECT-DEBITS.md): their status at the bank, and registering a signed
	// mandate in three steps (payer, amounts and dates, review). Owners and admins register and cancel; accountants
	// check the status. Hidden while direct debits are off and the customer has none.
	import { untrack } from 'svelte';
	import { get, post } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { canWrite, fieldErrors, isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { date, dateTime, money } from '#lib/format.ts';
	import { badAmounts, decimalInput } from '#lib/calc.ts';
	import { readDataUrl } from '#lib/files.ts';
	import { FREQUENCIES, ID_TYPES, type DdOverview, type Mandate } from '#lib/directdebits.ts';
	import { uaeToday } from '#lib/dates.ts';
	import type { Customer } from '#lib/types.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';
	import Modal from './Modal.svelte';
	import Stepper from './Stepper.svelte';

	let { cid, customer }: { cid: string; customer: Customer } = $props();
	const base = $derived(`/api/companies/${cid}/direct-debits`);
	let o = $state<DdOverview | null>(null);
	let list = $state<Mandate[]>([]);
	let busy = $state('');

	async function load() {
		try {
			[o, list] = await Promise.all([get<DdOverview>(base), get<Mandate[]>(`${base}/mandates?customer_id=${customer.id}`)]);
		} catch (e) {
			toastError(e);
		}
	}
	$effect(() => {
		customer.id;
		untrack(load);
	});

	const ready = $derived(!!o?.settings.enabled && !!o.route);
	const ID_OF: Record<string, (typeof ID_TYPES)[number]> = { TL: 'trade_licence', EID: 'emirates_id', PAS: 'passport', CD: 'other' };

	// --- Registering -----------------------------------------------------------------------------------------------
	let open = $state(false);
	let step = $state(1);
	let errs = $state<Record<string, string>>({});
	let f = $state(blank());
	let formName = $state('');

	function blank() {
		return {
			name: customer.legal_name || customer.name,
			iban: '',
			type: customer.kind === 'individual' ? 'individual' : 'business',
			id_type: ID_OF[customer.legal_id_type ?? ''] ?? 'trade_licence',
			id_number: customer.legal_id ?? '',
			// The random tail of the id: its head is a timestamp, shared by customers added together.
			reference: customer.id.replaceAll('-', '').slice(-8).toUpperCase(),
			mobile: customer.phone ?? '',
			email: customer.email ?? '',
			amount_type: 'variable',
			max_amount: '',
			min_amount: '',
			frequency: 'monthly',
			start_date: uaeToday(),
			expiry_date: '',
			purpose: '',
			form_file_id: ''
		};
	}

	function start() {
		f = blank();
		formName = '';
		errs = {};
		step = 1;
		open = true;
	}

	// Required fields of a step, before the server checks the rest.
	function stepErrors(n: number): Record<string, string> {
		const e: Record<string, string> = {};
		const need = (k: string, v: string) => !v.trim() && (e[k] = 'required');
		if (n === 1) {
			need('payer.name', f.name);
			need('payer.iban', f.iban);
			need('payer.id_number', f.id_number);
			need('payer.reference', f.reference);
		} else if (n === 2) {
			need('max_amount', f.max_amount);
			need('start_date', f.start_date);
			Object.assign(e, badAmounts({ max_amount: f.max_amount, min_amount: f.amount_type === 'variable' ? f.min_amount : '' }, ['max_amount', 'min_amount']));
		}
		return e;
	}

	function next() {
		errs = stepErrors(step);
		if (!Object.keys(errs).length) step += 1;
	}

	async function attach(e: Event) {
		const input = e.currentTarget as HTMLInputElement;
		const file = input.files?.[0];
		input.value = '';
		if (!file) return;
		if (file.size > 1024 * 1024 || !/\.(pdf|jpe?g|png)$/i.test(file.name)) {
			errs = { ...errs, form_file_id: file.size > 1024 * 1024 ? 'too_large' : 'invalid' };
			return;
		}
		busy = 'upload';
		try {
			const saved = await post<{ id: string }>(`/api/companies/${cid}/files`, { filename: file.name, file: await readDataUrl(file), links: [{ kind: 'customer', id: customer.id }] });
			f.form_file_id = saved.id;
			formName = file.name;
		} catch (err) {
			toastError(err);
		} finally {
			busy = '';
		}
	}

	async function register() {
		busy = 'register';
		const opt = (v: string) => v.trim() || null;
		try {
			await post(`${base}/mandates`, {
				customer_id: customer.id,
				payer: { name: f.name, iban: f.iban.replace(/\s+/g, '').toUpperCase(), type: f.type, id_type: f.id_type, id_number: f.id_number, reference: f.reference, mobile: opt(f.mobile), email: opt(f.email) },
				currency: o?.route?.currency ?? 'AED',
				start_date: f.start_date,
				expiry_date: opt(f.expiry_date),
				amount_type: f.amount_type,
				max_amount: decimalInput(f.max_amount),
				min_amount: f.amount_type === 'variable' && f.min_amount.trim() ? decimalInput(f.min_amount) : null,
				frequency: f.frequency,
				purpose: opt(f.purpose),
				form_file_id: f.form_file_id || null
			});
			open = false;
			toast(t('ddb.registered_toast'));
			await load();
		} catch (err) {
			errs = fieldErrors(err);
			const first = Object.keys(errs)[0];
			if (first) step = first.startsWith('payer.') ? 1 : 2;
			toastError(err);
		} finally {
			busy = '';
		}
	}

	// --- Acting on one ---------------------------------------------------------------------------------------------
	async function act(m: Mandate, verb: 'status' | 'send' | 'cancel') {
		if (verb === 'cancel' && !(await ask({ title: t('ddb.cancel_mandate'), body: t('ddb.cancel_mandate_body'), confirm: t('ddb.cancel_mandate'), danger: true }))) return;
		busy = m.id;
		try {
			await post(`${base}/mandates/${m.id}/${verb}`);
			toast(t(verb === 'status' ? 'ddb.checked_toast' : verb === 'send' ? 'ddb.registered_toast' : 'ddb.ms.cancelled'));
		} catch (err) {
			toastError(err);
		} finally {
			busy = '';
			await load();
		}
	}

	const badge: Record<string, string> = { active: 'ok', pending: 'info', unknown: 'warn', rejected: 'danger', cancelled: '', expired: '' };
	const steps = $derived([{ label: t('ddb.step.payer'), done: step > 1 }, { label: t('ddb.step.limits'), done: step > 2 }, { label: t('ddb.step.review') }]);
</script>

{#if o && (ready || list.length)}
	<section class="card stack" aria-labelledby="dd-mandates-title">
		<div class="row between wrap">
			<h2 id="dd-mandates-title">{t('ddb.mandates')}</h2>
			{#if ready && isAdmin()}<button class="btn sm" onclick={start}><Icon name="plus" size={16} />{t('ddb.register')}</button>{/if}
		</div>
		{#if !list.length}
			<p class="small muted">{t('ddb.mandates_empty')}</p>
		{:else}
			<ul class="list plain">
				{#each list as m (m.id)}
					<li class="entry stack tight">
						<div class="row between wrap">
							<span class="row wrap">
								<span class="badge {badge[m.status] ?? ''}">{tc('ddb.ms', m.status)}</span>
								<span class="strong">{m.payer.name}</span>
								<span class="mono small" dir="ltr">{m.payer.iban}</span>
							</span>
							{#if m.sandbox}<span class="badge warn">{t('ddb.sandbox')}</span>{/if}
						</div>
						<span class="small muted">
							{t(m.amount_type === 'fixed' ? 'ddb.fixed_line' : 'ddb.limit_line', { amount: money(m.max_amount, m.currency), frequency: tc('ddb.freq', m.frequency) })}
							· {m.expiry_date ? t('ddb.until_line', { from: date(m.start_date), until: date(m.expiry_date) }) : t('ddb.from_line', { from: date(m.start_date) })}
							· {m.provider_name}
						</span>
						{#if m.mandate_reference}<span class="small mono" dir="ltr">{m.mandate_reference}</span>{/if}
						{#if m.reason}<span class="small err">{t('ddb.reason', { code: m.reason })}</span>{/if}
						{#if m.status === 'unknown'}<p class="alert warn small">{t('ddb.unknown_mandate_hint')}</p>{/if}
						{#if m.checked_at}<span class="small muted">{t('ddb.checked', { date: dateTime(m.checked_at) })}</span>{/if}
						<div class="row wrap">
							{#if canWrite() && m.reference && (m.status === 'pending' || m.status === 'active')}
								<button class="btn sm" onclick={() => act(m, 'status')} disabled={!!busy}>{t('ddb.check')}</button>
							{/if}
							{#if isAdmin() && m.status === 'unknown'}
								<button class="btn sm primary" onclick={() => act(m, 'send')} disabled={!!busy}>{t('ddb.send_again')}</button>
							{/if}
							{#if isAdmin() && (m.status === 'unknown' || m.status === 'pending' || m.status === 'active')}
								<button class="btn sm ghost danger" onclick={() => act(m, 'cancel')} disabled={!!busy}>{t('ddb.cancel_mandate')}</button>
							{/if}
						</div>
					</li>
				{/each}
			</ul>
		{/if}
	</section>
{/if}

<Modal bind:open title={t('ddb.register')} wide>
	<div class="stack">
		<Stepper {steps} current={step} onpick={(n) => n < step && (step = n)} />
		{#if step === 1}
			<div class="grid2">
				<Field id="dd-name" label={t('ddb.payer_name')} bind:value={f.name} error={errs['payer.name']} maxlength={140} />
				<Field id="dd-iban" label={t('ddb.iban')} bind:value={f.iban} error={errs['payer.iban']} dir="ltr" placeholder="AE07 0331 2345 6789 0123 456" />
				<Field id="dd-type" label={t('ddb.payer_type')} bind:value={f.type} error={errs['payer.type']} options={[{ value: 'business', label: t('ddb.type.business') }, { value: 'individual', label: t('ddb.type.individual') }]} />
				<Field id="dd-id-type" label={t('ddb.id_type')} bind:value={f.id_type} error={errs['payer.id_type']} options={ID_TYPES.map((v) => ({ value: v, label: tc('ddb.id', v) }))} />
				<Field id="dd-id-number" label={t('ddb.id_number')} bind:value={f.id_number} error={errs['payer.id_number']} dir="ltr" maxlength={40} />
				<Field id="dd-ref" label={t('ddb.reference')} hint={t('ddb.reference_hint')} bind:value={f.reference} error={errs['payer.reference']} dir="ltr" maxlength={35} />
				<Field id="dd-mobile" label={t('ddb.mobile')} bind:value={f.mobile} error={errs['payer.mobile']} dir="ltr" inputmode="tel" optional />
				<Field id="dd-email" label={t('ddb.email')} bind:value={f.email} error={errs['payer.email']} dir="ltr" type="email" optional />
			</div>
		{:else if step === 2}
			<div class="grid2">
				<Field id="dd-amount-type" label={t('ddb.amount_type')} bind:value={f.amount_type} error={errs.amount_type} options={[{ value: 'variable', label: t('ddb.amount.variable') }, { value: 'fixed', label: t('ddb.amount.fixed') }]} />
				<Field id="dd-max" label={t(f.amount_type === 'fixed' ? 'ddb.fixed_amount' : 'ddb.max_amount')} bind:value={f.max_amount} error={errs.max_amount} inputmode="decimal" dir="ltr" />
				{#if f.amount_type === 'variable'}
					<Field id="dd-min" label={t('ddb.min_amount')} bind:value={f.min_amount} error={errs.min_amount} inputmode="decimal" dir="ltr" optional />
				{/if}
				<Field id="dd-frequency" label={t('ddb.frequency')} bind:value={f.frequency} error={errs.frequency} options={FREQUENCIES.map((v) => ({ value: v, label: tc('ddb.freq', v) }))} />
				<Field id="dd-start" label={t('ddb.start_date')} type="date" bind:value={f.start_date} error={errs.start_date} />
				<Field id="dd-expiry" label={t('ddb.expiry_date')} type="date" bind:value={f.expiry_date} error={errs.expiry_date} optional />
			</div>
			<Field id="dd-purpose" label={t('ddb.purpose')} bind:value={f.purpose} error={errs.purpose} maxlength={140} optional />
			<div class="stack tight">
				<label class="strong small" for="dd-form">{t('ddb.form')} <span class="muted">({t('common.optional')})</span></label>
				<input id="dd-form" type="file" accept=".pdf,.jpg,.jpeg,.png" onchange={attach} disabled={busy === 'upload'} />
				<p class="small muted">{t('ddb.form_hint')}</p>
				{#if formName}<p class="small">{t('ddb.form_added', { name: formName })}</p>{/if}
				{#if errs.form_file_id}<p class="small err" role="alert">{tc('v', errs.form_file_id)}</p>{/if}
			</div>
		{:else}
			<dl class="summary">
				<dt>{t('ddb.payer_name')}</dt><dd>{f.name}</dd>
				<dt>{t('ddb.iban')}</dt><dd class="mono" dir="ltr">{f.iban}</dd>
				<dt>{t('ddb.amount_type')}</dt>
				<dd>{t(f.amount_type === 'fixed' ? 'ddb.fixed_line' : 'ddb.limit_line', { amount: money(decimalInput(f.max_amount), o?.route?.currency), frequency: tc('ddb.freq', f.frequency) })}</dd>
				<dt>{t('ddb.start_date')}</dt><dd>{date(f.start_date)}{f.expiry_date ? ` – ${date(f.expiry_date)}` : ''}</dd>
			</dl>
			{#if o?.route}
				<p class="row wrap small">
					<span class="badge {o.route.sandbox ? 'warn' : 'ok'}">{o.route.sandbox ? t('ddb.sandbox') : t('ddb.live')}</span>
					<span class="muted">{t('ddb.review_note', { bank: o.route.provider_name })}</span>
				</p>
			{/if}
		{/if}
		<div class="row end">
			{#if step > 1}<button class="btn ghost" type="button" onclick={() => (step -= 1)}>{t('common.back')}</button>{/if}
			{#if step < 3}
				<button class="btn primary" type="button" onclick={next} disabled={busy === 'upload'}>{t('common.next')}</button>
			{:else}
				<button class="btn primary" type="button" onclick={register} disabled={!!busy}>{busy === 'register' ? t('common.loading') : t('ddb.send')}</button>
			{/if}
		</div>
	</div>
</Modal>

<style>
	.entry {
		padding-block: var(--s2);
		border-block-end: 1px solid var(--border);
	}
	.entry:last-child {
		border-block-end: 0;
	}
	.grid2 {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(220px, 1fr));
		gap: var(--s2) var(--s3);
	}
	.summary {
		display: grid;
		grid-template-columns: max-content 1fr;
		gap: var(--s1) var(--s3);
		margin: 0;
	}
	.summary dt {
		color: var(--muted);
	}
	.summary dd {
		margin: 0;
	}
</style>
