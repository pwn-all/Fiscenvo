<script lang="ts">
	import { onDestroy, onMount } from 'svelte';
	import { ApiError, get, getBlob, post, put } from '#lib/api.ts';
	import { changedMeanwhile } from '#lib/changed.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { app, canWrite, errorText, fieldErrors, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { dateIsRight } from '#lib/datecheck.ts';
	import { money, today } from '#lib/format.ts';
	import { netOfTotal, recoverableVatAed, purchaseVatDp, suggestVat, sumPurchaseVat } from '#lib/calc.ts';
	import { clean, isDate, isDecimal, length, optTrn, recoveryPercent } from '#lib/validators.ts';
	import {
		BLOCKED_CATEGORIES,
		CURRENCIES,
		DEDUCTIBILITY,
		EXPENSE_ATTRIBUTIONS,
		EXPENSE_CATEGORIES,
		EXPENSE_TREATMENTS,
		IMPORT_CUSTOMS,
		type EmployeeBenefit,
		type Expense,
		type ExpenseInput,
		type ExtractResult,
		type PurchaseLine,
		type TaxSettings,
		type VatRecoverySettings
	} from '#lib/types.ts';
	import { purchaseProject, type ProjectList } from '#lib/projects.ts';
	import { editPurchaseLine, purchaseLineInput, registeredForPurchase } from '#lib/purchasing.ts';
	import type { BankOverview } from '#lib/bank.ts';
	import { accountName } from '#lib/ledger.ts';
	import { fitsBill, type Supplier } from '#lib/suppliers.ts';
	import Field from './Field.svelte';
	import FxRate from './FxRate.svelte';
	import Icon from './Icon.svelte';
	import CustomFields from './CustomFields.svelte';
	import CountrySelect from './CountrySelect.svelte';
	import Picker from './Picker.svelte';
	import { readReceipt, ReceiptError, type Engine } from '#lib/receipts/reader.ts';
	import LinkedFiles from './LinkedFiles.svelte';
	import BenefitFields from './BenefitFields.svelte';
	import DimsPicker from './DimsPicker.svelte';
	import { decimalInput, sumAmounts } from '#lib/calc.ts';
	import AttachmentVersions from './AttachmentVersions.svelte';

	let {
		cid,
		expense = null,
		aiEnabled = false,
		prefill,
		total,
		bankKind,
		save,
		onsaved,
		onreload,
		oncancel,
		ondelete,
		correcting = false,
		profiles = []
	}: {
		cid: string;
		expense?: Expense | null;
		aiEnabled?: boolean;
		/** Values to start from (e.g. an AI-parsed document); highlighted as AI-filled. */
		prefill?: Partial<ExpenseInput>;
		/** What a bank line paid: net and VAT follow the treatment and add up to it, until one of them is typed. */
		total?: string;
		bankKind?: import('#lib/bank.ts').BankAccount['kind'];
		/** Custom persistence (document inbox converts instead of creating); hides the scan and attachment UI. */
		save?: (body: ExpenseInput) => Promise<Expense>;
		onsaved: (e: Expense) => void;
		/** Opens the form again on the purchase as it is now, when somebody else saved it meanwhile. */
		onreload?: () => Promise<unknown>;
		oncancel?: () => void;
		ondelete?: () => void;
		/** The corrected copy of `expense`, entered with its reversal (`save` posts both). */
		correcting?: boolean;
		/** Supplier profiles: the offices of the purchase's supplier to choose from. */
		profiles?: Supplier[];
	} = $props();
	// The supplier's office the purchase was dealt with: its profile's (the one linked, else the one that fits).
	// svelte-ignore state_referenced_locally
	let office = $state(expense?.supplier_office?.label ?? '');

	// Ledger / tax fields live in `more` (booleans and numbers), the rest of the form is text.
	type MoreKey =
		| 'service_start'
		| 'service_end'
		| 'class_id'
		| 'lease_id'
		| 'capitalize'
		| 'useful_life_months'
		| 'paid_at'
		| 'payment_method'
		| 'deductibility'
		| 'private_percent'
		| 'connected_person'
		| 'credit_note'
		| 'debit_note'
		| 'project_id'
		| 'customs_release'
		| 'lines'
		| 'employee_benefit'
		| 'account'
		| 'received_on'
		| 'vat_date'
		| 'due_date'
		| 'pay_later'
		| 'supplier_office'
		| 'intended_payment_method'
		| 'paid_in_cash'
		| 'paid_account'
		| 'dims';
	type Form = Required<{ [K in Exclude<keyof ExpenseInput, MoreKey | 'custom_fields'>]: string }>;
	const initial = (): Form => ({
		date: expense?.date ?? today(),
		supplier_name: expense?.supplier_name ?? '',
		supplier_trn: expense?.supplier_trn ?? '',
		supplier_country: expense?.supplier_country ?? 'AE',
		document_number: expense?.document_number ?? '',
		description: expense?.description ?? '',
		category: expense?.category ?? 'other',
		currency: expense?.currency ?? 'AED',
		exchange_rate: expense?.exchange_rate ?? '',
		net_amount: expense?.net_amount ?? '',
		vat_amount: expense?.vat_amount ?? '',
		treatment: expense?.treatment ?? 'standard',
		recoverable_percent: expense?.recoverable_percent ?? '100',
		notes: expense?.notes ?? '',
		original_document: expense?.original_document ?? '',
		permit_no: expense?.permit_no ?? '',
		supply_date: expense?.supply_date ?? '',
		import_value: expense?.import_value ?? '',
		attribution: expense?.attribution ?? 'taxable',
		customs: expense?.customs ?? 'reverse_charge'
	});
	// Like `expense`, `prefill` is read once: the parent remounts the form ({#key}) when it changes.
	const filledFrom = (p?: Partial<ExpenseInput>) =>
		Object.entries(p ?? {}).filter(([, v]) => v !== undefined && v !== null && v !== '').map(([k]) => k);
	const prefilled = () => Object.fromEntries(filledFrom(prefill).map((k) => [k, String(prefill![k as keyof ExpenseInput])]));
	let x = $state<Form>({ ...initial(), ...prefilled() });
	// svelte-ignore state_referenced_locally
	let custom = $state<Record<string, unknown>>({ ...(expense?.custom_fields ?? prefill?.custom_fields ?? {}) });
	// Read once, like `initial()`: the parent remounts the form per expense.
	const initialMore = () => ({
		period: !!expense?.service_start,
		service_start: expense?.service_start ?? '',
		service_end: expense?.service_end ?? '',
		capitalize: expense?.capitalize ?? false,
		useful_life_months: expense?.useful_life_months ? String(expense.useful_life_months) : '',
		// A bill to pay later (owed until its payments settle it); `paid_at` of a purchase paid when bought is kept.
		bill: !!expense?.due_date,
		due_date: expense?.due_date ?? '',
		paid_at: expense?.paid_at ?? '',
		received_on: expense?.received_on ?? '',
		vat_later: !!expense?.vat_date,
		vat_date: expense?.vat_date ?? '',
		account: expense?.account ?? '',
		payment_method: expense?.payment_method ?? (bankKind === 'cash' ? 'cash' : bankKind === 'card' ? 'credit_card' : ''),
		paid_account: expense?.paid_account ?? '',
		intended_payment_method: expense?.intended_payment_method ?? '',
		paid_in_cash: expense?.paid_in_cash ?? false,
		deductibility: expense?.deductibility ?? '',
		private_percent: expense?.private_percent ?? '0',
		connected_person: expense?.connected_person ?? false,
		doc: expense?.credit_note ? 'credit_note' : expense?.debit_note ? 'debit_note' : 'invoice',
		project_id: expense?.project_id ?? prefill?.project_id ?? '',
		customs_release: expense?.customs_release ?? false,
		dims: { ...(expense?.dims ?? prefill?.dims ?? {}) } as Record<string, string>
	});
	let more = $state(initialMore());
	// Lines of one supplier document (B001): each with its own category, VAT treatment, amounts and account.
	let lineKey = 0;
	const lineForm = (line?: Partial<PurchaseLine>) => ({
		key: ++lineKey,
		...editPurchaseLine({ ...line, attribution: line?.attribution ?? (x.attribution as PurchaseLine['attribution']) })
	});
	type LineForm = ReturnType<typeof lineForm>;
	// svelte-ignore state_referenced_locally
	const startLines = expense?.lines ?? prefill?.lines ?? [];
	let lines = $state<LineForm[]>(startLines.map(lineForm));
	let split = $state(startLines.length > 1);
	function splitLines() {
		lines = [
			lineForm({
				description: x.description,
				category: x.category as PurchaseLine['category'],
				treatment: x.treatment as PurchaseLine['treatment'],
				customs: x.customs as PurchaseLine['customs'],
				import_value: x.import_value,
				net_amount: x.net_amount,
				vat_amount: x.vat_amount,
				recoverable_percent: x.recoverable_percent,
				account: more.account || null,
				attribution: x.attribution as PurchaseLine['attribution'],
				deductibility: more.deductibility,
				employee_benefit: benefit,
				dims: more.dims
			}),
			newLine()
		];
		split = true;
	}
	/** On an edit, a line of a day without registration recovers nothing unless the user claims it (`vat_date_needed`). */
	const newLine = () => lineForm(expense && unregistered ? { recoverable_percent: '0' } : {});
	const mergedProject = $derived(purchaseProject(lines, more.project_id));
	function oneLine() {
		if (mergedProject === null) return;
		more.project_id = mergedProject;
		const l = lines[0];
		if (l) {
			Object.assign(x, {
				attribution: l.attribution,
				category: l.category,
				treatment: l.treatment,
				customs: l.customs ?? 'reverse_charge',
				import_value: '',
				net_amount: lineNet,
				vat_amount: lineVat,
				recoverable_percent: l.recoverable_percent
			});
			Object.assign(more, { account: l.account, deductibility: l.deductibility, dims: l.dims });
			benefit = { ...l.benefit };
		}
		split = false;
	}
	const lineNet = $derived(sumAmounts(lines.map((l) => decimalInput(l.net_amount))));
	const lineVat = $derived(sumPurchaseVat(lines.map((l) => decimalInput(l.vat_amount))));
	// svelte-ignore state_referenced_locally
	let benefit = $state<EmployeeBenefit>({ exception: 'none', ...(expense?.employee_benefit ?? {}) });
	// svelte-ignore state_referenced_locally
	let lastException = benefit.exception;
	$effect(() => {
		const e = benefit.exception;
		if (e === lastException) return;
		lastException = e;
		if (!recTouched && x.category === 'employee_benefits') x.recoverable_percent = e === 'none' ? '0' : '100';
	});
	// The chart's own expense accounts, for a cost booked elsewhere than its category's account.
	// svelte-ignore state_referenced_locally
	let classId = $state(expense?.class_id ?? '');
	// svelte-ignore state_referenced_locally
	let leaseId = $state(expense?.lease_id ?? '');
	let classes = $state<{ id: string; name: string; useful_life_months: number; }[]>([]);
	let leases = $state<{ id: string; name: string; exemption?: string; }[]>([]);
	let accounts = $state<{ value: string; label: string }[]>([]);
	onMount(() => {
		get<typeof classes>(`/api/companies/${cid}/ledger/asset-classes`).then(r => classes = r, () => { });
		get<{ framework?: string; accounts: { code: string; name: string; type: string; }[]; }>(`/api/companies/${cid}/ledger/settings`).then(
			(s) => {
				if (s.framework === 'ifrs') get<typeof leases>(`/api/companies/${cid}/ledger/leases`).then(r => leases = r.filter(l => !l.exemption), () => { });
				accounts = s.accounts.filter(a => a.type === 'expense').map(a => ({ value: a.code, label: `${a.code} ${accountName(a)}` }));
			},
			() => {} // the account choice is optional
		);
	});
	const accountOptions = $derived([{ value: '', label: t('bill.account_default') }, ...accounts]);
	const PAY_METHODS = ['bank_transfer', 'card', 'credit_card', 'cheque', 'cash', 'employee', 'marketplace'] as const;
	const BILL_METHODS = ['bank_transfer', 'cheque', 'cash', 'card'] as const;
	const deductOptions = (category: string, account?: string | null) => [
		{ value: '', label: t('lg.exp.deduct_default', { name: t(`lg.deduct.${category === 'entertainment' || account === '6500' ? 'client_entertainment' : 'normal'}`) }) },
		...DEDUCTIBILITY.map((d) => ({ value: d, label: t(`lg.deduct.${d}`) }))
	];
	let errors = $state<Record<string, string>>({});
	let error = $state('');
	let busy = $state(false);
	// The form is remounted per expense ({#key} in the parent), so reading the initial prop is intended.
	const init = () => ({
		readOnly: !!expense?.locked || !!expense?.reversal || !canWrite(),
		// Posted under "corrections by adjusting entries only": what reaches the books stays (docs/LEDGER.md).
		frozen: !!expense?.adjusting_only && !correcting,
		// Suggestions only fill fields the user hasn't typed into; existing values count as typed.
		vatTouched: expense ? expense.vat_amount !== suggestVat(expense.net_amount, expense.treatment, expense.customs, expense.currency, expense.import_value) : filledFrom(prefill).includes('vat_amount') && !(total && prefill!.net_amount === netOfTotal(total, prefill!.treatment ?? 'standard')),
		recTouched: !!expense || filledFrom(prefill).includes('recoverable_percent')
	});
	const { readOnly, frozen } = init();
	let { vatTouched, recTouched } = init();
	// As the server links it (`suppliers::link_to`): the profile it is linked to while its supplier stays, else the one
	// that fits.
	const supplierProfile = $derived.by(() => {
		const bill = { supplier_name: x.supplier_name, supplier_trn: x.supplier_trn.trim() || null };
		const fits = profiles.filter((p) => p.id && fitsBill(p, bill));
		return fits.find((p) => p.id === expense?.supplier_id) ?? (fits.length === 1 ? fits[0] : undefined);
	});
	const offices = $derived(supplierProfile?.offices ?? []);
	let lastVatKey = `${x.net_amount}|${x.treatment}|${x.customs}|${x.currency}|${x.import_value}`;
	let lastTreatment = x.treatment;
	let netTouched = false;
	let lastCategory = x.category;
	$effect(() => {
		const key = `${x.net_amount}|${x.treatment}|${x.customs}|${x.currency}|${x.import_value}`;
		if (key === lastVatKey) return;
		const treated = x.treatment !== lastTreatment;
		[lastVatKey, lastTreatment] = [key, x.treatment];
		if (total && treated && !vatTouched && !netTouched) {
			x.net_amount = netOfTotal(total, x.treatment);
			if (x.treatment === 'standard') {
				// Of a price with VAT in it the VAT is the rest, to the fils: not worked out from the net again.
				x.vat_amount = sumAmounts([total, `-${x.net_amount}`]);
				lastVatKey = `${x.net_amount}|${x.treatment}|${x.customs}|${x.currency}|${x.import_value}`;
				return;
			}
		}
		const s = suggestVat(x.net_amount, x.treatment, x.customs, x.currency, x.import_value);
		// Goods under a customs suspension carry no VAT: the suggestion wins even over a typed amount.
		if ((!vatTouched || (x.treatment === 'import_goods' && x.customs === 'suspended')) && s) x.vat_amount = s;
	});
	$effect(() => {
		const c = x.category;
		if (c === lastCategory) return;
		lastCategory = c;
		if (!recTouched) x.recoverable_percent = BLOCKED_CATEGORIES.includes(c as never) ? '0' : '100';
		// An advance is money held with the supplier: no VAT, paid when made.
		if (c === 'supplier_advance') Object.assign(x, { treatment: 'out_of_scope', vat_amount: '0' }), (more.bill = false);
	});

	// Attachment: undefined = unchanged, null = remove, object = upload on save.
	const MAX_BYTES = 5 * 1024 * 1024;
	const ACCEPT = ['image/png', 'image/jpeg', 'image/webp', 'application/pdf'];
	let pending = $state<{ dataUrl: string; name: string; type: string } | null | undefined>(undefined);
	let existingUrl = $state<string | null>(null);
	let fileError = $state('');

	// A company with exempt supplies says what each purchase is used for (partial exemption).
	let exemptSupplies = $state(false);
	let calendar = $state<TaxSettings>();
	onMount(() => {
		get<TaxSettings>(`/api/companies/${cid}/tax-settings`).then(
			(s) => (calendar = s),
			() => {} // without access to the tax settings the company's profile decides
		);
		get<VatRecoverySettings>(`/api/companies/${cid}/tax-settings/recovery`).then(
			(s) => (exemptSupplies = s.exempt_supplies),
			() => {} // without access to the tax settings the choice shows only when already made
		);
	});

	// Cash floats a purchase paid in cash can come out of (docs/BANK.md "Cash floats"); without the bank area, none.
	let floats = $state<{ code: string; name: string }[]>([]);
	onMount(() => {
		get<BankOverview>(`/api/companies/${cid}/bank/accounts`).then(
			(r) => (floats = r.accounts.filter((a) => a.kind === 'cash' && !a.archived).map((a) => ({ code: a.ledger_code, name: a.name }))),
			() => {}
		);
	});

	let projects = $state<{ id: string; name: string; active: boolean }[]>([]);
	function projectOptions(selected: string, inherit = false) {
		const choices = projects.filter((p) => p.active || p.id === selected).map((p) => ({ value: p.id, label: p.name }));
		if (selected && !choices.some((p) => p.value === selected)) choices.push({ value: selected, label: t('pj.saved_project') });
		return [{ value: '', label: t(inherit && more.project_id ? 'pj.purchase_project' : 'pj.none') }, ...choices];
	}
	onMount(() => {
		get<ProjectList>(`/api/companies/${cid}/projects`).then(
			(r) => (projects = r.projects.map((p) => ({ id: p.id, name: p.name, active: p.status === 'active' }))),
			() => {} // the picker is optional
		);
	});

	onMount(async () => {
		if (!expense?.has_attachment) return;
		try {
			existingUrl = URL.createObjectURL(await getBlob(`/api/companies/${cid}/expenses/${expense.id}/attachment`));
		} catch {
			/* preview is optional */
		}
	});
	onDestroy(() => existingUrl && URL.revokeObjectURL(existingUrl));

	function readFile(file: File): Promise<string> {
		return new Promise((resolve, reject) => {
			const r = new FileReader();
			r.onload = () => resolve(String(r.result));
			r.onerror = () => reject(r.error);
			r.readAsDataURL(file);
		});
	}

	async function takeFile(input: HTMLInputElement): Promise<{ dataUrl: string; name: string; type: string } | null> {
		fileError = '';
		const file = input.files?.[0];
		input.value = '';
		if (!file) return null;
		if (!ACCEPT.includes(file.type)) return (fileError = t('v.invalid_file')), null;
		if (file.size > MAX_BYTES) return (fileError = t('v.file_too_large')), null;
		return { dataUrl: await readFile(file), name: file.name, type: file.type };
	}

	// AI extraction ------------------------------------------------------------------------
	let scanning = $state(false);
	let scan = $state<ExtractResult | null>(null);
	let scanError = $state('');
	let needsAiSetup = $state(false);
	let aiKeys = $state<string[]>(Object.keys(prefilled()));

	let engine = $state<Engine | 'cloud' | ''>('');
	let stage = $state<'loading' | 'reading' | 'understanding' | ''>('');
	let pct = $state(0);

	function apply(suggestion: Record<string, unknown>) {
		const filled: string[] = [];
		if (Array.isArray(suggestion.lines) && suggestion.lines.length > 1) {
			lines = (suggestion.lines as Partial<PurchaseLine>[]).map(lineForm);
			split = true;
		}
		for (const [k, v] of Object.entries(suggestion)) {
			if (v === undefined || v === null || v === '' || !(k in x)) continue;
			x[k as keyof Form] = String(v);
			filled.push(k);
		}
		if (filled.includes('vat_amount')) vatTouched = true;
		if (filled.includes('recoverable_percent')) recTouched = true;
		aiKeys = filled;
	}

	/** Default path: OCR (and Chrome's built-in model when present) on this device, nothing uploaded. */
	async function scanLocal(e: Event) {
		const input = e.target as HTMLInputElement;
		const file = input.files?.[0];
		const picked = await takeFile(input);
		if (!picked || !file) return;
		scanning = true;
		scanError = '';
		needsAiSetup = false;
		scan = null;
		engine = '';
		try {
			const res = await readReceipt(file, (s, r) => ((stage = s), (pct = Math.round(r * 100))));
			apply(res.suggestion);
			scan = { suggestion: res.suggestion, confidence: res.confidence, notes: res.issues.map((i) => t(`rcpt.issue.${i}`)).join(' ') };
			engine = res.engine;
			pending = picked;
		} catch (err) {
			const pdf = err instanceof ReceiptError && err.code === 'pdf_unsupported';
			scanError = pdf ? t('rcpt.pdf_unsupported') : t('rcpt.failed');
		} finally {
			scanning = false;
			stage = '';
		}
	}

	async function scanFile(e: Event) {
		const picked = await takeFile(e.target as HTMLInputElement);
		if (!picked) return;
		scanning = true;
		scanError = '';
		needsAiSetup = false;
		try {
			const res = await post<ExtractResult>(`/api/companies/${cid}/expenses/extract`, { file: picked.dataUrl });
			apply(res.suggestion);
			scan = res;
			engine = 'cloud';
			pending = picked;
		} catch (err) {
			if (err instanceof ApiError && err.error === 'ai_not_configured') needsAiSetup = true;
			else if (err instanceof ApiError && err.fields.file) scanError = tc('v', err.fields.file);
			else scanError = errorText(err);
		} finally {
			scanning = false;
		}
	}

	// Save -----------------------------------------------------------------------------------
	const opt = (v: string) => (v.trim() ? v.trim() : undefined);

	function validate() {
		return clean({
			date: isDate(x.date) ? null : 'invalid_date',
			supply_date: x.supply_date && !isDate(x.supply_date) ? 'invalid_date' : null,
			supplier_name: length(x.supplier_name, 1, 200),
			supplier_trn: optTrn(x.supplier_trn.trim()),
			supplier_country: /^[A-Za-z]{2}$/.test(x.supplier_country.trim()) ? null : 'invalid',
			document_number: length(x.document_number, 0, 100, false),
			description: length(x.description, 1, 500),
			exchange_rate: x.currency !== 'AED' && !(isDecimal(x.exchange_rate, 6) && Number(x.exchange_rate) > 0) ? 'invalid_decimal' : null,
			net_amount: split ? null : !x.net_amount.trim() ? 'required' : isDecimal(x.net_amount, 2) ? null : 'invalid_decimal',
			vat_amount: split || !x.vat_amount.trim() || isDecimal(x.vat_amount, purchaseVatDp(x.currency, x.treatment, x.customs)) ? null : 'invalid_decimal',
			recoverable_percent: split || recoveryPercent(x.recoverable_percent, more.payment_method, more.doc === 'credit_note') ? null : 'out_of_range',
			notes: length(x.notes, 0, 2000, false),
			original_document: more.doc !== 'invoice' ? length(x.original_document, 0, 100, false) : null,
			import_value: !split && imported && x.import_value && !isDecimal(decimalInput(x.import_value), 2) ? 'invalid_decimal' : null,
			permit_no: imported ? length(x.permit_no, 0, 20, false) : null,
			// Only what is shown and sent (`submit`): a customs release hides the period and the asset.
			service_start: more.period && !more.capitalize && !release && !isDate(more.service_start) ? 'invalid_date' : null,
			service_end:
				more.period && !more.capitalize && !release && (!isDate(more.service_end) || more.service_end < more.service_start) ? 'out_of_range' : null,
			useful_life_months:
				more.capitalize && more.doc !== 'credit_note' && !release && !(/^\d+$/.test(more.useful_life_months) && +more.useful_life_months >= 1 && +more.useful_life_months <= 600)
					? 'out_of_range'
					: null,
			due_date: more.bill && more.due_date && (!isDate(more.due_date) || more.due_date < x.date) ? 'out_of_range' : null,
			received_on: more.received_on && (!isDate(more.received_on) || more.received_on < x.date) ? 'out_of_range' : null,
			vat_date: more.vat_later && more.doc !== 'credit_note' && (!isDate(more.vat_date) || more.vat_date < (more.received_on || x.date)) ? 'out_of_range' : null,
			private_percent: isDecimal(more.private_percent || '0', 2) && Number(more.private_percent || 0) <= 100 ? null : 'out_of_range',
			...(split ? lineErrors() : {})
		});
	}

	function lineErrors(): Record<string, string | null> {
		const out: Record<string, string | null> = {};
		lines.forEach((l, i) => {
			out[`lines.${i}.description`] = length(l.description, 1, 500);
			if (l.treatment === 'import_goods' && l.customs !== 'suspended' && l.import_value) out[`lines.${i}.import_value`] = isDecimal(decimalInput(l.import_value), 2, true) ? null : 'invalid_decimal';
			out[`lines.${i}.net_amount`] = isDecimal(decimalInput(l.net_amount), 2, true) ? null : 'invalid_decimal';
			out[`lines.${i}.vat_amount`] = !l.vat_amount.trim() || isDecimal(decimalInput(l.vat_amount), purchaseVatDp(x.currency, l.treatment, l.customs), true) ? null : 'invalid_decimal';
			out[`lines.${i}.recoverable_percent`] = recoveryPercent(decimalInput(l.recoverable_percent), more.payment_method, more.doc === 'credit_note') ? null : 'out_of_range';
		});
		if (Number(lineNet) < 0) out.lines = 'out_of_range';
		return out;
	}

	async function submit(e: SubmitEvent) {
		e.preventDefault();
		errors = validate();
		if (Object.keys(errors).length) return;
		if (!(await dateIsRight(x.date, expense?.date)) || !(await dateIsRight(x.supply_date, expense?.supply_date))) return;
		const body: ExpenseInput = {
			date: x.date,
			supplier_name: x.supplier_name.trim(),
			supplier_trn: opt(x.supplier_trn)?.toUpperCase(),
			supplier_country: x.supplier_country.trim().toUpperCase(),
			document_number: opt(x.document_number),
			description: x.description.trim(),
			category: x.category as ExpenseInput['category'],
			currency: x.currency,
			exchange_rate: x.currency === 'AED' ? undefined : x.exchange_rate.trim(),
			net_amount: split ? lineNet : x.net_amount.trim(),
			vat_amount: split ? lineVat : x.vat_amount.trim() || '0',
			treatment: (split ? lines[0].treatment : x.treatment) as ExpenseInput['treatment'],
			recoverable_percent: (split ? lines[0].recoverable_percent : x.recoverable_percent).trim(),
			lines: split ? lines.map(purchaseLineInput) : undefined,
			dims: more.dims,
			account: split ? undefined : more.account || null,
			employee_benefit: !split && x.category === 'employee_benefits' ? benefit : undefined,
			received_on: more.received_on || undefined,
			supply_date: x.supply_date || undefined,
			vat_date: more.vat_later && more.doc !== 'credit_note' ? more.vat_date : undefined,
			due_date: more.bill ? more.due_date || undefined : undefined,
			pay_later: more.bill,
			intended_payment_method: more.bill ? ((more.intended_payment_method || null) as ExpenseInput['intended_payment_method']) : undefined,
			paid_in_cash: more.payment_method === 'employee' && more.paid_in_cash,
			notes: opt(x.notes),
			service_start: more.period && !more.capitalize && !release ? more.service_start : undefined,
			service_end: more.period && !more.capitalize && !release ? more.service_end : undefined,
			class_id: more.capitalize && classId ? classId : undefined,
			lease_id: !more.capitalize && !split && x.category === 'rent' && leaseId ? leaseId : undefined,
			capitalize: more.capitalize && more.doc !== 'credit_note' && !release,
			useful_life_months: more.capitalize && more.doc !== 'credit_note' && !release ? Number(more.useful_life_months) : undefined,
			paid_at: more.bill ? undefined : more.paid_at || undefined,
			payment_method: (more.payment_method || undefined) as ExpenseInput['payment_method'],
			paid_account: !more.bill && more.payment_method === 'cash' ? more.paid_account || null : null,
			deductibility: more.deductibility || undefined,
			private_percent: more.private_percent.trim() || '0',
			connected_person: more.connected_person,
			credit_note: more.doc === 'credit_note',
			debit_note: more.doc === 'debit_note',
			original_document: more.doc !== 'invoice' ? opt(x.original_document) : undefined,
			import_value: !split && imported && x.customs !== 'suspended' ? opt(decimalInput(x.import_value)) : undefined,
			permit_no: imported ? opt(x.permit_no) : undefined,
			attribution: x.attribution as ExpenseInput['attribution'],
			customs: x.treatment === 'import_goods' ? (x.customs as ExpenseInput['customs']) : undefined,
			customs_release: release,
			project_id: more.project_id || null,
			custom_fields: custom,
			supplier_office: offices.length ? { label: office } : undefined
		};
		busy = true;
		error = '';
		try {
			const base = `/api/companies/${cid}/expenses`;
			// An edit names the version it started from: a change someone saved meanwhile is refused, not overwritten.
			const send = (extra: { allow_duplicate?: boolean }) => {
				const b = { ...body, ...extra, ...(expense ? { updated_at: expense.updated_at } : {}) };
				return save ? save(b) : expense ? put<Expense>(`${base}/${expense.id}`, b) : post<Expense>(base, b);
			};
			let saved: Expense;
			try {
				saved = await send({});
			} catch (err) {
				if (!(err instanceof ApiError && err.error === 'duplicate')) throw err;
				// The same supplier and number again: a supplier that restarts its numbering, or a real duplicate.
				if (!(await ask({ title: t('exp.duplicate_title'), body: t('exp.duplicate_body'), confirm: t('exp.duplicate_confirm') }))) return;
				saved = await send({ allow_duplicate: true });
			}
			if (!save && pending !== undefined) {
				// The expense is already saved: a failed upload is reported but doesn't lose it.
				try {
					await put(`${base}/${saved.id}/attachment`, { file: pending?.dataUrl ?? null });
					saved = await get<Expense>(`${base}/${saved.id}`);
				} catch (err) {
					toastError(err);
				}
			}
			onsaved(saved);
		} catch (err) {
			if (expense && onreload && (await changedMeanwhile(err, onreload))) return;
			error = errorText(err);
			// The document inbox wraps this form in an expense object.
			errors = Object.fromEntries(Object.entries(fieldErrors(err)).map(([key, code]) => [key.replace(/^expense\./, ''), code]));
		} finally {
			busy = false;
		}
	}

	const categories = $derived(EXPENSE_CATEGORIES.map((c) => ({ value: c, label: tc('cat', c) })));
	const treatments = $derived(EXPENSE_TREATMENTS.map((c) => ({ value: c, label: tc('treat', c) })));
	const currencies = CURRENCIES.map((c) => ({ value: c, label: c }));
	const docKinds = $derived(
		(['invoice', 'credit_note', 'debit_note'] as const).filter((k) => !bankKind || k !== 'credit_note').map((k) => ({
			value: k,
			label: t(`exp.doc.${k}`),
			hint: k === 'credit_note' ? t('exp.credit_note_hint') : k === 'debit_note' ? t('exp.debit_note_hint') : undefined
		}))
	);
	// Not registered for VAT: the server books the VAT of a new purchase as cost (docs/PURCHASING.md "Lines").
	const unregistered = $derived(!registeredForPurchase(
		!!app.company?.profile.vat_registered, calendar, x.date, x.supply_date || '', more.received_on,
		more.vat_later && more.doc !== 'credit_note' ? more.vat_date : ''
	));
	const noRecovery = $derived(!expense && unregistered);
	const blocked = $derived(BLOCKED_CATEGORIES.includes(x.category as never));
	const recoverable = $derived(recoverableVatAed(split ? lines : [x], x.currency === 'AED' ? '1' : x.exchange_rate));
	const imported = $derived(split ? lines.some((l) => l.treatment === 'import_goods') : x.treatment === 'import_goods');
	const release = $derived(!split && imported && x.customs !== 'suspended' && more.customs_release);
	const claimsVat = $derived(['standard', 'reverse_charge'].includes(x.treatment) || (imported && x.customs !== 'suspended'));
	// Executive Regulation Art. 54(3), MD 256/2026: a supply from 1 January 2027 paid, or to be paid, in cash above AED
	// 100,000 (the value without VAT) recovers no input VAT. The server decides; this only warns while typing.
	const inCash = $derived(
		more.bill ? more.intended_payment_method === 'cash' : more.payment_method === 'cash' || (more.payment_method === 'employee' && more.paid_in_cash)
	);
	const valueAed = $derived(Number(split ? lineNet : decimalInput(x.net_amount)) * (x.currency === 'AED' ? 1 : Number(x.exchange_rate) || 0));
	const cashOver = $derived(inCash && (x.supply_date || x.date) >= '2027-01-01' && valueAed > 100000 && more.doc !== 'credit_note');
	const splitAttribution = $derived(
		exemptSupplies || x.attribution !== 'taxable' || [...startLines, ...lines].some((l) => l.attribution && l.attribution !== 'taxable')
	);
	const showAttribution = $derived(!split && claimsVat && (exemptSupplies || x.attribution !== 'taxable'));
	const attributions = $derived(EXPENSE_ATTRIBUTIONS.map((a) => ({ value: a, label: t(`vr.attr.${a}`), hint: t(`vr.attr.${a}_hint`) })));
	const customsOptions = $derived(IMPORT_CUSTOMS.map((c) => ({ value: c, label: t(`vr.customs.${c}`), hint: t(`vr.customs.${c}_hint`) })));
	const isImage = (type?: string) => !!type && type.startsWith('image/');
	const ai = (k: string) => aiKeys.includes(k);
