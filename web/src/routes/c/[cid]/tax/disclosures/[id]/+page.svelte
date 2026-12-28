<script lang="ts">
	// One voluntary disclosure (docs/TAX-FILING.md "Voluntary disclosures"): `new` prepares one for the filed return named
	// by `?kind=&start=`; a draft is edited, an owner or admin approves it and records its submission on EmaraTax.
	import { untrack } from 'svelte';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { ApiError, del, downloadBlob, get, getBlob, post, put } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { canWrite, errorText, fieldErrors, isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money } from '#lib/format.ts';
	import { uaeToday } from '#lib/dates.ts';
	import { decimalInput } from '#lib/calc.ts';
	import { accountName, type Account } from '#lib/ledger.ts';
	import type { Disclosure, DisclosureRow, Filing, ReturnCorrection } from '#lib/types.ts';
	import DisclosureAssessment from '#lib/components/DisclosureAssessment.svelte';
	import Field from '#lib/components/Field.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import Icon from '#lib/components/Icon.svelte';

	const cid = $derived(page.params.cid!);
	const id = $derived(page.params.id!);
	const isNew = $derived(id === 'new');
	const asked = page.url.searchParams.get('kind');
	let kind = $state(asked === 'excise' || asked === 'ct' ? asked : 'vat');
	let start = $state(page.url.searchParams.get('start') ?? '');
	let d = $state<Disclosure | null>(null);
	let filed = $state<Filing | null>(null);
	const period = $derived(d ?? filed);
	let error = $state('');
	let errors = $state<Record<string, string>>({});
	let busy = $state('');
	let accounts = $state<Account[]>([]);
	let form = $state({ rows: [] as DisclosureRow[], reason: '', refund_id: '', aware_on: uaeToday(), audit_notified: false, assessment_on: '', notes: '', book_to: '7900' });
	let submitOpen = $state(false);
	let assessment = $state<ReturnType<typeof DisclosureAssessment>>();
	let sub = $state({ reference: '', submitted_on: uaeToday() });

	const BOXES: Record<string, string[]> = {
		vat: ['1a', '1b', '1c', '1d', '1e', '1f', '1g', '2', '3', '4', '5', '6', '7', '9', '10'],
		excise: ['1', '2', '3', '4', '5', '7'],
		ct: ['taxable_income', 'revenue', 'losses_received']
	};
	// A Corporate Tax row corrects taxable income, or the Tax Losses received (less when the transferor corrected its return).
	const boxLabel = (b: string) => (b === 'taxable_income' ? t('vd.ct_income') : b === 'revenue' ? t('ct.pnl_revenue') : b === 'losses_received' ? t('ctx.lt_received') : b);
	// A Corporate Tax disclosure works the loss relief out again: the losses show next to the taxable income.
	const CT_ROWS = [
		['revenue', 'ct.pnl_revenue'],
		['interest_cap.carried_forward', 'vd.ct_interest'],
		['income_before_losses', 'ct.income_before_losses'],
		['losses.used', 'ct.loss.used'],
		['losses.created', 'ct.loss.created'],
		['losses.carried_forward', 'ct.loss.carried_forward'],
		['taxable_income', 'ct.taxable_income'],
		['tax_due', 'ct.tax_due'],
		['payable', 'ct.payable']
	] as const;
	const ctValue = (f: Record<string, unknown>, path: string) =>
		String(path.split('.').reduce<unknown>((v, k) => (v as Record<string, unknown> | undefined)?.[k], f) ?? '0');
	// Return schedules 17.2 (received) and 17.3 (transferred): a receiver's row names the transfer it reduces.
	type LossLine = { direction: 'in' | 'out'; company: string; name: string | null; trn: string | null; amount: string };
	const linesOf = (f: Record<string, unknown> | null | undefined) => (f?.loss_transfers as { lines?: LossLine[] } | undefined)?.lines ?? [];
	const lineName = (l: LossLine) => l.name ?? l.trn ?? l.company;
	// A new disclosure has no figures yet: the transfers are the filed return's.
	const donors = $derived(linesOf(d?.before ?? (filed?.ct as Record<string, unknown> | undefined)).filter((l) => l.direction === 'in'));
	const mayRecord = $derived(d && (!d.last_submission || d.last_submission >= d.aware_on));
	const editable = $derived(canWrite() && !d?.unsupported && (isNew || (!!d && d.status !== 'submitted')));
	/** The form as a disclosure holds it (the server leaves a box out that is not ticked; its checkbox writes `false`). */
	const formOf = (x: Disclosure) => ({ rows: x.rows.map((r) => ({ ...r, online: !!r.online })), reason: x.reason, refund_id: x.refund_id ?? '', aware_on: x.aware_on, audit_notified: x.audit_notified, assessment_on: x.assessment_on ?? '', notes: x.notes ?? '', book_to: x.book_to ?? '' });
	// The day the FTA's assessment was received after an audit notice: the 2021 rule's monthly penalty runs to it
	// (disclosures.rs `penalty`), so VAT and Excise only.
	const assessable = $derived(form.audit_notified && kind !== 'ct');
	// What is submitted is what was approved: a changed form is saved (back to draft) and approved again first.
	const unsaved = $derived(!!d && JSON.stringify(form) !== JSON.stringify(formOf(d)));

	$effect(() => {
		const [c, i] = [cid, id];
		untrack(async () => {
			error = '';
			d = null;
			filed = null;
			try {
				accounts = await get<Account[]>(`/api/companies/${c}/ledger/accounts`).catch(() => []);
				if (i === 'new') {
					form.book_to = kind === 'ct' ? '8000' : '7900';
					form.rows = [{ box: BOXES[kind][0], amount: '', vat: '', note: '' }];
					filed = await get<Filing>(`/api/companies/${c}/filings/${kind}/${encodeURIComponent(start)}`);
					return;
				}
				d = await get<Disclosure>(`/api/companies/${c}/disclosures/${i}`);
				kind = d.kind;
				start = d.period_start;
				form = formOf(d);
			} catch (e) {
				error = errorText(e);
			}
		});
	});

	// As the server takes them (disclosures.rs `checked`): expense accounts, and asset accounts other than cash and bank
	// (10xx), e.g. 1310 Input VAT suspended for deferred input tax recovered; the tax payable accounts are liabilities.
	const bookOptions = $derived([
		{ value: '', label: t('vd.book_none') },
		...accounts
			.filter((a) => a.type === 'expense' || (a.type === 'asset' && !a.code.startsWith('10')))
			.map((a) => ({ value: a.code, label: `${a.code} · ${accountName(a)}` }))
	]);
	const kindLabel = (k: string) => (k === 'vat' ? t('tx.vat_return') : k === 'excise' ? t('tx.excise_return') : t('tx.ct_return'));
	const dec = (v: string) => decimalInput(v.trim() || '0').trim();
	const body = () => ({
		rows: form.rows.map((r) => ({ ...r, amount: dec(r.amount), vat: kind === 'ct' ? '0' : dec(r.vat), note: r.note.trim(), company: r.box === 'losses_received' ? r.company || undefined : undefined })),
		reason: form.reason,
		aware_on: form.aware_on,
		refund_id: form.refund_id || undefined,
		audit_notified: form.audit_notified,
		assessment_on: assessable ? form.assessment_on || undefined : undefined,
		notes: form.notes.trim() || undefined,
		book_to: form.book_to || undefined
	});

	/** Shows why `e` refused a change; a disclosure changed meanwhile (`409 disclosure_changed`: edited, approved or
	 * assessed by another member, or its figures moved by another disclosure) is shown as it is now, to review first. */
	function refused(e: unknown) {
		toastError(e);
		if (!(e instanceof ApiError && e.error === 'disclosure_changed')) return;
		submitOpen = false;
		get<Disclosure>(`/api/companies/${cid}/disclosures/${id}`).then((x) => ((d = x), (form = formOf(x))), () => {});
	}

	/** Saves the form: `true` when saved. */
	async function save(quiet = false) {
		busy = 'save';
		errors = {};
		try {
			if (isNew) {
				const made = await post<Disclosure>(`/api/companies/${cid}/filings/${kind}/${start}/disclosures`, body());
				toast(t('vd.saved'));
				await goto(`/c/${cid}/tax/disclosures/${made.id}`, { replaceState: true });
			} else {
				d = await put<Disclosure>(`/api/companies/${cid}/disclosures/${id}`, { ...body(), revision: d?.revision });
				form = formOf(d);
				if (!quiet) toast(t('vd.saved'));
			}
			return true;
		} catch (e) {
			errors = fieldErrors(e);
			if (!Object.keys(errors).length) refused(e);
			return false;
		} finally {
			busy = '';
		}
	}

	async function act(what: 'approve' | 'submit') {
		if (what === 'approve') {
			// What is approved is what the screen shows: edits are saved, and their figures shown, before the question.
			if (editable && unsaved && !(await save(true))) return;
			if (!(await ask({ title: t('vd.approve_q'), body: t('vd.approve_body'), confirm: t('vd.approve') }))) return;
		}
		busy = what;
		errors = {};
		try {
			// The version and figures this screen shows (`409 disclosure_changed` otherwise): approved as shown, submitted as
			// approved.
			const body = what === 'submit' ? { ...sub, tax_assessment: assessment?.answer(), revision: d?.revision } : { revision: d?.revision };
			d = await post<Disclosure>(`/api/companies/${cid}/disclosures/${id}/${what}`, body);
			form = formOf(d);
			submitOpen = false;
		} catch (e) {
			if (e instanceof ApiError && e.error === 'disclosure_changed') {
				refused(e);
				return;
			}
			errors = fieldErrors(e);
			if (!Object.keys(errors).length) {
				if (what === 'submit') errors.submit = errorText(e);
				else toastError(e);
			}
		} finally {
			busy = '';
		}
	}

	// The penalty as recording the submission on the day entered would book it (its rule, months and whether it is an
	// estimate), shown before it is recorded; the latest day asked wins over a slower earlier answer.
	let preview = $state<{ on: string; assessment_required: boolean; penalty: Disclosure['penalty'] } | null>(null);
	let previewSeq = 0;
	$effect(() => {
		if (!submitOpen || d?.status !== 'approved') return;
		const on = sub.submitted_on;
		const n = ++previewSeq;
		untrack(async () => {
			try {
				const x = await get<Disclosure>(`/api/companies/${cid}/disclosures/${id}?submitted_on=${encodeURIComponent(on)}`);
				if (n === previewSeq) [preview, errors] = [{ on, assessment_required: x.assessment_required, penalty: x.penalty }, {}];
			} catch (e) {
				if (n === previewSeq) [preview, errors] = [null, fieldErrors(e)];
			}
		});
	});

	// After a submission whose penalty was estimated (the 2021 rule after an audit notice): the assessment's day.
	let assessedOn = $state('');
	async function recordAssessment(e: SubmitEvent) {
		e.preventDefault();
		busy = 'assess';
		errors = {};
		try {
			// Recorded once: another member's recorded meanwhile is shown instead (`409 disclosure_changed`).
			d = await post<Disclosure>(`/api/companies/${cid}/disclosures/${id}/assessment`, { assessment_on: assessedOn, revision: d?.revision });
			form = formOf(d);
			toast(t('vd.saved'));
		} catch (err) {
			errors = fieldErrors(err);
			if (!Object.keys(errors).length) refused(err);
		} finally {
			busy = '';
		}
	}

	async function remove() {
		const revision = d?.revision ? `?revision=${encodeURIComponent(d.revision)}` : '';
		if (!(await ask({ title: t('vd.delete_q'), danger: true }))) return;
		try {
			await del(`/api/companies/${cid}/disclosures/${id}${revision}`);
			await goto(`/c/${cid}/tax?tab=disclosures`);
		} catch (e) {
			toastError(e);
		}
	}

	async function download(format: string) {
		try {
			downloadBlob(await getBlob(`/api/companies/${cid}/disclosures/${id}/export?format=${format}`), `VD-${kind}-${start}.${format}`);
		} catch (e) {
			toastError(e);
		}
	}

	type BoxRow = { box: string; amount?: string | null; vat?: string | null; value?: string | null; tax?: string | null };
	const boxesOf = (f: Record<string, unknown> | undefined) => ((f?.boxes as BoxRow[] | undefined) ?? []);
	const amount = (b: BoxRow | undefined) => (b ? (b.amount ?? b.value ?? null) : null);
	const tax = (b: BoxRow | undefined) => (b ? (b.vat ?? b.tax ?? null) : null);
	const changed = (k: string) => form.rows.some((r) => r.box === k);
