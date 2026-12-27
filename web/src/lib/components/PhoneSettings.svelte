<script lang="ts">
	// Settings → Services → Phone calls (owners and admins): the company's own Twilio account and caller
	// numbers, its calling hours and longest call. Anything left empty uses the server's default. The auth
	// token is write-only. Self-contained (company id, on-done callback) so onboarding can embed it.
	import { onMount } from 'svelte';
	import { del, get, post, put } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';
	import Picker from './Picker.svelte';
	import SetupCard from './SetupCard.svelte';
	import Stepper from './Stepper.svelte';

	type Hours = { start: number; end: number };
	type Phone = {
		own: boolean;
		account_sid: string | null;
		has_token: boolean;
		from_numbers: string[];
		hours: Hours | null;
		max_minutes: number | null;
		instance: { phone: boolean; hours: Hours; max_minutes: number };
		allowed: boolean;
	};

	let { cid, ondone }: { cid: string; ondone?: () => void } = $props();
	const url = $derived(`/api/companies/${cid}/calls/settings`);
	let current = $state<Phone | null>(null);
	let form = $state({ account: 'server', sid: '', token: '', numbers: '', start: '', end: '', max: '' });
	let errs = $state<Record<string, string>>({});
	let busy = $state<'' | 'save' | 'test' | 'remove'>('');
	let open = $state(false);
	let step = $state(1);

	const STEPS = ['svc.phone.step_account', 'svc.phone.step_rules', 'svc.step_check'] as const;
	const FIELD_STEP: Record<string, number> = { account_sid: 1, auth_token: 1, from_numbers: 1, hours: 2, max_minutes: 2 };
	const numbers = () => form.numbers.split(/[\n,]/).map((n) => n.trim()).filter(Boolean);
	const hhmm = (h: number) => `${h}:00`;

	function fill(p: Phone) {
		current = p;
		form = {
			account: p.own ? 'own' : 'server',
			sid: p.account_sid ?? '',
			token: '',
			numbers: p.from_numbers.join('\n'),
			start: p.hours ? String(p.hours.start) : '',
			end: p.hours ? String(p.hours.end) : '',
			max: p.max_minutes ? String(p.max_minutes) : ''
		};
	}

	onMount(async () => {
		try {
			fill(await get<Phone>(url));
		} catch (e) {
			toastError(e);
		}
	});

	const accountOpts = $derived([
		{ value: 'own', label: t('svc.phone.own'), hint: t('svc.phone.own_hint') },
		{
			value: 'server',
			label: t('svc.phone.server'),
			hint: t(current?.instance.phone ? 'svc.phone.server_hint' : 'svc.phone.server_none'),
			badge: current?.instance.phone ? undefined : t('svc.mig.none'),
			tone: 'warn' as const
		}
	]);
	const hourOpts = (fallback: number) => [
		{ value: '', label: t('svc.default', { value: hhmm(fallback) }) },
		...Array.from({ length: 25 }, (_, h) => ({ value: String(h), label: hhmm(h) }))
	];

	function check(n: number): Record<string, string> {
		const e: Record<string, string> = {};
		if (n === 1 && form.account === 'own') {
			const sid = form.sid.trim();
			if (!/^AC[0-9a-fA-F]{32}$/.test(sid)) e.account_sid = sid ? 'invalid' : 'required';
			if (!form.token.trim() && !(current?.has_token && current.account_sid === sid)) e.auth_token = 'required';
			if (!numbers().length) e.from_numbers = 'required';
		}
		if (n === 2) {
			if ((form.start === '') !== (form.end === '')) e.hours = 'required';
			else if (form.start !== '' && Number(form.start) >= Number(form.end)) e.hours = 'invalid';
			const m = Number(form.max);
			if (form.max !== '' && (!Number.isInteger(m) || m < 1 || m > 60)) e.max_minutes = 'invalid';
		}
		return e;
	}

	function go(n: number) {
		errs = {};
		step = n;
	}

	function next() {
		errs = check(step);
		if (Object.keys(errs).length) return false;
		go(step + 1);
		return true;
	}

	function jump(n: number) {
		if (n <= step) return go(n);
		while (step < n && next());
	}

	function body() {
		const own = form.account === 'own';
		return {
			account_sid: own ? form.sid.trim() : '',
			auth_token: own ? form.token.trim() : '',
			from_numbers: own ? numbers() : [],
			hours: form.start !== '' ? { start: Number(form.start), end: Number(form.end) } : null,
			max_minutes: form.max !== '' ? Number(form.max) : null
		};
	}

	async function save() {
		for (const n of [1, 2]) {
			const e = check(n);
			if (Object.keys(e).length) {
				go(n);
				errs = e;
				return;
			}
		}
		busy = 'save';
		try {
			fill(await put<Phone>(url, body()));
			toast(t('svc.saved'));
			open = false;
			step = 1;
			ondone?.();
		} catch (err) {
			errs = fieldErrors(err);
			const first = Object.keys(errs).map((k) => FIELD_STEP[k]).find(Boolean);
			if (first) step = first;
			toastError(err);
		} finally {
			busy = '';
		}
	}

	async function test() {
		busy = 'test';
		try {
			await post(`${url}/test`);
			toast(t('svc.test_ok'));
		} catch (err) {
			toastError(err);
		} finally {
			busy = '';
		}
	}

	async function remove() {
		if (!(await ask({ title: t('svc.phone.remove_title'), body: t('svc.phone.remove_body'), confirm: t('svc.remove'), danger: true }))) return;
		busy = 'remove';
		try {
			await del(url);
			fill(await get<Phone>(url));
			open = false;
			step = 1;
			toast(t('svc.removed'));
		} catch (err) {
			toastError(err);
		} finally {
			busy = '';
		}
	}

	const configured = $derived(!!current && (current.own || !!current.hours || !!current.max_minutes));
	const status = $derived(
		!current
			? t('common.loading')
			: current.own
				? t('svc.phone.status_own', { sid: current.account_sid ?? '' })
				: t(current.instance.phone ? 'svc.phone.status_server' : 'svc.phone.status_none')
	);
	const hoursText = $derived(
		form.start !== '' ? `${hhmm(Number(form.start))}–${hhmm(Number(form.end))}` : `${t('svc.server_default')} (${hhmm(current?.instance.hours.start ?? 9)}–${hhmm(current?.instance.hours.end ?? 18)})`
	);
