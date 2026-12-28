<script lang="ts">
	// Payroll → Loans and advances (docs/PAYROLL.md "Loans and advances"): what was lent to whom, the worker's
	// signed consent, the instalments pay runs took and what is left. Without the consent nothing is deducted
	// (Federal Decree-Law No. 33 of 2021, Art. 25(1)(a)).
	import { del, get, post, put } from '#lib/api.ts';
	import { changedMeanwhile } from '#lib/changed.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { dateIsRight } from '#lib/datecheck.ts';
	import { date, money, monthLabel, today } from '#lib/format.ts';
	import { dataUrl } from '#lib/crm.ts';
	import type { Employee, Loan, LoanInput } from '#lib/payroll.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';
	import Modal from './Modal.svelte';
	import Picker from './Picker.svelte';

	let { cid, employees }: { cid: string; employees: Employee[] } = $props();
	const base = $derived(`/api/companies/${cid}`);

	let loans = $state<Loan[] | null>(null);
	let open = $state(false);
	let busy = $state(false);
	let errors = $state<Record<string, string>>({});
	let form = $state<LoanInput & { id?: string; updated_at?: string; employee_id: string }>(blank());
	let consent = $state<File | null>(null);
	let current = $state<Loan | null>(null);
	/** The chosen consent as kept in Files: uploaded once per file and worker, however often Save is pressed. */
	let kept: { file: File; employee: string; id: string } | null = null;

	function blank(): LoanInput & { employee_id: string } {
		return { employee_id: '', kind: 'advance', date: today(), amount: '', instalment: '', start_month: today().slice(0, 7), note: '' };
	}

	async function load() {
		try {
			loans = await get<Loan[]>(`${base}/payroll/loans`);
		} catch (e) {
			toastError(e);
			loans = [];
		}
	}
	$effect(() => {
		cid;
		load();
	});

	function edit(l: Loan | null) {
		current = l;
		form = l ? { ...l, note: l.note ?? '' } : blank();
		consent = null;
		errors = {};
		open = true;
	}

	async function save(e: SubmitEvent) {
		e.preventDefault();
		if (!(await dateIsRight(form.date, current?.date))) return;
		busy = true;
		errors = {};
		try {
			const body: LoanInput & { employee_id: string } = { ...form, note: form.note || undefined };
			if (consent && (kept?.file !== consent || kept.employee !== form.employee_id)) {
				// The signed consent is kept in Files, linked to the employee.
				const [chosen, employee] = [consent, form.employee_id];
				const file = await post<{ id: string }>(`${base}/files`, {
					name: t('loan.consent_file', { name: employees.find((x) => x.id === form.employee_id)?.name ?? '' }),
					filename: consent.name,
					file: await dataUrl(consent),
					links: [{ kind: 'employee', id: form.employee_id }]
				});
				kept = { file: chosen, employee, id: file.id };
			}
			if (consent) body.consent_file = kept!.id;
			const saved = form.id ? await put<Loan>(`${base}/payroll/loans/${form.id}`, body) : await post<Loan>(`${base}/payroll/loans`, body);
			toast(t('loan.saved'));
			open = false;
			const list = loans ?? [];
			const i = list.findIndex((x) => x.id === saved.id);
			loans = i >= 0 ? list.with(i, saved) : [...list, saved];
		} catch (err) {
			const { id } = form;
			if (id && (await changedMeanwhile(err, async () => edit(await get<Loan>(`${base}/payroll/loans/${id}`))))) return;
			errors = fieldErrors(err);
			toastError(err);
		} finally {
			busy = false;
		}
	}

	async function remove() {
		if (!form.id || !(await ask({ title: t('loan.delete_title'), body: t('loan.delete_body'), confirm: t('common.delete'), danger: true }))) return;
		try {
			await del(`${base}/payroll/loans/${form.id}`);
			loans = (loans ?? []).filter((x) => x.id !== form.id);
			open = false;
		} catch (err) {
			toastError(err);
		}
	}

	const people = $derived(employees.map((e) => ({ value: e.id, label: e.name, hint: e.designation ?? undefined })));
	const kinds = $derived([
		{ value: 'advance', label: t('loan.k_advance'), hint: t('loan.k_advance_hint') },
		{ value: 'loan', label: t('loan.k_loan'), hint: t('loan.k_loan_hint') }
	]);
	// Its terms are fixed once an approved pay run recovered part of it.
	const locked = $derived(!!current?.recoveries.some((r) => r.status !== 'draft'));
</script>

