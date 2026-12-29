<script lang="ts">
	import { untrack } from 'svelte';
	import { filingInstalled, type FilingPlugin } from '#lib/plugins.ts';
	import { page } from '$app/state';
	import { ApiError, downloadBlob, get, getBlob, post, put } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { guardUnsaved } from '#lib/unsaved.ts';
	import { app, canWrite, errorText, fieldErrors, isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, dateTime, money, num } from '#lib/format.ts';
	import { uaeToday } from '#lib/dates.ts';
	import { automaticAdjustment, sumAmounts } from '#lib/calc.ts';
	import { isDate, isDecimal } from '#lib/validators.ts';
	import { badAmounts, decimalInput } from '#lib/calc.ts';
	import { ctAdjustmentEntries, rdBody, rdErrors, rdInputs, trueUpNotes, trueUpShare, type ForeignSource, type IpAsset, type ParticipationIncome } from '#lib/ct.ts';
	import CtComputation from '#lib/components/CtComputation.svelte';
	import CtEmaraTax from '#lib/components/CtEmaraTax.svelte';
	import QfzpSection from '#lib/components/QfzpSection.svelte';
	import RdCredit from '#lib/components/RdCredit.svelte';
	import ExciseReturn from '#lib/components/ExciseReturn.svelte';
	import VatRecoveryCard from '#lib/components/VatRecoveryCard.svelte';
	import VatCorrections from '#lib/components/VatCorrections.svelte';
	import VatBoxEntries from '#lib/components/VatBoxEntries.svelte';
	import VatAccountsCard from '#lib/components/VatAccountsCard.svelte';
	import PreviousAppFigures from '#lib/components/PreviousAppFigures.svelte';
	import UnregisteredSales from '#lib/components/UnregisteredSales.svelte';
	import { previousBody, previousDays, previousForm, type PreviousForm } from '#lib/previousapp.ts';
	import FilingSettlement from '#lib/components/FilingSettlement.svelte';
	import EmaraTaxTemplate from '#lib/components/EmaraTaxTemplate.svelte';
	import CtErrors from '#lib/components/CtErrors.svelte';
	import {
		checkLinks,
		NO_LINK_CHECKS,
		PERIOD_CHECKS,
		FTA_PREFILLED_BOXES,
		NON_POSITIVE_ADJUSTMENT_BOXES,
		VAT_ADJUSTABLE_BOXES,
		type AiSettings,
		type BoxFigure,
		type CtInputs,
		type Filing,
		type FilingProvider,
		type ImportAdjustment,
		type TaxSettings,
		type UnregisteredSale,
		type VatBox,
		type VatBoxId,
		type VatCorrection
	} from '#lib/types.ts';
	import Field from '#lib/components/Field.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import PluginActions from '#lib/components/PluginActions.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import PayrollLeftOut from '#lib/components/PayrollLeftOut.svelte';

	const cid = $derived(page.params.cid!);
	const kind = $derived(page.params.kind === 'ct' ? 'ct' : page.params.kind === 'excise' ? 'excise' : 'vat');
	/** Excise return rows the user enters (docs/EXCISE.md "Return"). */
	const EXCISE_ADJUSTABLE = ['5_value', '5', '7'];
	const start = $derived(page.params.start!);
	const base = $derived(`/api/companies/${cid}/filings/${kind}/${start}`);

	let f = $state<Filing | null>(null);
	let periodEnd = $derived(f?.reporting_end ?? f?.period_end ?? '');
	let periodOpen = $derived(periodEnd >= uaeToday());
	let error = $state('');
	let busy = $state<string | false>(false);
	// EX203D rows of an excise return (box 5).
	let stockpile = $state<NonNullable<Filing['stockpile']>>([]);
	let adj = $state<Record<string, string>>({});
	let adjErrors = $state<Record<string, string>>({});
	let corrections = $state<VatCorrection[]>([]);
	let ctErrors = $state<{ period: string; increase: string; revenue?: string; description: string }[]>([]);
	let corrErrors = $state<Record<string, string>>({});
	let notes = $state('');
	let sbr = $state(false);
	let ctIn = $state<CtInputs>({ basis: 'accrual', cash_basis_approved: false, loss_continuity: null, turnover: '' });
	let refund = $state(false);
	// Boxes 2 and 6 as EmaraTax prefills them, and box 7 (sent only once edited: older returns keep a VAT-only box 7).
	const blank = () => ({ amount: '', vat: '' });
	let pre2 = $state<BoxFigure>(blank());
	let pre6 = $state<BoxFigure>(blank());
	let box7 = $state<ImportAdjustment>({ amount: '', vat: '', reference: '', note: '' });
	let box7Dirty = $state(false);
	// Figures of the previous app for the days of the period before the cut-over.
	let previous = $state<PreviousForm>({});
	let tourist = $state(false);
	let aiEnabled = $state(false);
	let provider = $state<FilingProvider['provider']>('manual');
	let integrators = $state<FilingPlugin[]>([]);
	const canSubmit = $derived(provider === 'http' || filingInstalled(provider, integrators));

	let confirming = $state<string | null>(null);
	let confirmNote = $state('');
	let filedOpen = $state(false);
	const blankMark = () => ({ reference: '', filed_at: uaeToday(), paid_at: '', accept_changes: false });
	let filed = $state(blankMark());
	/** Another return filed since took the corrections over the limit: filed all the same only when the FTA has it so. */
	let overLimit = $state(false);
	let filedErrors = $state<Record<string, string>>({});

	/** Shows `next`, the return as stored after a request. `sent`: the form when the request left (saved then, or the
	 * body a save sent). What was typed while it was pending stays on the form, unsaved, as long as the return can be
	 * edited: a reload (a save, a classification, a confirmation) never takes back what was typed meanwhile. */
	function apply(next: Filing, sent = loaded) {
		if (f && sent && JSON.stringify(body()) !== sent && canWrite() && (next.status === 'open' || next.status === 'in_review')) {
			f = next;
			loaded = sent;
			return;
		}
		stockpile = next.stockpile?.map((r) => ({ ...r })) ?? [];
		f = next;
		const a: Record<string, string> = { ...next.adjustments };
		// Box 7 is entered in its VAT column: the form has no adjustment column there. Box 9's input is the
		// manual part only: the partial exemption and capital assets adjustments are added by the server.
		const washUp = washUpOf(next);
		const unpaid = next.vat?.input_vat;
		// Boxes 1a–1g: bad-debt relief is added by the server too (docs/TAX-FILING.md "Bad debt relief").
		const relief: Record<string, string | undefined> = next.vat?.bad_debt_relief ?? {};
		const auto = (box: string) => (box === '9' && (Number(washUp) || Number(unpaid?.box9) || Number(unpaid?.box10))) || !!relief[box as VatBoxId];
		for (const b of next.vat?.boxes ?? []) {
			if (b.box === '7') continue; // its own fields (box 7 below); a return stored before keeps adjustments['7']
			const v = auto(b.box) || (next.vat?.emirate_split && /^1[a-g]$/.test(b.box)) ? '0.00' : b.adjustment;
			if (VAT_ADJUSTABLE_BOXES.includes(b.box) && v !== null) a[b.box] ??= v;
		}
		for (const row of next.vat?.emirate_split ?? []) {
			if (row.box.endsWith('_online')) a[row.box] ??= '0.00';
		}
		adj = a;
		pre2 = { ...blank(), ...next.prefilled?.['2'] };
		pre6 = { ...blank(), ...next.prefilled?.['6'] };
		const legacy7 = next.adjustments?.['7'];
		box7 = next.box7
			? { ...next.box7, reference: next.box7.reference ?? '' }
			: { amount: legacy7 ? '0' : '', vat: legacy7 ?? '', reference: '', note: '' };
		box7Dirty = false;
		previous = previousForm(next);
		corrections = (next.corrections ?? []).map((c) => ({ ...c, online: !!c.online })); // as its checkbox writes it: nothing changed yet
		ctErrors = (next.ct_errors ?? []).map((x) => ({ ...x }));
		notes = next.notes ?? '';
		sbr = next.ct?.sbr_elected ?? false;
		if (next.ct) {
			// Every input the return holds goes back with a save (the server keeps the group's loss transfers itself).
			const i = $state.snapshot(next.ct.inputs) as CtInputs;
			ctIn = {
				...i,
				basis: i.basis ?? next.ct.basis_requested,
				cash_basis_approved: !!i.cash_basis_approved,
				basis_change_approved: !!i.basis_change_approved,
				loss_continuity: i.loss_continuity ?? null,
				turnover: i.turnover ?? '',
				qfzp_conditions: { ...(i.qfzp_conditions ?? {}) },
				foreign_tax: (i.foreign_tax ?? []).map((x) => ({ ...x, income: x.income ?? '', evidence: x.evidence ?? '' })),
				participation_income: i.participation_income ?? [],
				ip_assets: i.ip_assets ?? [],
				qfzp_opex: i.qfzp_opex ?? '',
				qfzp_capex: i.qfzp_capex ?? '',
				rd: rdInputs(i.rd, next.ct.rd)
			};
		}
		refund = next.vat?.refund_requested ?? false;
		loaded = JSON.stringify(body());
	}

	$effect(() => {
		const path = base;
		untrack(async () => {
			f = null;
			provider = 'manual';
			integrators = [];
			error = '';
			try {
				apply(await get<Filing>(path));
			} catch (e) {
				error = errorText(e);
			}
			// Optional context: hide AI / integrator actions when these can't be read.
			get<AiSettings>(`/api/companies/${cid}/ai`).then((s) => (aiEnabled = s.ai_enabled && s.provider !== 'none'), () => {});
			if (isAdmin()) get<FilingProvider>(`/api/companies/${cid}/filing-provider`).then(async (s) => {
				const choices = s.provider.startsWith('plugin:')
					? await get<FilingPlugin[]>(`/api/companies/${cid}/plugins/providers?kind=filing`).catch(() => [])
					: [];
				if (path === base) {
					integrators = choices;
					provider = s.provider;
				}
			}, () => {});
			get<TaxSettings>(`/api/companies/${cid}/tax-settings`).then((s) => (tourist = !!s.tourist_refund_scheme), () => {});
		});
	});

	const editable = $derived(!!f && canWrite() && (f.status === 'open' || f.status === 'in_review'));
	const allConfirmed = $derived(!!f && f.checklist.every((c) => c.confirmed_by));
	const steps = ['open', 'in_review', 'approved', 'filed'] as const;
	const stepIdx = $derived(!f ? 0 : f.status === 'submitted' ? 3 : steps.indexOf(f.status as (typeof steps)[number]));
	const boxes = $derived(new Map<VatBoxId, VatBox>((f?.vat?.boxes ?? []).map((b) => [b.box, b])));
	const groups: { title: Parameters<typeof t>[0]; ids: VatBoxId[] }[] = [
		{ title: 'fw.group_out', ids: ['1a', '1b', '1c', '1d', '1e', '1f', '1g', '2', '3', '4', '5', '6', '7', '8'] },
		{ title: 'fw.group_in', ids: ['9', '10', '11'] },
		{ title: 'fw.group_net', ids: ['12', '13', '14'] }
	];
	const payable = $derived(Number(f?.vat?.payable ?? 0));
	/** Box 9's adjustment worked out by the server: partial exemption, and in a VAT group's return the last tax year of
	 * members before they joined. */
	const washUpOf = (x: Filing | null) => sumAmounts([x?.vat?.recovery?.adjustment ?? '0', ...(x?.vat?.member_years ?? []).map((y) => y.adjustment)]);
	const washUp = $derived(Number(washUpOf(f)) ? washUpOf(f) : null);
	/** What the previous app's figures add to box `id`, one row a company (and for its e-commerce supplies). */
	const previousIn = (id: string) =>
		(f?.vat?.previous_app ?? []).flatMap((x) => x.boxes.filter((b) => b.box === id || b.box === `${id}_online`).map((b) => ({ ...b, key: `${x.company} ${b.box}` })));
	const memberName = (id: string) => app.me?.companies.find((c) => c.id === id)?.name ?? id;
	// What bills' input VAT changes add to box 9's adjustment column, the reverse charge's too: the inputs have no other
	// (docs/TAX-FILING.md "Unpaid bills").
	const billsAdj = (id: string) => {
		const v = f?.vat?.input_vat;
		const sum = id === '9' && v ? sumAmounts([v.box9, v.box10]) : '0';
		return Number(sum) ? sum : null;
	};

	/** Runs an action on the return: `true` when done, else the error is shown (and passed to `onerror`). */
	async function act(name: string, fn: () => Promise<Filing | void>, msg?: string, onerror?: (e: unknown) => void) {
		// An action works on the return as stored and shows it afterwards: what the form shows is saved first, so an
		// approval covers it and no edit is lost.
		if (unsaved && !(await save())) return false;
		busy = name;
		try {
			const next = await fn();
			if (next) apply(next);
			if (msg) toast(msg);
			return true;
		} catch (e) {
			onerror?.(e);
			refused(e);
			return false;
		} finally {
			busy = false;
		}
	}

	function validateAdj() {
		const errs: Record<string, string> = {};
		for (const [k, v] of Object.entries(adj)) {
			if (!v?.trim()) continue;
			const x = decimalInput(v);
			// Excise box 7 may be corrected down (EXCISE.md); the server keeps the box at zero or more.
			if (!isDecimal(x, 2, kind === 'vat' || (kind === 'excise' && k === '7') || (kind === 'ct' && k === 'qfzp_non_qualifying_income'))) errs[k] = 'invalid_decimal';
			else if ((k.endsWith('_online') || NON_POSITIVE_ADJUSTMENT_BOXES.includes(k as VatBoxId)) && Number(x) > 0) errs[k] = 'max_zero';
		}
		return errs;
	}

	// CT rows: one left as it was added (nothing typed) is no input and is dropped; one partly filled in is an edit, sent
	// and checked (its missing name, date or amount refused, not lost).
	const typed = {
		foreign: (x: ForeignSource) => !!(x.country || x.income?.trim() || x.tax_paid?.trim() || x.evidence?.trim()),
		income: (x: ParticipationIncome) => !!(x.participation || x.kind || x.date || x.amount?.trim() || x.issuer_deduction?.trim()),
		ip: (x: IpAsset) => !!(x.name.trim() || x.overall_income?.trim() || x.qualifying_expenditure?.trim() || x.overall_expenditure?.trim() || x.records_kept)
	};
	/** Rows of `list` typed in but missing what every such row needs: `{ "ct.<name>.<i>.<field>": "required" }`. */
	const missing = <T,>(name: string, list: T[] | undefined, need: (x: T) => string[]) =>
		Object.fromEntries((list ?? []).flatMap((x, i) => need(x).map((field) => [`ct.${name}.${i}.${field}`, 'required'])));

	/** The form as `PUT` takes it. */
	function body() {
		const sent = kind === 'ct' ? ctAdjustmentEntries(adj) : Object.entries(adj).filter(([k]) =>
			kind === 'excise' ? EXCISE_ADJUSTABLE.includes(k) : k.endsWith('_online') || VAT_ADJUSTABLE_BOXES.includes(k as VatBoxId)
		);
		// Typed amounts as the server reads them: "." the only decimal point, commas and Arabic-Indic digits normalised.
		const dec = (v?: string | null) => decimalInput(v?.trim() || '0').trim();
		const adjustments = Object.fromEntries(sent.map(([k, v]) => [k, dec(v)]));
		const body: Record<string, unknown> = { adjustments, notes: notes.trim() || undefined };
		if (kind === 'ct') {
			body.sbr_elected = sbr;
			const amount = (v?: string | null) => (v?.trim() ? dec(v) : null);
			body.ct = {
				...ctIn,
				turnover: amount(ctIn.turnover),
				mne_prior_revenue: amount(ctIn.mne_prior_revenue),
				foreign_tax: (ctIn.foreign_tax ?? [])
					.filter(typed.foreign)
					.map((x) => ({ ...x, income: amount(x.income), tax_paid: amount(x.tax_paid) ?? '0', evidence: x.evidence?.trim() || null })),
				participation_income: (ctIn.participation_income ?? []).filter(typed.income).map((x) => ({ ...x, issuer_deduction: amount(x.issuer_deduction), amount: amount(x.amount) ?? '0' })),
				ip_assets: (ctIn.ip_assets ?? [])
					.filter(typed.ip)
					.map((x) => ({ ...x, overall_income: amount(x.overall_income) ?? '0', qualifying_expenditure: amount(x.qualifying_expenditure) ?? '0', overall_expenditure: amount(x.overall_expenditure) ?? '0' })),
				qfzp_opex: amount(ctIn.qfzp_opex),
				qfzp_capex: amount(ctIn.qfzp_capex),
				audit_opinion: ctIn.audited ? ctIn.audit_opinion || null : null,
				auditor: ctIn.audited ? ctIn.auditor?.trim() || null : null,
				rd: rdBody(ctIn.rd, decimalInput)
			};
			body.ct_errors = ctErrors.map((x) => ({ ...x, increase: dec(x.increase), revenue: x.revenue?.trim() ? dec(x.revenue) : undefined, description: x.description.trim() }));
		}
		if (kind === 'excise') body.stockpile = stockpile.map((r) => ({ ...r, previous_duty: dec(r.previous_duty), excluded: dec(r.excluded) }));
		if (kind === 'excise' || kind === 'vat') body.corrections = corrections.map((c) => ({ ...c, amount: dec(c.amount), vat: dec(c.vat), found_on: c.found_on || undefined }));
		if (kind === 'vat' && payable < 0) body.refund_requested = refund;
		if (kind === 'vat') {
			const fig = (x: BoxFigure) => (x.amount.trim() || x.vat.trim() ? { amount: dec(x.amount), vat: dec(x.vat) } : null);
			if (f?.previous_app_days?.length || Object.keys(f?.previous_app ?? {}).length) {
				body.previous_app = previousBody(previous, dec);
				body.previous_app_days = previousDays(previous);
			}
			body.prefilled = Object.fromEntries(Object.entries({ '2': fig(pre2), '6': fig(pre6) }).filter(([, v]) => v));
			if (box7Dirty) {
				delete adjustments['7'];
				body.box7 = { amount: dec(box7.amount), vat: dec(box7.vat), reference: box7.reference?.trim() || undefined, note: box7.note.trim() };
			}
		}
		return body;
	}
	// The form as last loaded or saved, against what it shows now.
	let loaded = $state('');
	const unsaved = $derived(editable && (box7Dirty || JSON.stringify(body()) !== loaded));
	guardUnsaved(() => unsaved);

	/** Shows why `e` refused an action; a return changed meanwhile (`409 filing_changed`: saved, approved or filed by
	 * another member, its figures moved by the books) is shown as it is now, to be reviewed before trying again. */
	function refused(e: unknown) {
		toastError(e);
		// All of it, edits typed since included: kept, they would go back over the other member's change.
		if (e instanceof ApiError && e.error === 'filing_changed') get<Filing>(base).then((x) => apply(x, ''), () => {});
	}

	// One after another, each from the version the one before left: a second answer clicked while the first is being saved
	// would be refused as another member's change.
	let last: Promise<unknown> = Promise.resolve();
	function inTurn<T>(work: () => Promise<T>) {
		const next = last.then(work);
		last = next.catch(() => {});
		return next;
	}
	/** The amounts of `body` by their names, but for the adjustment column (`validateAdj`) and R&D (`rdErrors`). */
	const AMOUNTS = ['amount', 'vat', 'previous_duty', 'excluded', 'increase', 'revenue', 'turnover', 'mne_prior_revenue', 'income', 'tax_paid', 'issuer_deduction', 'overall_income', 'qualifying_expenditure', 'overall_expenditure', 'qfzp_opex', 'qfzp_capex'];
	/** The errors of the sections with fields of their own (corrections, the previous app's figures…). */
	const ofSections = (fields: Record<string, string>) => Object.fromEntries(Object.entries(fields).filter(([k]) => /^(corrections|prefilled|previous_app|box7|ct_errors)/.test(k)));
	/** The errors by the names the rest of the form knows: the adjustment column's by their box, the stockpile's for all its rows. */
	const ofColumn = (fields: Record<string, string>) => Object.fromEntries(Object.entries(fields).map(([k, v]) => [k.replace(/^adjustments\./, '').replace(/^stockpile\.\d+\./, 'stockpile.'), v]));
	/** Saves the form: `true` when saved. */
	const save = () => inTurn(store);
	async function store() {
		if (kind === 'ct') {
			// Untyped rows go now, so the rows shown are those sent and the server's errors land on them.
			ctIn.foreign_tax = ctIn.foreign_tax?.filter(typed.foreign);
			ctIn.participation_income = ctIn.participation_income?.filter(typed.income);
			ctIn.ip_assets = ctIn.ip_assets?.filter(typed.ip);
		}
		const bad = badAmounts(body(), AMOUNTS);
		corrErrors = ofSections(bad);
		adjErrors = {
			...ofColumn(bad),
			...validateAdj(),
			...(kind === 'excise' && stockpile.some((r) => !r.item_id) ? { 'stockpile.item_id': 'required' } : {}),
			...(kind === 'ct'
				? {
						...rdErrors(ctIn.rd, (v) => isDecimal(decimalInput(v), 2)),
						...missing('participation_income', ctIn.participation_income, (x) => [...(x.participation ? [] : ['participation']), ...(x.kind ? [] : ['kind']), ...(x.date ? [] : ['date']), ...(x.amount?.trim() ? [] : ['amount'])]),
						...missing('ip_assets', ctIn.ip_assets, (x) => (x.name.trim() ? [] : ['name']))
					}
				: {})
		};
		if (Object.keys(adjErrors).length) {
			toast(t('common.fix_errors'), 'err');
			return false;
		}
		busy = 'save';
		try {
			// With the version shown: a return another member saved since is not overwritten (`409 filing_changed`).
			const sent = body();
			apply(await put<Filing>(base, { ...sent, revision: f?.revision }), JSON.stringify(sent));
			toast(t('common.saved'));
			return true;
		} catch (e) {
			const fields = fieldErrors(e);
			corrErrors = ofSections(fields);
			adjErrors = ofColumn(fields);
			refused(e);
			return false;
		} finally {
			busy = false;
		}
	}

	/** Of the sales billed before the registration, those outside the scope of VAT: recorded with the form. */
	const outside = (ids: string[]) =>
		act('outside', () => put<Filing>(base, { ...body(), out_of_scope_sales: [...(f?.out_of_scope_sales ?? []), ...ids], revision: f?.revision }), t('common.saved'));
	const unregistered = $derived((f?.checks.find((c) => c.code === 'sales_before_registration')?.detail ?? []) as unknown as UnregisteredSale[]);

	function openConfirm(item: string) {
		confirming = item;
		confirmNote = '';
		noteError = '';
	}
	// An item a data check adds is the adviser's decision: confirmed with the reason as its note.
	const needsReason = $derived(!!f?.checklist.find((c) => c.item === confirming)?.reason);
	let noteError = $state('');

	async function setConfirmed(item: string, confirmed: boolean, note?: string) {
		const done = await act(
			'confirm',
			() => post<Filing>(`${base}/confirm`, { item, confirmed, note: note?.trim() || undefined, revision: f?.revision }),
			undefined,
			(err) => {
				noteError = fieldErrors(err).note ?? '';
			}
		);
		if (done) confirming = null;
	}

	async function approve() {
		// What is approved is what the screen shows: edits are saved, and their figures shown, before the question.
		if (unsaved && !(await save())) return;
		if (!(await ask({ title: t('fw.approve_title'), body: t('fw.approve_body'), confirm: t('fw.approve') }))) return;
		// The version and figures shown: changed since by another member or the books, it is shown again, not approved.
		await act('approve', () => post<Filing>(`${base}/approve`, { revision: f?.revision }), t('fw.approved_toast'));
	}

	// Sent to an integrator, a return may still be filed by it (docs/TAX-FILING.md "Reopening"): both asked first.
	async function submit() {
		if (!(await ask({ title: t('fw.submit_q'), body: t('fw.submit_body'), confirm: t('fw.submit') }))) return;
		// The approval shown is the one sent (`409 filing_changed` once reopened or approved again).
		await act('submit', () => post<Filing>(`${base}/submit`, { revision: f?.revision }), t('fw.submitted_toast'));
	}
	async function reopen() {
		const body = f?.status === 'submitted' ? t('fw.reopen_submitted_body') : t('fw.reopen_body');
		// A return in review has no approval to withdraw.
		if (f?.status !== 'in_review' && !(await ask({ title: t('fw.reopen_q'), body, confirm: t('fw.reopen') }))) return;
		await act('reopen', () => post<Filing>(`${base}/reopen`, { revision: f?.revision }), t('fw.reopened'));
	}

	async function markFiled(e: SubmitEvent) {
		e.preventDefault();
		filedErrors = {};
		if (!filed.reference.trim()) filedErrors.reference = 'required';
		if (!isDate(filed.filed_at)) filedErrors.filed_at = 'invalid_date';
		else if (filed.filed_at <= periodEnd || filed.filed_at > uaeToday()) filedErrors.filed_at = 'out_of_range';
		if (filed.paid_at && !isDate(filed.paid_at)) filedErrors.paid_at = 'invalid_date';
		if (Object.keys(filedErrors).length) return;
		const done = await act(
			'filed',
			() =>
				post<Filing>(`${base}/mark-filed`, {
					reference: filed.reference.trim(),
					filed_at: filed.filed_at,
					paid_at: filed.paid_at || undefined,
					accept_changes: (f?.changed_since_approval || overLimit) && filed.accept_changes ? true : undefined,
					revision: f?.revision
				}),
			t('fw.filed_toast'),
			(err) => {
				filedErrors = fieldErrors(err);
				// The books changed since this page was opened: show it, with the box to confirm what was filed.
				if (err instanceof ApiError && err.error === 'changed_since_approval') get<Filing>(base).then(apply, () => {});
				if (err instanceof ApiError && err.error === 'correction_limit') overLimit = true;
				// Reopened or approved again meanwhile: shown as it is now (`refused`), this approval is not filed.
				if (err instanceof ApiError && err.error === 'filing_changed') filedOpen = false;
			}
		);
		if (done) filedOpen = false;
	}

	// The filed mark: its reference and date corrected, or taken back when the return was never filed.
	let fixOpen = $state(false);
	let fix = $state({ reference: '', filed_at: '', reason: '' });
	let fixErrors = $state<Record<string, string>>({});
	/** What the FTA account holds against the return: removed there before its mark can be taken back. */
	let hung = $state<{ id: string; entry: string; on_date: string; amount: string; reference: string | null }[]>([]);

	async function correctMark(e: SubmitEvent) {
		e.preventDefault();
		fixErrors = {};
		if (!fix.reference.trim()) fixErrors.reference = 'required';
		if (!isDate(fix.filed_at)) fixErrors.filed_at = 'invalid_date';
		else if (fix.filed_at <= periodEnd || fix.filed_at > uaeToday()) fixErrors.filed_at = 'out_of_range';
		if (fix.reason.trim().length < 3) fixErrors.reason = fix.reason.trim() ? 'too_short' : 'required';
		if (Object.keys(fixErrors).length) return;
		const done = await act(
			'fix',
			() => put<Filing>(`${base}/mark-filed`, { reference: fix.reference.trim(), filed_at: fix.filed_at, reason: fix.reason.trim(), revision: f?.revision }),
			t('fw.mark_corrected_toast'),
			(err) => (fixErrors = fieldErrors(err))
		);
		if (done) fixOpen = false;
	}

	async function takeBack() {
		hung = [];
		const reason = await ask({ title: t('ctx.tg_unfile_title'), body: t('fw.take_back_body'), reason: t('fw.reason'), confirm: t('ctx.tg_unfile'), danger: true });
		if (typeof reason !== 'string') return;
		await act(
			'take_back',
			() => post<Filing>(`${base}/take-back`, { reason, revision: f?.revision }),
			t('fw.taken_back_toast'),
			(err) => {
				if (err instanceof ApiError && err.error === 'tax_account_entries') hung = err.data.entries as typeof hung;
			}
		);
	}

	async function exportAs(format: 'json' | 'csv' | 'xlsx' | 'xml' | 'pdf') {
		try {
			downloadBlob(await getBlob(`${base}/export?format=${format}`), `${kind}-${start}.${format}`);
		} catch (e) {
			toastError(e);
		}
	}

	// Deferred input VAT no return can recover: recovered by a voluntary disclosure, or given up (docs/TAX-FILING.md).
	async function markHandled(id: string) {
		const reason = await ask({ title: t('chk.handled_title'), reason: t('chk.handled_reason'), confirm: t('chk.mark_handled') });
		if (typeof reason !== 'string') return;
		await act(
			'handled',
			async () => {
				await post(`/api/companies/${source(id)}/expenses/${id}/late-recovery`, { reason });
				return await get<Filing>(base);
			},
			t('chk.handled_toast')
		);
	}

	// A VAT group's checks list documents of its members: each opens in its own company.
	const source = (id: string) => f?.ref_companies?.[id] ?? cid;
	const title = $derived(kind === 'vat' ? t('tx.vat_return') : kind === 'excise' ? t('tx.excise_return') : t('tx.ct_return'));
	const sevTone = { info: 'info', warning: 'warn', error: 'danger' } as const;
	const show = (v: string | null | undefined) => (v === null || v === undefined ? '—' : money(v));