</script>

<svelte:head><title>{t('vd.title')} · {t('app.name')}</title></svelte:head>

{#snippet penaltyLine(p: Disclosure['penalty'])}
	{#if p.rule === '2021'}
		{p.audit ? t('vd.penalty_2021_audit', { months: p.months, amount: money(p.amount) }) : t('vd.penalty_2021', { rate: Math.round(Number(p.rate) * 100), amount: money(p.amount) })}
		{#if p.provisional}<span class="badge warn">{t('vd.provisional')}</span>{/if}
	{:else}
		{t('vd.penalty_line', { months: p.months, audit: p.audit ? t('vd.penalty_audit') : '', amount: money(p.amount) })}
	{/if}
{/snippet}

<div class="page narrow">
	<div class="page-head">
		<div class="stack tight">
			<a class="small" href="/c/{cid}/tax?tab=disclosures"><span class="back-arrow">←</span> {t('vd.title')}</a>
			<h1>{isNew ? t('vd.new_title') : t('fa.disclosure')}</h1>
			{#if period}<p class="muted small">{t('vd.of', { kind: kindLabel(kind), from: date(period.reporting_start ?? period.period_start), to: date(period.reporting_end ?? period.period_end) })}</p>{/if}
		</div>
		{#if d}<span class="badge {d.status === 'submitted' ? 'ok' : d.status === 'approved' ? 'info' : ''}">{tc('vd.st', d.status)}</span>{/if}
	</div>

	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !isNew && !d}
		<div class="stack">{#each [1, 2] as i (i)}<div class="skeleton" style="height: 160px"></div>{/each}</div>
	{:else}
		<div class="stack loose">
			{#if d}
				<section class="card stack">
					<div class="alert {d.route === 'required' || d.route === 'time_barred' ? 'warn' : 'info'}" role="status">{t(`vd.route.${d.route}`)}</div>
					{#if d.changed_since_approval}<div class="alert warn" role="status">{t('vd.changed_since_approval')}</div>{/if}
					{#if d.rd_overused?.length}
						<div class="alert warn" role="status">{t('vd.rd_overused', { periods: d.rd_overused.map((x) => `${date(x.period_start)} (${money(x.amount)})`).join(', ') })}</div>
					{/if}
					{#if d.relief_lost?.length}<div class="alert warn" role="status">{t('vd.relief_lost', { periods: d.relief_lost.map((x) => date(x)).join(', ') })}</div>{/if}
					{#if d.before.corrected_in_returns && d.status !== 'submitted'}<p class="small muted">{t('vd.in_returns', { amount: money(String(d.before.corrected_in_returns)) })}</p>{/if}
					{#if Array.isArray(d.before.corrections_in_returns)}
						<div class="stack tight">
							<span class="small strong">{t('vd.corrected_before')}</span>
							<ul class="small">
								{#each d.before.corrections_in_returns as ReturnCorrection[] as x, i (i)}
									<li>{t('vd.corrected_row', { end: date(x.return_end), box: x.box, amount: money(x.amount), vat: money(x.vat) })}{#if x.note}{' · '}<bdi>{x.note}</bdi>{/if}</li>
								{/each}
							</ul>
						</div>
					{/if}
					{#if d.transfers_reduced?.length}
						<div class="alert warn stack tight" role="status">
							<span>{t('vd.transfers_reduced')}</span>
							<ul class="small">
								{#each d.transfers_reduced as x (x.company)}
									<li><bdi>{x.name ?? x.trn ?? x.company}</bdi>: <span class="num">{money(x.filed)}</span> → <span class="num">{money(x.corrected)}</span></li>
								{/each}
							</ul>
						</div>
					{/if}
					<dl class="facts">
						<dt>{t('vd.difference')}</dt>
						<dd class="num">{money(d.difference)}</dd>
						{#if d.status === 'submitted'}
							<dt>{t('vd.submitted_on')}</dt>
							<dd>{date(d.submitted_on ?? '')} · <span dir="ltr">{d.reference}</span></dd>
							<dt>{t('vd.payment_due')}</dt>
							<dd>{date(d.payment_due ?? '')} · {d.paid ? t('vd.paid') : t('vd.unpaid', { amount: money(d.outstanding ?? d.difference) })}</dd>
						{:else if d.deadline}
							<dt>{t('vd.deadline')}</dt>
							<dd>{date(d.deadline)}</dd>
						{/if}
						<dt>{t('vd.penalty')}</dt>
						<dd>{@render penaltyLine(d.penalty)}</dd>
						{#if d.penalty.provisional && !(d.status === 'submitted' && isAdmin())}<dd class="full small muted">{t('vd.provisional_hint')}</dd>{/if}
					</dl>
					{#if d.status === 'submitted' && d.penalty.provisional && isAdmin()}
						<form class="stack tight" onsubmit={recordAssessment} novalidate>
							<p class="small muted">{t('vd.assessment_record_hint')}</p>
							<div class="row wrap assess">
								<Field id="vd-assessed-late" label={t('vd.assessment_on')} type="date" bind:value={assessedOn} min={d.submitted_on ?? undefined} max={uaeToday()} error={errors.assessment_on} />
								<button class="btn" type="submit" disabled={!!busy || !assessedOn}>{busy === 'assess' ? t('common.loading') : t('vd.assessment_record')}</button>
							</div>
						</form>
					{/if}
				</section>

				<section class="card flush">
					<div class="table-wrap">
						<table class="table">
							<thead>
								<tr>
									<th>{t('vd.box')}</th>
									<th class="num">{t('vd.before')}</th>
									<th class="num">{t('vd.after')}</th>
								</tr>
							</thead>
							<tbody>
								{#if kind === 'ct'}
									{#each CT_ROWS as [k, label] (k)}
										<tr class:hl={k === 'taxable_income' || k === 'payable'}>
											<td>{t(label)}</td>
											<td class="num nowrap">{money(ctValue(d.before, k))}</td>
											<td class="num nowrap">{money(ctValue(d.after, k))}</td>
										</tr>
									{/each}
									{#each linesOf(d.before) as l, i (l.direction + l.company)}
										{@const a = linesOf(d.after)[i]}
										<tr class:hl={Number(a?.amount ?? 0) !== Number(l.amount)}>
											<td>{t(l.direction === 'in' ? 'vd.lt_from' : 'vd.lt_to', { name: lineName(l) })}</td>
											<td class="num nowrap">{money(l.amount)}</td>
											<td class="num nowrap">{money(a?.amount ?? '0')}</td>
										</tr>
									{/each}
								{:else}
									{#each boxesOf(d.before) as b, i (b.box)}
										{@const a = boxesOf(d.after)[i]}
										<tr class:hl={changed(b.box)}>
											<td>{b.box}</td>
											<td class="num nowrap">{#if amount(b) !== null}<span class="cell-line">{money(amount(b) ?? '0')}</span>{/if}{#if tax(b) !== null}<span class="cell-line small muted">{money(tax(b) ?? '0')}</span>{/if}</td>
											<td class="num nowrap">{#if amount(a) !== null}<span class="cell-line">{money(amount(a) ?? '0')}</span>{/if}{#if tax(a) !== null}<span class="cell-line small muted">{money(tax(a) ?? '0')}</span>{/if}</td>
										</tr>
									{/each}
								{/if}
							</tbody>
						</table>
					</div>
				</section>
			{/if}

			<section class="card stack">
				<div class="stack tight">
					<h2>{t('vd.rows')}</h2>
					{#if d?.unsupported}<p class="alert warn">{t('vd.qfzp')}</p>{/if}
					<p class="small muted">{kind === 'ct' ? t('vd.ct_hint') : t('vd.rows_hint')}</p>
				</div>
				{#each form.rows as r, i (i)}
					<div class="grid {kind === 'ct' ? 'c2 ct' : 'c3'} row-item">
						<Field id="vd-box-{i}" label={t('vd.box')} bind:value={() => r.box, (v) => { r.box = v; if (!/^1[a-g]$/.test(v)) r.online = undefined; }} options={BOXES[kind].map((b) => ({ value: b, label: boxLabel(b) }))} disabled={!editable} error={errors[`rows.${i}.box`]} />
						<Field id="vd-amount-{i}" label={t('vd.amount')} bind:value={r.amount} inputmode="decimal" readonly={!editable} error={errors[`rows.${i}.amount`]} />
						{#if kind !== 'ct'}<Field id="vd-tax-{i}" label={t('vd.tax')} bind:value={r.vat} inputmode="decimal" readonly={!editable} error={errors[`rows.${i}.vat`]} />{/if}
						{#if kind === 'ct' && r.box === 'losses_received'}
							<div class="span3"><Field id="vd-from-{i}" label={t('ctx.lt_from_label')} bind:value={r.company} options={donors.map((l) => ({ value: l.company, label: lineName(l) }))} placeholder={donors.length ? '—' : t('ctx.lt_none')} disabled={!editable} error={errors[`rows.${i}.company`]} /></div>
						{/if}
						{#if kind === 'vat' && /^1[a-g]$/.test(r.box)}
							<label class="check span3"><input type="checkbox" bind:checked={r.online} disabled={!editable} /><span>{t('vc.online')}</span></label>
						{/if}
						<div class="span3"><Field id="vd-note-{i}" label={t('vd.note')} bind:value={r.note} optional maxlength={300} readonly={!editable} error={errors[`rows.${i}.note`]} /></div>
						{#if editable && form.rows.length > 1}
							<div class="row end span3"><button type="button" class="btn ghost sm" onclick={() => (form.rows = form.rows.filter((_, k) => k !== i))}>{t('vc.remove')}</button></div>
						{/if}
					</div>
				{/each}
				{#if errors.rows}<span class="err">{tc('v', errors.rows)}</span>{/if}
				{#if editable}<div><button type="button" class="btn" onclick={() => (form.rows = [...form.rows, { box: BOXES[kind][0], amount: '', vat: '', note: '' }])}>{t('vd.add_row')}</button></div>{/if}
			</section>

			<section class="card stack">
				<Field id="vd-reason" label={t('vd.reason')} type="textarea" rows={3} bind:value={form.reason} maxlength={2000} readonly={!editable} error={errors.reason} />
				<div class="grid c2">
					<Field id="vd-aware" label={t('vd.aware_on')} type="date" bind:value={form.aware_on} readonly={!editable} error={errors.aware_on} />
					<Field id="vd-book" label={t('vd.book_to')} bind:value={form.book_to} options={bookOptions} disabled={!editable} hint={t('vd.book_hint')} error={errors.book_to} />
				</div>
				{#if d?.refunds?.length}
					<Field id="vd-refund" label={t('vd.overclaim')} optional disabled={!editable} bind:value={form.refund_id}
						options={[{ value: '', label: '—' }, ...d.refunds.map((r) => ({
							value: r.id, label: [date(r.on_date), r.reference || r.id.slice(-8), r.decided_on ? t('vd.decision', { day: date(r.decided_on) }) : ''].filter(Boolean).join(' · ')
						}))]} hint={t('vd.refund_hint')} />
				{/if}
				<label class="check"><input type="checkbox" bind:checked={form.audit_notified} disabled={!editable} /><span>{t('vd.audit')}</span></label>
				<p class="small muted">{t('vd.audit_hint')}</p>
				{#if assessable}
					<div class="grid c2">
						<Field id="vd-assessed" label={t('vd.assessment_on')} type="date" bind:value={form.assessment_on} optional max={uaeToday()} readonly={!editable} hint={t('vd.assessment_hint')} error={errors.assessment_on} />
					</div>
				{/if}
				<Field id="vd-notes" label={t('vd.notes')} type="textarea" rows={2} bind:value={form.notes} optional maxlength={4000} readonly={!editable} error={errors.notes} />
			</section>

			<div class="row end wrap">
				{#if d}
					{#each ['csv', 'xlsx', 'pdf', 'json'] as f (f)}<button class="btn ghost" onclick={() => download(f)}><Icon name="download" size={16} />{f.toUpperCase()}</button>{/each}
				{/if}
				{#if canWrite() && d && d.status !== 'submitted'}<button class="btn ghost" onclick={remove}>{t('vd.delete')}</button>{/if}
				{#if editable}
					<button class="btn {d?.status === 'draft' && isAdmin() ? '' : 'primary'}" onclick={() => save()} disabled={!!busy}>{busy === 'save' ? t('common.loading') : t('vd.save')}</button>
				{/if}
				<!-- Approved, then its figures changed (another disclosure of the return submitted first): approved again. -->
				{#if isAdmin() && !d?.unsupported && (d?.status === 'draft' || d?.changed_since_approval) && mayRecord}<button class="btn primary" onclick={() => act('approve')} disabled={!!busy}>{t('vd.approve')}</button>{/if}
				{#if isAdmin() && !d?.unsupported && d?.status === 'approved' && !d.changed_since_approval && mayRecord}<button class="btn primary" onclick={() => { sub = { reference: '', submitted_on: uaeToday() }; errors = {}; submitOpen = true; }} disabled={unsaved} aria-describedby={unsaved ? 'vd-unsaved' : undefined}>{t('vd.submit')}</button>{/if}
			</div>
			{#if isAdmin() && !d?.unsupported && d?.status === 'approved' && unsaved}<p id="vd-unsaved" class="small muted unsaved">{t('vd.submit_unsaved')}</p>{/if}
		</div>
	{/if}
</div>

<Modal bind:open={submitOpen} title={t('vd.submit_title')}>
	<div class="stack">
		{#if errors.submit}<div class="alert danger" role="alert">{errors.submit}</div>{/if}
		<Field id="vd-ref" label={t('vd.reference')} bind:value={sub.reference} maxlength={60} dir="ltr" error={errors.reference} />
		{#if d?.last_submission && d.last_submission < uaeToday()}
			<p class="alert warn">{t('vd.recorded_limit', { day: date(d.last_submission) })}</p>
		{/if}
		<Field min={d?.aware_on} max={d?.last_submission && d.last_submission < uaeToday() ? d.last_submission : uaeToday()} id="vd-on" label={t('vd.submitted_on')} type="date" bind:value={sub.submitted_on} error={errors.submitted_on} />
		{#if preview?.on === sub.submitted_on}
			{#if preview.assessment_required}
				<DisclosureAssessment bind:this={assessment} {errors} />
			{/if}
			<div class="stack tight" role="status">
				<span class="label">{t('vd.penalty_on', { date: date(preview.on) })}</span>
				<span>{@render penaltyLine(preview.penalty)}</span>
				{#if preview.penalty.provisional}<span class="small muted">{t('vd.provisional_hint')}</span>{/if}
			</div>
		{/if}
		<div class="row end">
			<button class="btn" onclick={() => (submitOpen = false)}>{t('common.cancel')}</button>
			<button class="btn primary" onclick={() => act('submit')} disabled={!!busy || preview?.on !== sub.submitted_on}>{busy === 'submit' ? t('common.loading') : t('vd.submit')}</button>
		</div>
	</div>
</Modal>

<style>
	.unsaved {
		text-align: end;
	}
	.cell-line {
		display: block;
	}
	.nowrap {
		white-space: nowrap;
	}
	.facts {
		display: grid;
		/* The labels keep their width; a long value (the penalty's rule) wraps beside them. */
		grid-template-columns: auto minmax(0, 1fr);
		gap: 6px var(--s2);
		margin: 0;
	}
	.facts dd {
		margin: 0;
		text-align: end;
	}
	.assess {
		align-items: flex-end;
	}
	.facts dd.full {
		grid-column: 1 / -1;
	}
	.row-item {
		padding-block-end: var(--s2);
		border-block-end: 1px solid var(--border);
	}
	/* A Corporate Tax row's box names are long ("Losses received from a group company"): the box takes more room. */
	@media (min-width: 640px) {
		.row-item.ct {
			grid-template-columns: minmax(0, 3fr) minmax(0, 2fr);
		}
	}
	.span3 {
		grid-column: 1 / -1;
	}
	tr.hl td {
		background: var(--warn-soft);
	}
	.wrap {
		flex-wrap: wrap;
		gap: var(--s1);
	}
</style>