<div class="stack">
	<div class="row between wrap">
		<p class="small muted grow">{t('loan.intro')}</p>
		<button class="btn primary" onclick={() => edit(null)} disabled={!employees.length}><Icon name="plus" size={18} />{t('loan.new')}</button>
	</div>
	<section class="card flush" aria-live="polite">
		{#if !loans}
			<div class="stack pad"><div class="skeleton" style="height: 48px"></div></div>
		{:else if !loans.length}
			<div class="empty"><h3>{t('loan.empty')}</h3><p>{t('loan.empty_sub')}</p></div>
		{:else}
			<ul class="list">
				{#each loans as l (l.id)}
					<li>
						<button type="button" class="list-item item" onclick={() => edit(l)}>
							<span class="grow stack tight">
								<span class="strong">{l.employee_name} · {tc('loank', l.kind)}</span>
								<span class="small muted">{date(l.date)} · {t('loan.instalment_line', { amount: money(l.instalment), month: monthLabel(l.start_month) + ' ' + l.start_month.slice(0, 4) })}</span>
							</span>
							<span class="stack tight end">
								<span class="strong num">{money(l.balance)}</span>
								{#if !l.consent_file}<span class="badge warn">{t('loan.no_consent')}</span>{:else if Number(l.balance) === 0}<span class="badge ok">{t('loan.repaid')}</span>{:else}<span class="small muted">{t('loan.of', { amount: money(l.amount) })}</span>{/if}
							</span>
							<Icon name="chevron" size={18} />
						</button>
					</li>
				{/each}
			</ul>
		{/if}
	</section>
</div>

<Modal bind:open title={form.id ? t('loan.edit') : t('loan.new')}>
	<form class="stack" onsubmit={save} novalidate>
		{#if locked}<div class="alert" role="status">{t('loan.locked')}</div>{/if}
		<Picker id="loan-emp" label={t('prl.employee')} bind:value={form.employee_id} options={people} disabled={!!form.id} error={errors.employee_id} />
		<div class="grid c2">
			<Picker id="loan-kind" label={t('loan.kind')} value={form.kind} options={kinds} onchange={(k) => (form.kind = k as LoanInput['kind'])} disabled={locked} error={errors.kind} />
			<Field id="loan-date" label={t('loan.date')} type="date" bind:value={form.date} disabled={locked} error={errors.date} />
			<Field id="loan-amount" label={t('loan.amount')} bind:value={form.amount} inputmode="decimal" dir="ltr" disabled={locked} error={errors.amount} />
			<Field id="loan-inst" label={t('loan.instalment')} bind:value={form.instalment} inputmode="decimal" dir="ltr" disabled={locked} hint={t('loan.instalment_hint')} error={errors.instalment} />
			<Field id="loan-start" label={t('loan.start_month')} type="month" bind:value={form.start_month} disabled={locked} error={errors.start_month} />
			<Field id="loan-from" label={t('loan.paid_from')} bind:value={form.paid_from} inputmode="numeric" dir="ltr" optional disabled={locked} hint={t('loan.paid_from_hint')} error={errors.paid_from} />
		</div>
		<div class="field">
			<label for="loan-consent">{t('loan.consent')}</label>
			<input id="loan-consent" type="file" accept="application/pdf,image/*" onchange={(e) => (consent = e.currentTarget.files?.[0] ?? null)} aria-describedby="loan-consent-hint" />
			<p id="loan-consent-hint" class="small muted">{form.consent_file && !consent ? t('loan.consent_on_file') : t('loan.consent_hint')}</p>
			{#if errors.consent_file}<p class="err small" role="alert">{tc('v', errors.consent_file)}</p>{/if}
		</div>
		<Field id="loan-note" label={t('prl.f_notes')} bind:value={form.note} optional error={errors.note} />
		{#if current?.recoveries.length}
			<section class="stack tight" aria-labelledby="loan-rec">
				<span id="loan-rec" class="section-title">{t('loan.recoveries')}</span>
				<ul class="list">
					{#each current.recoveries as r (r.run_id)}
						<li class="row between"><span>{monthLabel(r.month)} {r.month.slice(0, 4)}{#if r.kind === 'settlement'}{' · '}{t('stl.title')}{/if} <span class="badge">{tc('prlst', r.status)}</span></span><span class="num">{money(r.amount)}</span></li>
					{/each}
					<li class="row between strong"><span>{t('loan.balance')}</span><span class="num">{money(current.balance)}</span></li>
				</ul>
			</section>
		{/if}
		<div class="row between">
			{#if form.id && !current?.recoveries.length}<button type="button" class="btn ghost danger" onclick={remove}><Icon name="trash" size={18} />{t('common.delete')}</button>{:else}<span></span>{/if}
			<span class="row">
				<button type="button" class="btn" onclick={() => (open = false)}>{t('common.cancel')}</button>
				<button type="submit" class="btn primary" disabled={busy || !form.employee_id}>{t('common.save')}</button>
			</span>
		</div>
	</form>
</Modal>

<style>
	.pad {
		padding: var(--s2);
	}
	.item {
		width: 100%;
		border: 0;
		background: none;
		font: inherit;
		color: inherit;
		text-align: start;
		cursor: pointer;
	}
	.end {
		align-items: flex-end;
	}
	.wrap {
		flex-wrap: wrap;
		gap: var(--s1);
	}
	.err {
		color: var(--danger);
	}
</style>