</script>

<svelte:head><title>{title} · {t('app.name')}</title></svelte:head>

{#snippet adjInput(id: string, column: string)}
	<input class="adj" aria-label="{column} {id}" inputmode="decimal" dir="ltr" bind:value={adj[id]} aria-invalid={!!adjErrors[id]} />
	{#if adjErrors[id]}<span class="err block">{tc('v', adjErrors[id])}</span>{/if}
{/snippet}

<div class="page">
	<a class="small back" href="/c/{cid}/tax"><span class="back-arrow">←</span> {t('nav.tax')}</a>
	{#if kind === 'ct'}<PayrollLeftOut />{/if}

	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !f}
		<div class="stack">{#each [1, 2, 3] as i (i)}<div class="skeleton" style="height: 140px"></div>{/each}</div>
	{:else}
		<div class="stack loose">
			<div class="page-head">
				<div class="stack tight">
					<h1>{title}</h1>
					<p class="muted">
						{t('tx.period', { from: date(f.reporting_start ?? f.period_start), to: date(f.reporting_end ?? f.period_end) })} · {t('tx.due', { date: date(f.due_date) })}
					</p>
				</div>
				<div class="row">
					<PluginActions {cid} context="filing" recordId="{kind}/{start}" />
					<span class="badge {f.status === 'filed' ? 'ok' : 'accent'}">{tc('fstatus', f.status)}</span>
				</div>
			</div>

			<ol class="stepper" aria-label={t('common.actions')}>
				{#each steps as s, i (s)}
					<li class:done={i < stepIdx || f.status === 'filed'} class:current={i === stepIdx && f.status !== 'filed'}>
						<span class="dot">{#if i < stepIdx || f.status === 'filed'}<Icon name="check" size={14} />{:else}{i + 1}{/if}</span>
						<span>{tc('fstatus', i === 3 && f.status === 'submitted' ? 'submitted' : s)}</span>
					</li>
				{/each}
			</ol>

			{#if f.changed_since_approval}<div class="alert warn" role="alert"><Icon name="alert" size={18} /> {t(f.status === 'filed' ? 'fw.changed_filed' : 'fw.changed')}</div>{/if}
			{#if f.approved}<div class="alert">{t('fw.approved_by', { name: f.approved.by, date: dateTime(f.approved.at) })}</div>{/if}
			{#if f.filing?.filed_at}
				<div class="alert ok">
					{t('fw.filed_info', { date: date(f.filing.filed_at), ref: f.filing.reference ?? '—' })}
					{#if f.filing.paid_at}{' · '}{t('fw.paid_info', { date: date(f.filing.paid_at) })}{/if}
					{#if isAdmin() && f.status === 'filed'}
						<div class="row mark">
							<button class="btn sm" disabled={!!busy} onclick={() => { fix = { reference: f?.filing?.reference ?? '', filed_at: f?.filing?.filed_at ?? '', reason: '' }; fixErrors = {}; fixOpen = true; }}>{t('fw.correct_mark')}</button>
							{#if f.filing.via === 'manual' || f.filing.confirmed === false}
								<button class="btn sm ghost" disabled={!!busy} onclick={takeBack}>{t('ctx.tg_unfile')}</button>
							{/if}
						</div>
					{/if}
				</div>
			{/if}
			{#if hung.length && f.status === 'filed'}
				<div class="alert warn stack tight" role="alert">
					<span>{t('fw.take_back_entries')}</span>
					<ul class="hung">
						{#each hung as x (x.id)}
							<li>{tc('fa.e', x.entry)} · {date(x.on_date)} · {money(x.amount)}{#if x.reference}{' · '}<span dir="ltr">{x.reference}</span>{/if}</li>
						{/each}
					</ul>
					<div><a class="btn sm" href="/c/{cid}/tax?tab=account">{t('fw.open_account')}</a></div>
				</div>
			{/if}
			{#each f.filing_changes ?? [] as x (x.at)}
				<p class="small muted">
					{t(`fw.mark_${x.action}`, { date: dateTime(x.at), name: x.by, ref: x.reference ?? '—', filed: x.filed_at ? date(x.filed_at) : '—', reason: x.reason })}
				</p>
			{/each}
			{#if f.filing?.message}<div class="alert">{f.filing.message}</div>{/if}
			<!-- A filing plugin's answer is shown, never applied on its own (B167): the owner confirms it as "Mark filed". -->
			{#if f.integrator_answer && f.status === 'submitted'}
				{@const answer = f.integrator_answer}
				<div class="alert {answer.status === 'filed' ? 'ok' : 'warn'} stack tight" role="status">
					<span class="strong">{answer.status === 'filed' ? t('ig.answer_filed', { ref: answer.reference ?? '—' }) : t('ig.answer_rejected')}</span>
					{#if answer.message}<span class="small">{answer.message}</span>{/if}
					<span class="small muted">{answer.status === 'filed' ? t('ig.answer_hint') : t('ig.answer_reopen')}</span>
					{#if isAdmin() && answer.status === 'filed'}
						<div>
							<button class="btn sm primary" type="button" onclick={() => { filed = { ...blankMark(), reference: answer.reference ?? '' }; filedErrors = {}; filedOpen = true; }} disabled={!!busy || periodOpen}>
								<Icon name="check" size={16} />{t('ig.answer_confirm')}
							</button>
						</div>
					{/if}
				</div>
			{/if}
			{#if f.status === 'filed'}<FilingSettlement {cid} {kind} {start} {f} onchange={() => get<Filing>(base).then(apply, () => {})} />{/if}

			{#if f.vat}
				<section class="card stack">
					<div class="row between">
						<div class="stack tight">
							<span class="muted small">{payable < 0 ? t('fw.refundable') : t('fw.payable')}</span>
							<span class="big">{money(String(Math.abs(payable)))}</span>
						</div>
						<span class="small muted">{t('fw.documents', { invoices: f.vat.documents.invoices, credit_notes: f.vat.documents.credit_notes, expenses: f.vat.documents.expenses })}</span>
					</div>
					{#if Number(f.vat.reverse_charge_sales) > 0}<p class="small muted">{t('fw.rc_sales', { amount: money(f.vat.reverse_charge_sales) })}</p>{/if}
					{#if f.vat.profit_margin_scheme}<p class="alert info small">{t('vat.margin_scheme')}</p>{/if}
					<p class="small muted">{t('fw.disclaimer_vat')}</p>
				</section>

				<section class="card flush">
					<div class="table-wrap">
						<table class="table vat" class:split={!!f.vat.emirate_split}>
							{#if f.vat?.group_trn}<caption>{t('vg.trn')} {f.vat.group_trn}</caption>{/if}
							<thead>
								<tr>
									<th>{t('fw.col_box')}</th>
									<th class="num">{t('fw.col_amount')}</th>
									<th class="num">{t('fw.col_vat')}</th>
									<th class="num">{t('fw.col_adjustment')}</th>
								</tr>
							</thead>
							{#each groups as g (g.title)}
								<tbody>
									<tr class="group"><th colspan="4">{t(g.title)}</th></tr>
									{#each g.ids as id (id)}
										{@const b = boxes.get(id)}
										{@const parts = f.vat?.emirate_split?.filter((r) => r.box.startsWith(id + '_')) ?? []}
										<tr class:total={id === '8' || id === '11' || id === '14'}>
											<td>
												<span class="boxno">{id}</span>
												{tc('box', id)}
												{#if FTA_PREFILLED_BOXES.includes(id)}<span class="hint block">{t('vbx.prefilled_hint')}</span>{/if}
												{#each previousIn(id) as x (x.key)}<span class="hint block">{t(id === '4' || id === '5' ? 'pva.box_amount' : 'pva.box_includes', { amount: money(x.amount), vat: money(x.vat) })}</span>{/each}
											</td>
											<td class="num" data-label={t('fw.col_amount')}>{show(b?.amount)}</td>
											<td class="num" data-label={t('fw.col_vat')}>{show(b?.vat)}</td>
											<td class="num" data-label={t('fw.col_adjustment')}>
												{#if !b || b.adjustment === null}
													—
												{:else if parts.length}
													{money(b.adjustment)}
												{:else if editable && VAT_ADJUSTABLE_BOXES.includes(id)}
													{@render adjInput(id, t('fw.col_adjustment'))}
													{#if id === '9' && washUp}<span class="hint block">{t('vr.box9_plus', { amount: money(washUp) })}</span>{/if}
													{#if billsAdj(id)}<span class="hint block">{t('ivat.box_plus', { amount: money(billsAdj(id)) })}</span>{/if}
													{#if f.vat?.bad_debt_relief?.[id]}<span class="hint block">{t('bd.box_plus', { amount: money(f.vat.bad_debt_relief[id]) })}</span>{/if}
												{:else if f.vat?.bad_debt_relief?.[id]}
													{money(b.adjustment)}<span class="hint block">{t('bd.box_includes', { amount: money(f.vat.bad_debt_relief[id]) })}</span>
												{:else if (id === '9' && washUp) || billsAdj(id)}
													{money(b.adjustment)}
													{#if id === '9' && washUp}<span class="hint block">{t('vr.box9_includes', { amount: money(washUp) })}</span>{/if}
													{#if billsAdj(id)}<span class="hint block">{t('ivat.box_includes', { amount: money(billsAdj(id)) })}</span>{/if}
												{:else}
													{money(b.adjustment)}
												{/if}
											</td>
										</tr>
										<!-- E-commerce and other supplies of the emirate (Executive Regulation Art. 72(4)), as EmaraTax asks for them. -->
										{#each parts as r (r.box)}
											{@const online = r.box.endsWith('_online')}
											<tr class="part small">
												<td>{online ? t('vg.online') : t('vg.other')}</td>
												<td class="num" data-label={t('fw.col_amount')}>{money(r.amount)}</td>
												<td class="num" data-label={t('fw.col_vat')}>{money(r.vat)}</td>
												<td class="num" data-label={t('fw.col_adjustment')}>
													{#if editable}
														{@const key = online ? r.box : id}
														{@const automatic = automaticAdjustment(r.adjustment, f.adjustments[key])}
														{@render adjInput(key, t('fw.col_adjustment'))}
														{#if automatic !== '0.00'}<span class="hint block">{t('bd.box_plus', { amount: money(automatic) })}</span>{/if}
													{:else}{money(r.adjustment)}{/if}
												</td>
											</tr>
										{/each}
									{/each}
								</tbody>
							{/each}
							{#if payable < 0}
								<tbody>
									<tr>
										<td colspan="3"><span class="boxno">15</span>{t('box.15')}</td>
										<td class="num">
											<span class="row yn">
												<label class="check"><input type="radio" name="refund" value={true} bind:group={refund} disabled={!editable} /><span>{t('common.yes')}</span></label>
												<label class="check"><input type="radio" name="refund" value={false} bind:group={refund} disabled={!editable} /><span>{t('common.no')}</span></label>
											</span>
										</td>
									</tr>
								</tbody>
							{/if}
						</table>
					</div>
				</section>
			{/if}

			{#if editable && unregistered.length}
				<UnregisteredSales sales={unregistered} company={source} onoutside={outside} ondone={(all) => act('charged', () => get<Filing>(base), all ? t('urs.done') : undefined)} />
			{/if}

			{#if f.vat && ((editable && f.previous_app_days?.length) || f.vat.previous_app?.length)}
				<PreviousAppFigures {f} {editable} bind:form={previous} errors={corrErrors} name={memberName} />
			{/if}

			{#if f.vat && (editable || Object.keys(f.prefilled ?? {}).length || f.box7 || Number(boxes.get('7')?.vat))}
				<VatBoxEntries {f} {tourist} {editable} bind:pre2 bind:pre6 bind:box7 errors={corrErrors} onbox7={() => (box7Dirty = true)} />
			{/if}

			{#if f.vat && f.approved && f.status !== 'open' && f.status !== 'in_review' && canWrite()}<EmaraTaxTemplate {cid} {start} ecommerce={!!f.vat.emirate_split} />{/if}

			{#if f.vat_accounts}<VatAccountsCard accounts={f.vat_accounts} />{/if}

			{#if f.vat?.recovery}<VatRecoveryCard r={f.vat.recovery} />{/if}
			{#if f.vat?.member_years?.length}
				<section class="card stack">
					<h2>{t('vr.member_years')}</h2>
					<p class="small muted">{t('vr.member_years_hint')}</p>
					<div class="table-wrap">
						<table class="table">
							<tbody>
								{#each f.vat.member_years as y (y.company)}
									<tr>
										<td>{memberName(y.company)}{#if y.annual}<span class="hint block">{date(y.annual.year_start)} – {date(y.annual.year_end)} · {t('vr.annual_recovered')}: {money(y.annual.recovered)} · {t('vr.annual_recoverable', { percent: y.annual.computed ? String(Number(y.annual.percent)) : '—' })}: {money(y.annual.recoverable)}</span>{/if}</td>
										<td class="num strong">{money(y.adjustment)}</td>
									</tr>
								{/each}
							</tbody>
						</table>
					</div>
				</section>
			{/if}

			{#if f.vat?.input_vat}
				<section class="card stack">
					<div class="stack tight">
						<h2>{t('ivat.card_title')}</h2>
						<p class="small muted">{t('ivat.card_sub')}</p>
					</div>
					{#if f.vat.input_vat.changes.length}
						<div class="table-wrap">
							<table class="table">
								<thead>
									<tr>
										<th>{t('ivat.col_date')}</th>
										<th>{t('ivat.col_reason')}</th>
										<th class="num">{t('ivat.col_box', { box: '9' })}</th>
									</tr>
								</thead>
								<tbody>
									{#each f.vat.input_vat.changes as c, i (i)}
										<tr>
											<td class="nowrap"><a href="/c/{source(c.expense_id)}/expenses?open={c.expense_id}">{date(c.date)}</a></td>
											<td>{tc('ivat.reason', c.reason)}</td>
											<td class="num nowrap">{money(sumAmounts([c.box9, c.box10]))}</td>
										</tr>
									{/each}
								</tbody>
							</table>
						</div>
					{/if}
					{#if f.deferred_input_tax || f.released_input_tax}
						<p class="small">{t('def.line', { deferred: money(f.deferred_input_tax ?? '0'), released: money(f.released_input_tax ?? '0') })}</p>
					{/if}
					{#if Number(f.vat.input_vat.cash_blocked_vat)}
						<p class="small">{t('ivat.cash_blocked', { amount: money(f.vat.input_vat.cash_blocked_vat) })} <a href="/c/{cid}/reports/cash">{t('cash.title')}</a></p>
					{/if}
				</section>
			{/if}

			{#if (kind === 'vat' || kind === 'excise') && (editable || corrections.length)}
				<VatCorrections bind:corrections errors={corrErrors} {editable} excise={kind === 'excise'} />
			{/if}

			{#if f.excise}
				<ExciseReturn {cid} start={f.period_start} bind:stockpile ex={f.excise} {editable} bind:adj {adjErrors} />
			{/if}

			{#if f.ct}
				<CtComputation {cid} ct={f.ct} {editable} bind:adj {adjErrors} bind:inputs={ctIn} bind:sbr onchange={save} />
				{#if f.ct.rd && ctIn.rd}
					<RdCredit {cid} rd={f.ct.rd} qfzp={!!f.ct.qfzp} {editable} errors={adjErrors} bind:claim={ctIn.rd} />
				{/if}
				{#if f.ct.accounting_schedule && f.ct.tax_summary}
					{@const a = f.ct.accounting_schedule.audit}
					<CtEmaraTax
						schedule={f.ct.accounting_schedule}
						summary={f.ct.tax_summary}
						audit={{ required: !!a?.required.length, reasons: a?.required, audited: a?.audited, opinion: a?.opinion, auditor: a?.auditor }}
						onexport={(format) => exportAs(format)}
					/>
				{/if}
				{#if f.ct.qfzp}
					<QfzpSection
						{cid}
						{start}
						q={f.ct.qfzp}
						schedule={f.ct.qfzp_schedule}
						{editable}
						errors={adjErrors}
						ready={() => (unsaved ? save() : Promise.resolve(true))}
						onchange={() => inTurn(() => get<Filing>(base).then(apply, toastError))}
						bind:inputs={ctIn}
						onanswer={save}
					/>
				{/if}
				<!-- A Tax Group period's own return takes no errors of earlier Tax Periods: the Parent files the group's. Rows saved
				     before may only be reduced or removed. -->
				{@const grouped = f.checks.some((c) => c.code === 'ct_tax_group_member')}
				{#if (editable && !grouped) || ctErrors.length}
					<CtErrors bind:rows={ctErrors} errors={corrErrors} {editable} addable={!grouped} impacts={(f.ct as { prior_period_errors?: { periods: { period: string; increase: string; tax_impact: string | null; loss_unused?: string }[] } }).prior_period_errors?.periods ?? []} />
				{/if}
			{/if}

			{#if editable || notes}
				<section class="card stack">
					<Field id="fw-notes" label={t('fw.notes')} type="textarea" rows={3} bind:value={notes} readonly={!editable} />
					{#if editable}<div class="row end"><button class="btn primary" onclick={save} disabled={!!busy}>{busy === 'save' ? t('common.loading') : t('fw.save')}</button></div>{/if}
				</section>
			{/if}

			<section class="card stack">
				<h2>{t('fw.checks')}</h2>
				{#if f.checks.length}
					<ul class="list">
						{#each f.checks as c}
							<li class="stack tight check-row">
								<span class="row check-line"><span class="badge {sevTone[c.severity]}">{tc('sev', c.severity)}</span><span class="grow">{tc('chk', c.code)}</span>{#if !c.code.startsWith('ct_')}<span class="strong">{c.count}</span>{/if}</span>
								{#if c.code === 'input_tax_supplier_unverified' && f.unverified_input_tax}<span class="small muted">{t('vf.return_at_risk', { amount: money(f.unverified_input_tax) })}</span>{/if}
								{#if c.code === 'ct_loan_interest_trued_up'}
									{#each c.detail ?? [] as l (l.loan)}<span class="small">{t('ctx.trued_loan', { name: l.name, date: date(l.date), amount: money(l.amount) })}{' · '}{l.periods.map((p) => `${t('ctx.trued_period', { date: date(p.start) })}: ${money(p.amount)} (${t(trueUpShare(p))})`).join(', ')}</span>{/each}
									{#each trueUpNotes(c.detail ?? []) as k (k)}<span class="small">{t(k)}</span>{/each}
								{/if}
								{#if c.code === 'member_year_unreported'}{#each c.detail ?? [] as l (l.company)}<span class="small">{memberName(l.company ?? '')}: {money(l.amount)}</span>{/each}{/if}
								{#if c.code === 'goods_owned_at_deregistration'}{#each c.detail ?? [] as l (l.company)}<span class="small">{f.vat?.group_trn ? `${memberName(l.company ?? '')}: ` : ''}{t('fw.owned_at_end', { stock: money(l.stock ?? '0'), assets: money(l.assets ?? '0') })}</span>{/each}{/if}
								{#if c.code.startsWith('previous_app_') && f.vat?.group_trn}{#each c.detail ?? [] as l (l.company)}<span class="small">{memberName(l.company ?? '')}</span>{/each}{/if}
								{#if c.code === 'ct_errors_tax_group_period'}<span class="small">{c.refs.map((p) => t('ctx.trued_period', { date: date(p) })).join(', ')}</span>{/if}
								{#if c.refs.length && (!c.code.startsWith('ct_') || PERIOD_CHECKS.includes(c.code)) && !NO_LINK_CHECKS.includes(c.code)}
									<span class="row refs">
										{#each checkLinks(c.code, c.refs, source) as href, i (href)}<a class="small" {href}>{t('fw.open_ref', { n: i + 1 })}</a>{/each}
										{#if c.code === 'deferred_input_tax_expired' && canWrite()}{#each [...new Set(c.refs)].slice(0, 10) as id, i (id)}<button class="btn sm ghost" onclick={() => markHandled(id)} disabled={!!busy}>{t('chk.mark_handled')} {i + 1}</button>{/each}{/if}
									</span>
								{/if}
							</li>
						{/each}
					</ul>
				{:else}
					<p class="muted">{t('fw.checks_ok')}</p>
				{/if}
			</section>

			<section class="card stack">
				<div class="stack tight">
					<h2>{t('fw.checklist')}</h2>
					<p class="small muted">{t('fw.checklist_sub')}</p>
				</div>
				<ul class="list">
					{#each f.checklist as c (c.item)}
						<li class="row between check-row">
							<span class="stack tight grow">
								<span class:strong={!c.confirmed_by}>{#if c.confirmed_by}<span class="ok-mark">✓</span>{' '}{/if}{tc('cl', `${kind}.${c.item}`)}</span>
								{#if c.confirmed_by}<span class="small muted">{t('fw.confirmed_by', { name: c.confirmed_by, date: dateTime(c.confirmed_at) })}</span>{/if}
								{#if c.note}<span class="small">{c.note}</span>{/if}
							</span>
							{#if canWrite() && (f.status === 'open' || f.status === 'in_review')}
								{#if c.confirmed_by}
									<button class="btn sm ghost" onclick={() => setConfirmed(c.item, false)} disabled={!!busy}>{t('fw.unconfirm')}</button>
								{:else}
									<button class="btn sm" onclick={() => openConfirm(c.item)} disabled={!!busy}><Icon name="check" size={16} />{t('common.confirm')}</button>
								{/if}
							{/if}
						</li>
					{/each}
				</ul>
				{#if canWrite() && (f.status === 'open' || f.status === 'in_review')}
					<div>
						<button class="btn" onclick={() => act('review', () => post<Filing>(`${base}/request-review`, { revision: f?.revision }), t('fw.review_requested'))} disabled={!!busy}>
							<Icon name="send" size={18} />{t('fw.request_review')}
						</button>
					</div>
				{/if}
			</section>

			<section class="card stack">
				<div class="row between">
					<h2>{t('fw.ai')}</h2>
					{#if aiEnabled && canWrite()}
						<button class="btn" onclick={() => act('ai', () => post<Filing>(`${base}/ai-review`))} disabled={!!busy}>
							{busy === 'ai' ? t('common.loading') : t('fw.ai_run')}
						</button>
					{/if}
				</div>
				{#if f.ai_review}
					<p class="small muted">{f.ai_review.provider} · {f.ai_review.model} · {dateTime(f.ai_review.at)}</p>
					{#if f.ai_review.coverage}
						{@const c = f.ai_review.coverage}
						<!-- What the AI saw (B168): a large period is a sample; the figures always use every document. -->
						<p class="small {c.sales.left_out || c.purchases.left_out ? 'alert warn' : 'muted'}">
							{c.sales.left_out || c.purchases.left_out
								? t('ig.cov_some', { sr: c.sales.reviewed, st: c.sales.total, pr: c.purchases.reviewed, pt: c.purchases.total, left: num(sumAmounts([c.sales.left_out_net_aed, c.purchases.left_out_net_aed]), 2) })
								: t('ig.cov_all', { sales: c.sales.total, purchases: c.purchases.total })}
						</p>
					{/if}
					{#if f.ai_review.findings.length}
						<ul class="list">
							{#each f.ai_review.findings as x, i (i)}
								<li class="stack tight check-row">
									<span class="row"><span class="badge {sevTone[x.severity]}">{tc('sev', x.severity)}</span><span class="strong">{x.title}</span></span>
									<span class="small">{x.detail}</span>
								</li>
							{/each}
						</ul>
					{:else}
						<p class="muted">{t('fw.ai_none')}</p>
					{/if}
				{/if}
				{#if aiEnabled}
					<p class="small muted">{t('fw.ai_privacy')}</p>
				{:else}
					<p class="small muted">{t('fw.ai_setup')} {#if isAdmin()}<a href="/c/{cid}/settings?tab=ai">{t('set.tab_ai')}</a>{/if}</p>
				{/if}
			</section>

			<section class="card stack">
				<div class="row">
					{#if isAdmin() && (f.status === 'open' || f.status === 'in_review')}
						<button class="btn primary" onclick={approve} disabled={!!busy || !allConfirmed} aria-describedby="approve-hint">
							<Icon name="check" size={18} />{t('fw.approve')}
						</button>
					{/if}
					{#if isAdmin() && f.status === 'approved' && canSubmit}
						<button class="btn primary" onclick={submit} disabled={!!busy || f.changed_since_approval || periodOpen}>
							<Icon name="send" size={18} />{t('fw.submit')}
						</button>
					{/if}
					{#if isAdmin() && (f.status === 'approved' || f.status === 'submitted')}
						<button class="btn {provider === 'manual' ? 'primary' : ''}" onclick={() => { filed = blankMark(); filedErrors = {}; overLimit = false; filedOpen = true; }} disabled={!!busy || periodOpen}>{t('fw.mark_filed')}</button>
					{/if}
					{#if isAdmin() && (f.status === 'in_review' || f.status === 'approved' || f.status === 'submitted')}
						<button class="btn ghost" onclick={reopen} disabled={!!busy}>{t('fw.reopen')}</button>
					{/if}
					<button class="btn ghost" onclick={() => exportAs('json')}><Icon name="download" size={18} />{t('fw.export_json')}</button>
					<button class="btn ghost" onclick={() => exportAs('csv')}><Icon name="download" size={18} />{t('fw.export_csv')}</button>
					<button class="btn ghost" onclick={() => exportAs('xlsx')}><Icon name="download" size={18} />XLSX</button>
					{#if kind === 'vat'}
						<button class="btn ghost" onclick={() => exportAs('xml')}><Icon name="download" size={18} />XML</button>
					{/if}
					{#if kind === 'excise' || kind === 'ct'}
						<button class="btn ghost" onclick={() => exportAs('pdf')}><Icon name="download" size={18} />PDF</button>
					{/if}
				</div>
				{#if isAdmin() && periodOpen && (f.status === 'approved' || f.status === 'submitted')}
					<p class="muted">{t('fw.period_open', { date: date(periodEnd) })}</p>
				{/if}
				{#if isAdmin() && (f.status === 'open' || f.status === 'in_review') && !allConfirmed}
					<p class="hint" id="approve-hint">{t('fw.approve_hint')}</p>
				{/if}
				{#if f.status === 'approved' && provider.startsWith('plugin:') && !canSubmit}
					<p class="alert warn">{t('plg.filing_unavailable')}</p>
				{/if}
				{#if f.status === 'approved' && provider === 'manual' && !periodOpen}<p class="small muted">{t('fw.manual_hint')}</p>{/if}
			</section>
		</div>
	{/if}
</div>

<Modal open={!!confirming} onclose={() => (confirming = null)} title={confirming ? tc('cl', `${kind}.${confirming}`) : ''}>
	<form
		class="stack"
		onsubmit={(e) => {
			e.preventDefault();
			noteError = needsReason && !confirmNote.trim() ? 'required' : '';
			if (confirming && !noteError) setConfirmed(confirming, true, confirmNote);
		}}
		novalidate
	>
		<Field
			id="confirm-note"
			label={needsReason ? t('fw.reason') : t('fw.note_optional')}
			hint={needsReason ? t('fw.reason_hint') : undefined}
			type="textarea"
			rows={2}
			bind:value={confirmNote}
			maxlength={500}
			error={noteError}
		/>
		<div class="row end">
			<button type="button" class="btn" onclick={() => (confirming = null)}>{t('common.cancel')}</button>
			<button type="submit" class="btn primary" disabled={!!busy}>{t('common.confirm')}</button>
		</div>
	</form>
</Modal>

<Modal bind:open={fixOpen} title={t('fw.correct_mark')}>
	<form class="stack" onsubmit={correctMark} novalidate>
		<p class="small muted">{t('fw.correct_mark_hint')}</p>
		<Field id="fix-ref" label={t('fw.reference')} bind:value={fix.reference} dir="ltr" maxlength={60} error={fixErrors.reference} />
		<Field id="fix-at" label={t('fw.filed_at')} type="date" bind:value={fix.filed_at} error={fixErrors.filed_at} />
		<Field id="fix-reason" label={t('fw.reason')} type="textarea" rows={2} bind:value={fix.reason} maxlength={500} error={fixErrors.reason} />
		<div class="row end">
			<button type="button" class="btn" onclick={() => (fixOpen = false)}>{t('common.cancel')}</button>
			<button type="submit" class="btn primary" disabled={!!busy}>{t('common.save')}</button>
		</div>
	</form>
</Modal>

<Modal bind:open={filedOpen} title={t('fw.mark_filed')}>
	<form class="stack" onsubmit={markFiled} novalidate>
		<Field id="filed-ref" label={t('fw.reference')} bind:value={filed.reference} dir="ltr" error={filedErrors.reference} />
		<div class="grid c2">
			<Field id="filed-at" label={t('fw.filed_at')} type="date" bind:value={filed.filed_at} error={filedErrors.filed_at} />
			<Field id="paid-at" label={t('fw.paid_at')} type="date" bind:value={filed.paid_at} optional error={filedErrors.paid_at} />
		</div>
		{#if f?.changed_since_approval || overLimit}
			<div class="alert warn stack tight" role="alert">
				<span>{t(overLimit ? 'err.correction_limit' : 'fw.accept_changes_hint')}</span>
				<label class="check"><input type="checkbox" bind:checked={filed.accept_changes} /><span>{t(overLimit ? 'fw.accept_limit' : 'fw.accept_changes')}</span></label>
			</div>
		{/if}
		<div class="row end">
			<button type="button" class="btn" onclick={() => (filedOpen = false)}>{t('common.cancel')}</button>
			<button type="submit" class="btn primary" disabled={!!busy}>{t('fw.mark_filed')}</button>
		</div>
	</form>
</Modal>

<style>
	.back {
		display: inline-block;
		margin-block-end: var(--s2);
	}
	.nowrap {
		white-space: nowrap;
	}
	.mark {
		margin-block-start: var(--s1);
	}
	.hung {
		margin: 0;
		padding-inline-start: 20px;
	}
	.big {
		font-size: 1.6rem;
		font-weight: 700;
		font-variant-numeric: tabular-nums;
	}
	.stepper {
		display: flex;
		gap: var(--s1);
		list-style: none;
		margin: 0;
		padding: 0;
		overflow-x: auto;
	}
	.stepper li {
		display: flex;
		align-items: center;
		gap: 8px;
		flex: 1;
		min-width: max-content;
		padding: 8px 12px;
		border-radius: var(--radius);
		background: var(--surface-2);
		color: var(--muted);
		font-weight: 550;
		font-size: 0.875rem;
	}
	.stepper .dot {
		display: inline-grid;
		place-items: center;
		width: 22px;
		height: 22px;
		border-radius: 50%;
		border: 1.5px solid currentColor;
		font-size: 0.75rem;
	}
	.stepper .done {
		color: var(--ok);
	}
	.stepper .current {
		background: var(--accent-soft);
		color: var(--accent);
	}
	/* Keep labels readable on phones: the table scrolls inside .table-wrap instead of squeezing. */
	.vat {
		min-width: 640px;
	}
	.vat td:first-child {
		min-width: 260px;
	}
	.vat td,
	.vat th {
		vertical-align: top;
	}
	.vat .group th {
		background: var(--surface-2);
		font-weight: 650;
		text-transform: none;
		letter-spacing: 0;
	}
	.vat .total td {
		font-weight: 650;
	}
	.boxno {
		display: inline-block;
		min-width: 2.4em;
		font-weight: 650;
		color: var(--muted);
		font-variant-numeric: tabular-nums;
	}
	.adj {
		width: 9em;
		min-height: 36px;
		text-align: end;
	}
	.vat caption {
		caption-side: top;
		text-align: start;
		padding: var(--s2) var(--s3) 0;
		color: var(--muted);
	}
	.vat .part td {
		vertical-align: middle;
		color: var(--muted);
	}
	@media (min-width: 640px) {
		.vat .part td:first-child {
			padding-inline-start: calc(28px + 2.4em);
		}
	}
	@media (max-width: 639px) {
		.vat.split,
		.split tbody,
		.split tr,
		.split caption,
		.split .group th {
			display: block;
			min-width: 0;
		}
		.split thead {
			position: absolute;
			clip-path: inset(50%);
		}
		.split td:first-child {
			min-width: 0;
			font-weight: 600;
		}
		.split td {
			display: block;
			border: 0;
			padding-block: 4px;
		}
		.split td[data-label] {
			display: flex;
			align-items: center;
			justify-content: space-between;
			gap: var(--s2);
			flex-wrap: wrap;
		}
		.split td[data-label]::before {
			content: attr(data-label);
			color: var(--muted);
			font-size: 0.8rem;
		}
		.split tr {
			padding-block: var(--s1);
			border-block-end: 1px solid var(--border);
		}
	}
	.block {
		display: block;
	}
	.yn {
		justify-content: flex-end;
		gap: var(--s2);
		flex-wrap: nowrap;
	}
	.check-row {
		padding-block: 10px;
		gap: var(--s1);
	}
	/* A long check keeps its badge and count beside it on every width. */
	.check-line {
		flex-wrap: nowrap;
		align-items: flex-start;
	}
	.check-line .grow {
		min-width: 0;
	}
	.refs {
		gap: var(--s1) var(--s2);
	}
	.ok-mark {
		color: var(--ok);
		font-weight: 700;
	}
</style>