</script>

<SetupCard id="svc-phone" icon="phone" title={t('svc.phone.title')} {status} done={configured} bind:open>
	{#snippet actions()}
		{#if current?.own}<button type="button" class="btn" onclick={test} disabled={!!busy}><Icon name="refresh" size={18} />{busy === 'test' ? t('common.loading') : t('svc.test')}</button>{/if}
	{/snippet}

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
			<Picker id="svc-phone-account" label={t('svc.phone.account')} bind:value={form.account} options={accountOpts} onchange={() => (errs = {})} />
			{#if form.account === 'own'}
				<div class="grid c2">
					<Field id="svc-phone-sid" label={t('svc.phone.sid')} bind:value={form.sid} dir="ltr" autocomplete="off" placeholder="AC…" hint={t('svc.phone.sid_hint')} error={errs.account_sid} />
					<Field
						id="svc-phone-token"
						label={t('svc.phone.token')}
						type="password"
						bind:value={form.token}
						dir="ltr"
						autocomplete="new-password"
						hint={current?.has_token && current.account_sid === form.sid.trim() ? t('svc.secret_kept') : t('svc.phone.token_hint')}
						error={errs.auth_token}
					/>
				</div>
				<Field id="svc-phone-numbers" label={t('svc.phone.numbers')} type="textarea" rows={3} bind:value={form.numbers} dir="ltr" placeholder="+971 4 123 4567" hint={t('svc.phone.numbers_hint')} error={errs.from_numbers} />
				{#if current && !current.allowed}<div class="alert warn" role="status">{t('svc.residency')}</div>{/if}
			{/if}
		{:else if step === 2}
			<fieldset class="stack tight">
				<legend class="label">{t('svc.phone.hours')}</legend>
				<div class="grid c2">
					<Field id="svc-phone-start" field="hours" label={t('svc.phone.from')} bind:value={form.start} options={hourOpts(current?.instance.hours.start ?? 9)} error={errs.hours} />
					<Field id="svc-phone-end" label={t('svc.phone.until')} bind:value={form.end} options={hourOpts(current?.instance.hours.end ?? 18)} />
				</div>
				<p class="small muted">{t('svc.phone.hours_hint')}</p>
			</fieldset>
			<Field
				id="svc-phone-max"
				label={t('svc.phone.max')}
				type="number"
				bind:value={form.max}
				inputmode="numeric"
				min="1"
				max="60"
				placeholder={t('svc.default', { value: String(current?.instance.max_minutes ?? 10) })}
				hint={t('svc.phone.max_hint', { n: current?.instance.max_minutes ?? 10 })}
				error={errs.max_minutes}
				optional
			/>
		{:else}
			<dl class="review">
				<dt>{t('svc.phone.account')}</dt>
				<dd>{form.account === 'own' ? t('svc.phone.own') : t('svc.phone.server')}{#if form.account === 'own'}{' · '}<span class="mono" dir="ltr">{form.sid}</span>{/if}</dd>
				{#if form.account === 'own'}<dt>{t('svc.phone.numbers')}</dt><dd class="mono" dir="ltr">{numbers().join(', ')}</dd>{/if}
				<dt>{t('svc.phone.hours')}</dt><dd>{hoursText}</dd>
				<dt>{t('svc.phone.max')}</dt><dd>{form.max || `${t('svc.server_default')} (${current?.instance.max_minutes ?? 10})`}</dd>
			</dl>
			<p class="small muted row note"><Icon name="lock" size={16} /><span>{t('svc.secure_note')}</span></p>
		{/if}

		<div class="row between actions">
			<span class="row">
				{#if step > 1}<button type="button" class="btn" onclick={() => go(step - 1)}>{t('common.back')}</button>{/if}
				{#if step === STEPS.length && configured}<button type="button" class="btn ghost danger" onclick={remove} disabled={!!busy}>{t('svc.remove')}</button>{/if}
			</span>
			<button type="submit" class="btn primary" disabled={!!busy}>
				{#if step < STEPS.length}{t('common.next')}{:else if busy === 'save'}{t('common.loading')}{:else}{t('common.save')}{/if}
			</button>
		</div>
	</form>
</SetupCard>

<style>
	fieldset {
		border: 0;
		padding: 0;
		margin: 0;
	}
	.note {
		gap: 8px;
		align-items: flex-start;
		flex-wrap: nowrap;
	}
	.note span {
		flex: 1;
		min-width: 0;
	}
	.review {
		margin: 0;
	}
	.review dt {
		font-size: 0.86rem;
		color: var(--muted);
	}
	.review dd {
		margin: 2px 0 12px;
		overflow-wrap: anywhere;
	}
	.actions {
		padding-block-start: var(--s2);
		border-block-start: 1px solid var(--border);
	}
</style>