</script>

<form class="stack loose" onsubmit={submit} novalidate>
	{#if error}<div class="alert danger" role="alert">{error}</div>{/if}
	{#if expense?.locked}<div class="alert warn"><Icon name="lock" size={18} /> {t('exp.locked')}</div>{/if}
	{#if frozen}
		<div class="alert"><Icon name="lock" size={18} /> <bdi>{expense?.imported_cutover ? t('err.opening_balance') : t('exp.adjusting_banner')}</bdi></div>
	{/if}
	{#if correcting}<div class="alert warn">{t('exp.correcting_banner')}</div>{/if}
	{#if expense?.rate_unchecked}<div class="alert warn">{t('exp.rate_unchecked', { currency: expense.currency })}</div>{/if}
	{#if expense?.approval === 'pending'}<div class="alert warn">{t('apr.pending_banner')}</div>{/if}
	{#if expense?.approval === 'rejected'}
		<div class="alert danger">{t('apr.rejected_banner', { name: expense.decision?.by_name ?? '', comment: expense.decision?.comment ?? '' })}</div>
	{/if}

	{#if !readOnly && !save && !frozen}
		<div class="card soft stack tight">
			<div class="row between wrap">
				<div class="row wrap">
					<label class="btn primary">
						<Icon name="camera" size={18} />{scanning && engine !== 'cloud' && stage ? t('rcpt.scanning') : t('rcpt.scan')}
						<input class="sr-only" type="file" accept="image/*" onchange={scanLocal} disabled={scanning} />
					</label>
					{#if aiEnabled}
						<label class="btn">
							<Icon name="search" size={18} />{t('rcpt.scan_cloud')}
							<input class="sr-only" type="file" accept={ACCEPT.join(',')} onchange={scanFile} disabled={scanning} />
						</label>
					{/if}
				</div>
				{#if scan}<span class="badge {scan.confidence === 'high' ? 'ok' : scan.confidence === 'medium' ? 'warn' : 'danger'}">{t('exp.confidence', { level: tc('conf', scan.confidence) })}</span>{/if}
			</div>
			{#if scanning && stage}
				<progress max="100" value={stage === 'understanding' ? 100 : pct} aria-label={t('rcpt.scanning')}></progress>
				<p class="small muted" aria-live="polite">{t(`rcpt.${stage}`, { pct })}</p>
			{:else if scanning}
				<p class="small muted" aria-live="polite">{t('exp.scanning')}</p>
			{/if}
			<p class="small muted">{t('rcpt.privacy')}{#if aiEnabled}{' '}{t('rcpt.cloud_privacy')}{/if}</p>
			{#if scan}
				<p class="small" role="status">
					{engine === 'gemini-nano' ? t('rcpt.done_nano') : engine === 'ocr' ? t('rcpt.done_ocr') : t('exp.scan_done')}{#if scan.notes}{' '}{scan.notes}{/if}
				</p>
			{/if}
			{#if scanError}<p class="err" role="alert">{scanError}</p>{/if}
			{#if needsAiSetup}<p class="err" role="alert">{t('err.ai_not_configured')} <a href="/c/{cid}/settings?tab=ai">{t('exp.ai_setup')}</a></p>{/if}
		</div>
	{/if}

	<fieldset class="stack loose" disabled={readOnly}>
		<div class="grid c2">
			<div class:ai={ai('date')}><Field id="ex-date" disabled={frozen} label={t('exp.date')} type="date" bind:value={x.date} error={errors.date} /></div>
			<div class:ai={ai('document_number')}><Field id="ex-doc" disabled={frozen} label={t('exp.document_number')} bind:value={x.document_number} optional dir="ltr" error={errors.document_number} /></div>
			<div><Field id="ex-supply-date" disabled={frozen} label={t('vr.supply_date')} type="date" bind:value={x.supply_date} optional hint={t('vr.supply_date_hint')} error={errors.supply_date} /></div>
			<div><Field id="ex-received" disabled={frozen} label={t('bill.received_on')} type="date" bind:value={more.received_on} optional hint={t('bill.received_hint')} error={errors.received_on} /></div>
			{#if more.doc !== 'credit_note'}
				<div class="stack tight">
					<label class="check"><input type="checkbox" bind:checked={more.vat_later} disabled={frozen} /><span>{t('bill.claim_later')}</span></label>
					{#if more.vat_later}<Field id="ex-vat-date" disabled={frozen} label={t('bill.vat_date')} type="date" bind:value={more.vat_date} hint={t('bill.vat_date_hint')} error={errors.vat_date} />{/if}
				</div>
			{/if}
			<div class:ai={ai('supplier_name')}><Field id="ex-supplier" disabled={frozen} label={t('exp.supplier_name')} bind:value={x.supplier_name} error={errors.supplier_name} /></div>
			<div class:ai={ai('supplier_trn')}>
				<Field
					id="ex-trn"
					disabled={frozen}
					label={t('exp.supplier_trn')}
					bind:value={x.supplier_trn}
					optional
					inputmode="numeric"
					maxlength={15}
					dir="ltr"
					hint={t('exp.supplier_trn_hint')}
					error={errors.supplier_trn}
				/>
			</div>
			<div class:ai={ai('supplier_country')}><CountrySelect id="ex-country" disabled={frozen} label={t('exp.supplier_country')} bind:value={x.supplier_country} error={errors.supplier_country} /></div>
			{#if offices.length}
				<div>
					<Field
						id="ex-office"
						label={t('sup.office_dealt')}
						bind:value={office}
						options={[{ value: '', label: t('sup.office_registered') }, ...offices.map((o) => ({ value: o.label, label: o.label }))]}
						hint={t('sup.office_dealt_hint')}
						error={errors.supplier_office}
					/>
				</div>
			{/if}
			{#if !split}<div class:ai={ai('category')}><Field id="ex-category" disabled={frozen} label={t('exp.category')} bind:value={x.category} options={categories} /></div>{/if}
			<div class="span2" class:ai={ai('description')}><Field id="ex-desc" disabled={frozen} label={t('exp.description')} bind:value={x.description} error={errors.description} /></div>
			{#if projects.length || more.project_id}
				<div>
					<Field
						id="ex-project"
						label={t('pj.project')}
						bind:value={more.project_id}
						options={projectOptions(more.project_id)}
					/>
				</div>
			{/if}
			{#if !split}
			<div class:ai={ai('treatment')}><Field id="ex-treatment" disabled={frozen} label={t('exp.treatment')} bind:value={x.treatment} options={treatments} /></div>
			{/if}
			{#if imported}
				<div><Field id="ex-permit" disabled={frozen} label={t('exp.permit_no')} bind:value={x.permit_no} optional maxlength={20} dir="ltr" hint={t('exp.permit_no_hint')} error={errors.permit_no} /></div>
			{#if !split}
				{#if x.customs !== 'suspended'}
					<Field id="ex-import-value" disabled={frozen} label={t('vr.import_value')} hint={t('vr.import_value_hint')} bind:value={x.import_value} optional inputmode="decimal" dir="ltr" error={errors.import_value} />
				{/if}
				<div class="span2 stack tight">
					<Picker id="ex-customs" disabled={frozen} label={t('vr.customs')} bind:value={x.customs} options={customsOptions} error={errors.customs} />
					{#if x.customs !== 'suspended'}
						<label class="check"><input type="checkbox" bind:checked={more.customs_release} disabled={frozen} /><span>{t('vr.release')}</span></label>
						<span class="hint">{t('vr.release_hint')}</span>
					{/if}
				</div>
			{/if}
			{/if}
			<div class:ai={ai('currency')}><Field id="ex-currency" disabled={frozen || !!bankKind} label={t('ed.currency')} bind:value={x.currency} options={currencies} /></div>
			{#if x.currency !== 'AED'}
				<div class:ai={ai('exchange_rate')}>
					<FxRate {cid} id="ex-fx" disabled={frozen} label={t('ed.exchange_rate')} currency={x.currency} date={x.supply_date || x.date} bind:value={x.exchange_rate} error={errors.exchange_rate} />
				</div>
			{/if}
			{#if split}
				<div class="span2 stack tight">
					<div class="row between wrap">
						<span class="label">{t('bill.lines')}</span>
						{#if !frozen}<button type="button" class="btn sm ghost" disabled={mergedProject === null} onclick={oneLine}>{t('bill.one_line')}</button>{/if}
					</div>
					{#if !frozen && mergedProject === null}<span class="hint" dir="auto">{t('pj.merge_projects')}</span>{/if}
					{#if errors.lines}<span class="err" role="alert">{tc('v', errors.lines)}</span>{/if}
					{#each lines as l, i (l.key)}
						<div class="card line stack tight">
							<div class="row between">
								<strong class="small">{t('bill.line_n', { n: i + 1 })}</strong>
								{#if !frozen && lines.length > 2}
									<button type="button" class="btn sm ghost icon" aria-label={t('bill.remove_line', { n: i + 1 })} title={t('bill.remove_line', { n: i + 1 })} onclick={() => (lines = lines.filter((m) => m.key !== l.key))}><Icon name="trash" size={16} /></button>
								{/if}
							</div>
							<div class="grid c3">
								<div class="span-all"><Field id="ex-l{i}-desc" disabled={frozen} label={t('exp.description')} bind:value={l.description} error={errors[`lines.${i}.description`]} /></div>
								<Field id="ex-l{i}-cat" disabled={frozen} label={t('exp.category')} bind:value={l.category} options={categories} />
								<Field id="ex-l{i}-treat" disabled={frozen} label={t('exp.treatment')} bind:value={l.treatment} options={treatments} />
								{#if accounts.length}<Field id="ex-l{i}-acct" disabled={frozen} label={t('bill.account')} bind:value={l.account} options={accountOptions} error={errors[`lines.${i}.account`]} />{/if}
								{#if l.treatment === 'import_goods'}
									<Picker id="ex-l{i}-customs" disabled={frozen} label={t('vr.customs')} bind:value={l.customs} options={customsOptions} />
									{#if l.customs !== 'suspended'}
										<Field id="ex-l{i}-import" disabled={frozen} label={t('vr.import_value')} hint={t('vr.import_value_hint')} bind:value={l.import_value} optional inputmode="decimal" dir="ltr" error={errors[`lines.${i}.import_value`]} />
									{/if}
								{/if}
								<Field id="ex-l{i}-net" disabled={frozen} label={t('exp.net_amount')} bind:value={l.net_amount} inputmode="decimal" dir="ltr" error={errors[`lines.${i}.net_amount`]} />
								<Field id="ex-l{i}-vat" disabled={frozen} label={t('exp.vat_amount')} bind:value={l.vat_amount} inputmode="decimal" dir="ltr" error={errors[`lines.${i}.vat_amount`]} />
								{#if !noRecovery}<Field id="ex-l{i}-rec" disabled={frozen} label={t('exp.recoverable')} bind:value={l.recoverable_percent} inputmode="decimal" dir="ltr" error={errors[`lines.${i}.recoverable_percent`]} />{/if}
								{#if projects.length || l.project_id || more.project_id}
									<Field id="ex-l{i}-project" label={t('pj.project')} bind:value={l.project_id} options={projectOptions(l.project_id, true)} />
								{/if}
								{#if splitAttribution}
									<Field id="ex-l{i}-attribution" disabled={frozen} label={t('vr.attribution')} bind:value={l.attribution} options={attributions} error={errors[`lines.${i}.attribution`]} />
								{/if}
								<DimsPicker {cid} id="ex-l{i}-dims" bind:value={l.dims} required="purchases" disabled={frozen} error={errors[`lines.${i}.dims`]} />
							</div>
							{#if l.category === 'employee_benefits'}
								<BenefitFields id="ex-l{i}-benefit" bind:value={l.benefit} disabled={frozen} />
							{/if}
							{#if i === 0 && !readOnly}
								<div class="row wrap">
									{#if !frozen && splitAttribution}
										<button type="button" class="btn sm ghost" onclick={() => { for (const row of lines) row.attribution = l.attribution; }}>{t('bill.copy_vat_use')}</button>
									{/if}
									<button type="button" class="btn sm ghost" onclick={() => { for (const row of lines) row.deductibility = l.deductibility; }}>{t('bill.copy_tax_tag')}</button>
								</div>
							{/if}
						</div>
					{/each}
					<div class="row between wrap">
						{#if !frozen}<button type="button" class="btn sm" onclick={() => (lines = [...lines, newLine()])}><Icon name="plus" size={16} />{t('bill.add_line')}</button>{:else}<span></span>{/if}
						<span class="small">{t('bill.lines_total')}: <span class="num strong">{money(lineNet, x.currency)}</span> + <span class="num">{money(lineVat, x.currency)}</span></span>
					</div>
				</div>
			{:else}
			<div class:ai={ai('net_amount')}><Field id="ex-net" disabled={frozen} label={t('exp.net_amount')} bind:value={x.net_amount} inputmode="decimal" dir="ltr" error={errors.net_amount} oninput={() => (netTouched = true)} /></div>
			<div class:ai={ai('vat_amount')}>
				<Field
					id="ex-vat"
					disabled={frozen}
					label={t('exp.vat_amount')}
					bind:value={x.vat_amount}
					inputmode="decimal"
					dir="ltr"
					hint={t('exp.vat_hint')}
					error={errors.vat_amount}
					oninput={() => (vatTouched = true)}
				/>
			</div>
			{#if noRecovery}
				<p class="small muted">{t('bill.not_registered')}</p>
			{:else}
			<div class:ai={ai('recoverable_percent')}>
				<Field
					id="ex-rec"
					disabled={frozen}
					label={t('exp.recoverable')}
					bind:value={x.recoverable_percent}
					inputmode="decimal"
					dir="ltr"
					hint={blocked ? t('exp.blocked_hint') : undefined}
					error={errors.recoverable_percent}
					oninput={() => (recTouched = true)}
				/>
			</div>
			{/if}
				{#if accounts.length && x.category !== 'supplier_advance'}
					<div><Field id="ex-account" disabled={frozen} label={t('bill.account')} bind:value={more.account} options={accountOptions} error={errors.account} /></div>
				{/if}
				{#if x.category !== 'supplier_advance'}<DimsPicker {cid} id="ex-dims" bind:value={more.dims} required="purchases" disabled={frozen} error={errors.dims} />{/if}
				{#if x.category !== 'supplier_advance' && !frozen}
					<div class="span2 stack tight">
						<button type="button" class="btn sm ghost split" onclick={splitLines}><Icon name="plus" size={16} />{t('bill.split')}</button>
						<span class="hint">{t('bill.split_hint')}</span>
					</div>
				{/if}
			{/if}
			{#if showAttribution}
				<div class="span2" class:ai={ai('attribution')}>
					<Picker id="ex-attribution" disabled={frozen} label={t('vr.attribution')} bind:value={x.attribution} options={attributions} error={errors.attribution} />
				</div>
			{/if}
		</div>
		{#if !split && x.category==='rent' && leases.length && !more.capitalize}
			<Field id="ex-lease" label={t('fa.lease')} bind:value={leaseId} disabled={frozen} options={[{value:'',label:t('common.none')},...leases.map(l=>({value:l.id,label:l.name}))]} error={errors.lease_id}/>
		{/if}
		{#if !split && x.category === 'employee_benefits'}<BenefitFields id="ex-benefit" bind:value={benefit} disabled={frozen} />{/if}
		{#if x.category === 'supplier_advance'}<p class="small muted">{t('bill.advance_hint')}</p>{/if}
		{#if showAttribution && x.attribution === 'residual'}<p class="small muted">{t('vr.preview_residual')}</p>
		{:else if showAttribution && x.attribution === 'exempt'}<p class="small muted">{t('vr.preview_exempt')}</p>
		{:else if recoverable && !noRecovery && !cashOver && !expense?.cash_blocked}<p class="small muted">{t('exp.recoverable_preview', { amount: money(recoverable) })}</p>{/if}

		<div class="stack tight">
			{#if !bankKind}
				<div class="grid c2">
					<Field
						id="ex-method"
						label={t('lg.exp.payment_method')}
						bind:value={more.payment_method}
						options={[{ value: '', label: t('lg.exp.method_default') }, ...PAY_METHODS.map((m) => ({ value: m, label: t(`lg.method.${m}`) }))]}
					/>
					<div class="stack tight">
						<label class="check"><input type="checkbox" bind:checked={more.bill} disabled={x.category === 'supplier_advance'} /><span>{t('bill.pay_later')}</span></label>
						{#if more.bill}<Field id="ex-due" label={t('bill.due_date')} type="date" bind:value={more.due_date} optional hint={t('bill.due_hint')} error={errors.due_date} />{/if}
						<span class="hint">{t('bill.pay_later_hint')}</span>
					</div>
				</div>
				{#if more.bill}
					<Field
						id="ex-intended"
						label={t('cash.intended')}
						bind:value={more.intended_payment_method}
						options={[{ value: '', label: t('cash.intended_unset') }, ...BILL_METHODS.map((m) => ({ value: m, label: t(`pay.method.${m}`) }))]}
						hint={t('cash.intended_hint')}
						error={errors.intended_payment_method}
					/>
				{:else if more.payment_method === 'employee'}
					<label class="check"><input type="checkbox" bind:checked={more.paid_in_cash} /><span>{t('cash.paid_in_cash')}</span></label>
				{:else if more.payment_method === 'cash' && (floats.length || more.paid_account)}
					<Field
						id="ex-float"
						label={t('tr.paid_from')}
						bind:value={more.paid_account}
						options={[{ value: '', label: t('tr.paid_from_cash') }, ...floats.map((f) => ({ value: f.code, label: `${f.code} · ${accountName(f)}` }))]}
						hint={t('tr.paid_from_hint')}
						error={errors.paid_account}
					/>
				{/if}
			{/if}
			{#if cashOver || expense?.cash_blocked}<p class="alert warn small" role="status">{t('cash.blocked')}</p>{/if}
			{#if !more.capitalize && !release}
				<label class="check"><input type="checkbox" bind:checked={more.period} disabled={frozen} /><span>{t('lg.exp.period')}</span></label>
				{#if more.period}
					<div class="grid c2">
						<Field id="ex-svc-start" disabled={frozen} label={t('lg.exp.service_start')} type="date" bind:value={more.service_start} error={errors.service_start} />
						<Field id="ex-svc-end" disabled={frozen} label={t('lg.exp.service_end')} type="date" bind:value={more.service_end} error={errors.service_end} />
					</div>
				{/if}
				<span class="hint">{t('lg.exp.period_hint')}</span>
			{/if}
			<div class="grid c2">
				<Picker id="ex-doc-kind" disabled={frozen} label={t('exp.doc_kind')} bind:value={more.doc} options={docKinds} />
				{#if more.doc !== 'invoice'}
					<Field id="ex-original" disabled={frozen} label={t('exp.original_document')} bind:value={x.original_document} optional dir="ltr" error={errors.original_document} />
				{/if}
			</div>
			{#if more.doc !== 'credit_note' && !release}
				<label class="check"><input type="checkbox" bind:checked={more.capitalize} disabled={frozen} /><span>{t('lg.exp.capitalize')}</span></label>
				{#if more.capitalize}
					{#if classes.length}
					<Field id="ex-class" label={t('fa.class')} bind:value={classId} disabled={frozen} options={[{value:'',label:t('fa.default')}, ...classes.map(c=>({value:c.id,label:c.name}))]} oninput={()=>queueMicrotask(()=>{const c=classes.find(c=>c.id===classId);if(c)more.useful_life_months=String(c.useful_life_months)})} error={errors.class_id}/>
					{/if}
					<Field id="ex-life" disabled={frozen} label={t('lg.exp.useful_life')} bind:value={more.useful_life_months} inputmode="numeric" dir="ltr" error={errors.useful_life_months} />
				{/if}
				<span class="hint">{t('lg.exp.capitalize_hint')}</span>
			{/if}
		</div>

		<details class="ct">
			<summary>{t('lg.exp.ct_section')}</summary>
			<div class="stack tight">
				{#if split}
					{#each lines as l, i (l.key)}
						<Field
							id="ex-l{i}-deduct"
							label="{t('bill.line_n', { n: i + 1 })} · {t('lg.exp.deductibility')}"
							bind:value={l.deductibility}
							options={deductOptions(l.category, l.account)}
							error={errors[`lines.${i}.deductibility`]}
						/>
					{/each}
					<span class="hint">{t('lg.exp.deductibility_hint')}</span>
				{:else}
					<Field id="ex-deduct" label={t('lg.exp.deductibility')} bind:value={more.deductibility} options={deductOptions(x.category, more.account)} hint={t('lg.exp.deductibility_hint')} />
				{/if}
				<div class="grid c2">
					<Field id="ex-private" label={t('lg.exp.private_percent')} bind:value={more.private_percent} inputmode="decimal" dir="ltr" hint={t('lg.exp.private_hint')} error={errors.private_percent} />
					<label class="check"><input type="checkbox" bind:checked={more.connected_person} /><span>{t('lg.exp.connected')}</span></label>
				</div>
				<span class="hint">{t('lg.exp.connected_hint')}</span>
			</div>
		</details>

		{#if !save}<div class="stack tight">
			<span class="label">{t('exp.attachment')}</span>
			<div class="row attach">
				{#if pending}
					{#if isImage(pending.type)}<img class="thumb" src={pending.dataUrl} alt="" />{:else}<Icon name="file" size={28} />{/if}
					<span class="small">{t('exp.pending_file', { name: pending.name })}</span>
				{:else if pending === undefined && existingUrl}
					{#if isImage(expense?.attachment_type)}<img class="thumb" src={existingUrl} alt="" />{:else}<Icon name="file" size={28} />{/if}
					<a class="small" href={existingUrl} download="expense-{expense?.id}" target="_blank" rel="noopener">{t('exp.open_file')}</a>
				{/if}
				{#if !readOnly}
					<label class="btn sm">
						<Icon name="plus" size={16} />{pending || existingUrl ? t('exp.replace') : t('exp.attach')}
						<input
							class="sr-only"
							type="file"
							accept={ACCEPT.join(',')}
							onchange={async (e) => {
								const picked = await takeFile(e.currentTarget);
								if (picked) pending = picked;
							}}
						/>
					</label>
					{#if pending || (pending === undefined && existingUrl)}
						<button type="button" class="btn sm ghost" onclick={() => (pending = expense?.has_attachment ? null : undefined)}>{t('exp.remove_file')}</button>
					{/if}
				{/if}
			</div>
			{#if fileError}<span class="err" role="alert">{fileError}</span>{:else}<span class="hint">{t('exp.file_hint')}</span>{/if}
		</div>{/if}

		<div class:ai={ai('notes')}><Field id="ex-notes" label={t('exp.notes')} type="textarea" rows={2} bind:value={x.notes} optional error={errors.notes} /></div>
	</fieldset>

	{#if !readOnly}<CustomFields {cid} record="purchase" bind:values={custom} {errors} fresh={!expense} idp="ex-cf" />{/if}

	<div class="row between">
		{#if ondelete && !readOnly}<button type="button" class="btn danger" onclick={ondelete}><Icon name="trash" size={18} />{t('common.delete')}</button>{:else}<span></span>{/if}
		<div class="row">
			<button type="button" class="btn" onclick={() => oncancel?.()}>{readOnly ? t('common.close') : t('common.cancel')}</button>
			{#if !readOnly}<button type="submit" class="btn primary" disabled={busy}>{busy ? t('common.loading') : save ? t('doc.save_expense') : t('common.save')}</button>{/if}
		</div>
	</div>
</form>

{#if expense?.id}<div class="linked-files"><LinkedFiles {cid} kind="expense" id={expense.id} /></div>{/if}
{#if expense?.id && !save}<AttachmentVersions {cid} id={expense.id} />{/if}

<style>
	.linked-files {
		margin-block-start: var(--s2);
	}
	fieldset {
		border: 0;
		padding: 0;
		margin: 0;
		min-width: 0;
	}
	.soft {
		background: var(--accent-soft);
		border-color: transparent;
	}
	.span2 {
		grid-column: 1 / -1;
	}
	.ai :global(input),
	.ai :global(select),
	.ai :global(textarea) {
		background: var(--accent-soft);
		border-color: var(--accent);
	}
	.thumb {
		width: 56px;
		height: 56px;
		object-fit: cover;
		border-radius: 8px;
		border: 1px solid var(--border);
	}
	.attach {
		gap: var(--s1) var(--s2);
	}
	label.btn {
		cursor: pointer;
	}
	.line {
		padding: var(--s2);
	}
	.line .btn {
		white-space: normal;
	}
	.span-all {
		grid-column: 1 / -1;
	}
	.split {
		align-self: flex-start;
	}
	.ct summary {
		cursor: pointer;
		font-weight: 500;
		padding-block: 6px;
	}
	.ct[open] summary {
		margin-block-end: var(--s1);
	}
</style>
