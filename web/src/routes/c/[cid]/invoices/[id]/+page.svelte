<script lang="ts">
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { goto } from '$app/navigation';
	import { ApiError, del, downloadBlob, get, getBlob, logoUrl, post, put, seen } from '#lib/api.ts';
	import { changedMeanwhile } from '#lib/changed.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { returnedRefunds } from '#lib/sales.ts';
	import { accountName } from '#lib/ledger.ts';
	import { askDuplicate } from '#lib/duplicate.ts';
	import { problemLabel } from '#lib/problems.ts';
	import { app, canWrite, errorText, isAdmin, level, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { dateIsRight } from '#lib/datecheck.ts';
	import { date, dateTime, money, today } from '#lib/format.ts';
	import { redatedRate, redatedSupply } from '#lib/dates.ts';
	import { isDecimal, safeUrl } from '#lib/validators.ts';
	import { decimalInput } from '#lib/calc.ts';
	import {
		ITEM_TYPES,
		PAYMENT_MEANS,
		type EinvoiceRecord,
		type EinvoiceTrack,
		type Invoice,
		type InvoiceSummary,
		type Line,
		type OnlineRefund,
		type Payment
	} from '#lib/types.ts';
	import InvoiceDocument from '#lib/components/InvoiceDocument.svelte';
	import StatusBadges from '#lib/components/StatusBadges.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import Field from '#lib/components/Field.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import SendShare from '#lib/components/SendShare.svelte';
	import { overCredit } from '#lib/overcredit.ts';
	import History from '#lib/components/History.svelte';
	import LinkedFiles from '#lib/components/LinkedFiles.svelte';
	import BadDebtCard from '#lib/components/BadDebtCard.svelte';
	import OpeningVat from '#lib/components/OpeningVat.svelte';
	import OpeningDelete from '#lib/components/OpeningDelete.svelte';
	import RetentionCard from '#lib/components/RetentionCard.svelte';
	import ExportEvidenceCard from '#lib/components/ExportEvidenceCard.svelte';
	import CustomValues from '#lib/components/CustomValues.svelte';
	import Picker from '#lib/components/Picker.svelte';
	import FxRate from '#lib/components/FxRate.svelte';
	import PluginActions from '#lib/components/PluginActions.svelte';
	import InvoiceDirectDebit from '#lib/components/InvoiceDirectDebit.svelte';
	import { askedFrom, dueOn } from '#lib/directdebits.ts';
	import type { Provider } from '#lib/plugins.ts';

	const cid = $derived(page.params.cid!);
	const id = $derived(page.params.id!);
	const base = $derived(`/api/companies/${cid}/invoices/${id}`);

	let inv = $state<Invoice | null>(null);
	let error = $state('');
	let busy = $state<string | null>(null);
	let problems = $state<[string, string][]>([]);
	let logo = $state<string | null>(null);
	let payOpen = $state(false);
	let pay = $state({ date: today(), amount: '', method: '30', reference: '', account: '', rate: '' });
	// Where a payment can be recorded into (docs/BANK.md "Recorded receipts"): bank accounts, cash, undeposited funds.
	let deposits = $state<{ code: string; name: string }[]>([]);
	let payError = $state('');

	$effect(() => {
		const path = base;
		const company = cid;
		untrack(async () => {
			inv = null;
			error = '';
			problems = [];
			try {
				inv = await get<Invoice>(path);
				refunds = inv.online_refunds ?? [];
				loadRecord();
			} catch (e) {
				error = errorText(e);
			}
			if (app.me?.companies.find((c) => c.id === company)?.has_logo) logo = await logoUrl(company);
		});
	});

	/** The invoice again, after a direct debit moved its payments or reminders. */
	async function reloadInvoice() {
		try {
			inv = await get<Invoice>(base);
		} catch (e) {
			toastError(e);
		}
	}

	/** Shows the invoice an action answered with. Most answer with the invoice alone: what its retention may still release
	 * comes with the detail, read again then (the retention card's actions depend on it). */
	async function setInv(res: Invoice) {
		inv = res.retention_totals && res.retention_totals.releasable === undefined ? await get<Invoice>(base).catch(() => res) : res;
	}

	/** Run an action that returns the updated invoice; `label` drives the busy state. */
	async function act(label: string, fn: () => Promise<Invoice | void>, okText?: string) {
		busy = label;
		try {
			const res = await fn();
			if (res) await setInv(res);
			if (okText) toast(okText);
			return true;
		} catch (e) {
			toastError(e);
			return false;
		} finally {
			busy = null;
		}
	}

	async function issue(confirm = true) {
		if (!inv) return;
		const { id: draft, updated_at } = inv;
		const path = base;
		const ok = !confirm || (await ask({ title: t('view.issue_title'), body: inv.issue_date > today() ? t('view.issue_ahead', { date: date(inv.issue_date) }) : t('view.issue_body'), confirm: t('view.issue') }));
		if (!ok || inv?.id !== draft || base !== path) return;
		busy = 'issue';
		problems = [];
		try {
			// Past the customer's credit limit or hold an owner or admin may go ahead with a reason (docs/STATEMENTS.md).
			const prompt = { title: t('rcv.override_title'), reason: t('rcv.override_reason'), confirm: t('view.issue') };
			const issued = await overCredit((reason) => post<Invoice>(`${path}/issue`, { updated_at, credit_override_reason: reason }), isAdmin(), prompt);
			if (!issued) return;
			await setInv(issued);
			// Still a draft: the company's rules sent it for approval; its number comes when it is approved.
			toast(issued.status === 'draft' ? t('wf.submitted_toast') : t('view.issued_toast', { number: issued.number ?? '' }));
			if (issued.credit_check?.outcome === 'warned') toast(t('rcv.warned_toast'), 'err');
		} catch (e) {
			if (e instanceof ApiError && e.error === 'invoice_changed' && (await changedMeanwhile(e, reloadInvoice))) return;
			// Supplied in a VAT return already filed: its VAT goes into the open one, once the user agrees, and it is issued.
			if (e instanceof ApiError && e.error === 'supply_filed') {
				const day = date(inv?.supply_date ?? '');
				if (!(await ask({ title: t('view.late_title'), body: t('view.late_body', { date: day }), confirm: t('view.late_confirm') }))) return;
				if (await act('issue', () => post<Invoice>(`${path}/late-supply`, { updated_at }))) await issue(false);
				return;
			}
			if (e instanceof ApiError && e.status === 422) problems = Object.entries(e.fields);
			if (!problems.length) toastError(e);
		} finally {
			busy = null;
		}
	}

	// An e-invoice is dated the day it is issued (docs/E-INVOICING.md "Issue date"): the server refuses another date
	// (`issue_date: must_be_today`). Fixed here: today, with the draft's date as the date of supply (its VAT period
	// stays; a continuous supply's is its invoice's day: `redatedSupply`), or the draft's date kept with the reason (a tax invoice issued on paper during an outage).
	const mustBeToday = $derived(problems.some(([f, c]) => f === 'issue_date' && c === 'must_be_today'));
	let keepReason = $state('');
	let keepOpen = $state(false);
	async function redate(keep: boolean) {
		if (!inv) return;
		const body = keep
			? { ...inv, issue_date_reason: keepReason.trim(), updated_at: inv.updated_at }
			: {
					...inv,
					issue_date: today(),
					supply_date: redatedSupply(inv, today()),
					exchange_rate: redatedRate(inv, today()),
					due_date: undefined, // the payment terms again, from today
					updated_at: inv.updated_at
				};
		busy = 'redate';
		try {
			await setInv(await put<Invoice>(base, body));
			problems = [];
			keepOpen = false;
		} catch (e) {
			toastError(e);
			return;
		} finally {
			busy = null;
		}
		await issue(false);
	}

	async function remove() {
		const version = seen(inv);
		const ok = await ask({ title: t('view.delete_title'), body: t('view.delete_body'), confirm: t('trash.move'), danger: true });
		if (!ok) return;
		if (await act('delete', () => del(`${base}${version}`), t('view.deleted'))) await goto(`/c/${cid}/invoices`);
	}

	/** Starts a credit or debit note draft from this invoice and opens it for editing. */
	async function note(kind: 'credit' | 'debit') {
		busy = kind;
		try {
			const cn = await post<Invoice>(`${base}/${kind}-note`);
			await goto(`/c/${cid}/invoices/${cn.id}/edit`);
		} catch (e) {
			toastError(e);
		} finally {
			busy = null;
		}
	}

	async function pdf() {
		await act('pdf', async () => {
			downloadBlob(await getBlob(`${base}/pdf`), `${inv?.number ?? 'draft'}.pdf`);
		});
	}

	async function xml(record?: string) {
		await act('xml', async () => {
			const path = record ? `${base}/xml?record=${record}` : `${base}/xml`;
			const name = inv?.number ?? 'invoice';
			downloadBlob(await getBlob(path), record ? `${name}-${record}.xml` : `${name}.xml`);
		});
	}

	// A credit note's refunds to the original online payment, through the provider that took it ------------
	let refunds = $state<OnlineRefund[]>([]);
	let receipts = $state<{ p: Payment; left: number }[]>([]);
	/** '' = paid back another way (recorded by hand); else the online payment to refund. */
	let refundTo = $state('');
	let refundId = '';
	const cents = (n: number) => Math.round(n * 100) / 100;
	// Refunds waiting for their provider hold part of the credit.
	const creditLeft = $derived(cents(Number(inv?.totals.due ?? 0) - refunds.filter((r) => r.status === 'pending').reduce((a, r) => a + Number(r.amount), 0)));
	/** Online payments to refund to; `cap` limits what each shows as refundable (an overpayment refund). */
	const receiptOpts = (cap = Infinity) =>
		receipts.map(({ p, left }) => ({
			value: p.id,
			label: t('rf.payment', { amount: money(p.amount, inv?.currency), reference: p.reference ?? '' }),
			hint: t('rf.payment_hint', { left: money(String(Math.min(left, cap)), inv?.currency) }),
			badge: date(p.date)
		}));
	const refundOpts = $derived([{ value: '', label: t('rf.other'), hint: t('rf.other_hint') }, ...receiptOpts()]);

	/** An invoice's online payments, with what each can still refund. */
	function receiptsOf(o: Invoice) {
		const taken = (p: Payment) => (o.online_refunds ?? []).filter((r) => r.payment_id === p.id && r.status !== 'failed').reduce((a, r) => a + Number(r.amount), 0);
		return o.payments.filter((p) => p.online && p.provider && p.reference && !p.applied_with).map((p) => ({ p, left: cents(Number(p.amount) - taken(p)) })).filter((r) => r.left > 0);
	}

	/** The online payments of the invoice a credit note corrects. */
	async function loadReceipts(original: string) {
		return receiptsOf(await get<Invoice>(`/api/companies/${cid}/invoices/${original}`));
	}

	// Paid beyond an invoice's total (a payment link paid after a manual payment): refunded to the original
	// payment without a credit note. Refunds of it waiting for their provider hold part of it.
	let overOpen = $state(false);
	const overLeft = $derived(cents(Number(inv?.overpaid ?? 0) - refunds.filter((r) => !r.credit_note_id && r.status === 'pending').reduce((a, r) => a + Number(r.amount), 0)));

	function openOver() {
		if (!inv) return;
		receipts = receiptsOf(inv);
		refundTo = receipts[0]?.p.id ?? '';
		pickRefund(refundTo);
		payError = '';
		refundId = crypto.randomUUID();
		overOpen = true;
	}

	function submitOver(e: SubmitEvent) {
		e.preventDefault();
		if (!isDecimal(pay.amount, 2) || Number(pay.amount) <= 0) return (payError = 'invalid_decimal');
		refundOnline();
	}

	// Released retention falls due on a later day: a payment of it is dated then.
	const payDay = $derived(inv && inv.kind === 'invoice' ? askedFrom(inv, today()) : undefined);
	async function openPay() {
		const day = payDay ?? today();
		pay = { date: day, amount: credit ? creditLeft.toFixed(2) : inv ? dueOn(inv, day) : '', method: inv?.payment_means ?? '30', reference: '', account: '', rate: '' };
		deposits = await get<{ code: string; name: string }[]>(`/api/companies/${cid}/invoices/deposit-accounts`).catch(() => []);
		payError = '';
		refundTo = '';
		refundId = crypto.randomUUID(); // one request: sending it twice never refunds twice
		const original = credit ? inv?.credit_note?.original_invoice_id : undefined;
		receipts = original ? await loadReceipts(original).catch(() => []) : [];
		payOpen = true;
	}

	function pickRefund(to: string) {
		const cap = credit ? creditLeft : overLeft;
		const r = receipts.find((x) => x.p.id === to);
		pay.amount = (r ? Math.min(r.left, cap) : cap).toFixed(2);
	}

	async function refundOnline() {
		busy = 'pay';
		try {
			const res = await post<Invoice>(`${base}/refunds`, { payment_id: refundTo, amount: pay.amount, refund_id: refundId });
			[inv, refunds, payOpen, overOpen] = [res, res.online_refunds ?? [], false, false];
			const status = refunds.find((r) => r.id === refundId)?.status;
			if (status === 'failed') toast(t('rf.failed'), 'err');
			else toast(t(status === 'refunded' ? 'cr.refunded' : 'rf.sent'));
		} catch (e) {
			if (e instanceof ApiError && e.fields.amount) payError = e.fields.amount;
			else toastError(e);
		} finally {
			busy = null;
		}
	}

	// A refund the provider left pending for over a day (it cannot tell whether it happened): an owner or
	// admin checks the provider's dashboard and closes it here, either way with a note.
	const stuck = (r: OnlineRefund) => r.status === 'pending' && Date.now() - new Date(r.created_at).getTime() > 86_400_000;
	let closing = $state<OnlineRefund | null>(null);
	let closeOpen = $state(false);
	let close = $state({ outcome: 'refunded', reference: '', date: today(), note: '' });
	let closeErrors = $state<Record<string, string>>({});
	const outcomeOpts = $derived([
		{ value: 'refunded', label: t('rf.done'), hint: t('rf.done_hint') },
		{ value: 'not_refunded', label: t('rf.not_done'), hint: t('rf.not_done_hint') }
	]);

	function openClose(r: OnlineRefund) {
		[closing, close, closeErrors, closeOpen] = [r, { outcome: 'refunded', reference: r.reference ?? '', date: today(), note: '' }, {}, true];
	}

	// Confirmed, then sent back by the customer's bank: the money is in the provider's balance and the customer was not
	// paid. Only a person knows whether they were paid since, so an owner or admin reverses the recorded refund.
	const returned = $derived(returnedRefunds(refunds));
	async function reverseRefund(r: OnlineRefund) {
		if (!(await ask({ title: t('rf.reverse_title'), body: t('rf.reverse_body', { amount: money(r.amount, inv?.currency) }), confirm: t('rf.reverse') }))) return;
		busy = 'reverse';
		try {
			const res = await post<Invoice>(`${base}/refunds/${r.id}/reverse`);
			[inv, refunds] = [res, res.online_refunds ?? []];
			toast(t('rf.reversed'));
		} catch (e) {
			toastError(e);
		} finally {
			busy = null;
		}
	}

	async function closeRefund(e: SubmitEvent) {
		e.preventDefault();
		if (!closing) return;
		if (!close.note.trim()) return (closeErrors = { note: 'required' });
		if (!(await dateIsRight(close.date))) return;
		busy = 'close';
		try {
			const res = await post<Invoice>(`${base}/refunds/${closing.id}/resolve`, close);
			[inv, refunds, closeOpen] = [res, res.online_refunds ?? [], false];
			toast(t('rf.closed'));
		} catch (e) {
			if (e instanceof ApiError && Object.keys(e.fields).length) closeErrors = e.fields;
			else toastError(e);
		} finally {
			busy = null;
		}
	}

	async function addPayment(e: SubmitEvent) {
		e.preventDefault();
		if (!isDecimal(pay.amount, 2) || Number(pay.amount) <= 0) return (payError = 'invalid_decimal');
		if (!(await dateIsRight(pay.date))) return;
		if (credit && refundTo) return refundOnline();
		const body = {
			...pay,
			reference: pay.reference.trim() || undefined,
			account: pay.account || undefined,
			rate: inv?.currency !== 'AED' && pay.rate ? decimalInput(pay.rate).trim() : undefined
		};
		payError = '';
		busy = 'pay';
		try {
			const saved = await askDuplicate((allow_duplicate) => post<Invoice>(`${base}/payments`, { ...body, allow_duplicate }), t('pay.duplicate'));
			if (!saved) return;
			await setInv(saved);
			payOpen = false;
			toast(t(credit ? 'cr.refunded' : 'pay.recorded'));
		} catch (e) {
			if (!(e instanceof ApiError && e.fields.amount)) return toastError(e);
			payError = e.fields.amount;
			// Someone else recorded a payment meanwhile: the page and the hint show what is still due.
			if (payError === 'amount_exceeds_due') await get<Invoice>(base).then(setInv, () => {});
		} finally {
			busy = null;
		}
	}

	// Credit notes: apply the credit left to an open invoice of the same customer and currency ---------
	const credit = $derived(inv?.kind === 'credit_note');
	let applyOpen = $state(false);
	let openInvoices = $state<InvoiceSummary[]>([]);
	let apply = $state({ invoice_id: '', amount: '', date: today() });
	let applyError = $state('');

	async function openApply() {
		const cn = inv;
		if (!cn) return;
		try {
			const all = await get<InvoiceSummary[]>(`/api/companies/${cid}/invoices?kind=invoice`);
			openInvoices = all.filter(
				(i) => i.status === 'issued' && i.customer_id === cn.customer_id && i.currency === cn.currency && (i.principal_id || null) === (cn.principal_id || null) && Number(i.due) > 0
			);
		} catch (e) {
			return toastError(e);
		}
		const first = openInvoices[0];
		apply = { invoice_id: first?.id ?? '', amount: first ? Math.min(Number(first.due), Number(cn.totals.due)).toFixed(2) : '', date: today() };
		applyError = '';
		applyOpen = true;
	}

	async function applyCredit(e: SubmitEvent) {
		e.preventDefault();
		if (!isDecimal(apply.amount, 2) || Number(apply.amount) <= 0) return (applyError = 'invalid_decimal');
		if (!(await dateIsRight(apply.date))) return;
		const ok = await act('apply', () => post<Invoice>(`${base}/apply-credit`, apply), t('cr.applied'));
		if (ok) applyOpen = false;
	}

	/** The receipt voucher of a payment (a refund's payment voucher), numbered the first time (docs/SALES.md "Vouchers"). */
	async function voucher(p: Payment) {
		try {
			const blob = await getBlob(`${base}/payments/${p.id}/voucher`);
			downloadBlob(blob, `${p.voucher ?? (credit ? 'payment-voucher' : 'receipt-voucher')}.pdf`);
			if (!p.voucher) inv = await get<Invoice>(base);
		} catch (e) {
			toastError(e);
		}
	}

	async function removePayment(pid: string) {
		const ok = await ask({ title: t('pay.remove'), confirm: t('common.delete'), danger: true });
		if (ok) await act('pay', () => del<Invoice>(`${base}/payments/${pid}`), t('pay.removed'));
	}

	// Online payment link ----------------------------------------------------------------------
	let payLinkSetup = $state(false);
	// Payment-provider plugins for the invoice's currency; '' is the built-in Stripe.
	let providers = $state<Provider[]>([]);
	let provider = $state('');
	const currency = $derived(inv?.currency);

	$effect(() => {
		const path = `/api/companies/${cid}/plugins/providers?kind=payment`;
		const cur = currency;
		if (!cur || !canWrite()) return;
		untrack(() =>
			get<Provider[]>(path).then(
				(list) => (providers = list.filter((p) => p.currencies.includes(cur))),
				() => (providers = [])
			)
		);
	});
	const providerOpts = $derived([
		{ value: '', label: t('payprov.stripe'), hint: t('plg.pay_builtin') },
		...providers.map((p) => ({ value: p.install, label: p.name, hint: t('plg.pay_currencies', { currencies: p.currencies.join(', ') }) }))
	]);

	async function createLink() {
		payLinkSetup = false;
		busy = 'link';
		try {
			await setInv(await post<Invoice>(`${base}/payment-link`, provider ? { provider } : {}));
			toast(t('olp.created'));
		} catch (e) {
			if (e instanceof ApiError && e.error === 'payments_not_configured') payLinkSetup = true;
			else toastError(e);
		} finally {
			busy = null;
		}
	}

	async function deactivateLink() {
		const ok = await ask({ title: t('olp.deactivate_title'), body: t('olp.deactivate_body'), confirm: t('olp.deactivate'), danger: true });
		if (ok) await act('link', () => del<Invoice>(`${base}/payment-link`), t('olp.deactivated'));
	}

	async function shareLink(url: string) {
		try {
			await navigator.share({ title: inv?.number ?? '', text: t('olp.share_text', { number: inv?.number ?? '' }), url });
		} catch {
			/* cancelled */
		}
	}

	async function copyLink(url: string) {
		await navigator.clipboard.writeText(url);
		toast(t('common.copied'));
	}

	const canShare = typeof navigator !== 'undefined' && 'share' in navigator;

	// E-invoice: its record, corrections, credit and re-issue (docs/E-INVOICING.md "Transmission") ------------------
	let record = $state<EinvoiceRecord[]>([]);
	function loadRecord() {
		const doc = inv;
		record = [];
		if (doc?.status === 'issued' && !doc.b2c)
			get<EinvoiceRecord[]>(`${base}/einvoice`).then(
				(r) => (record = r),
				() => {}
			);
	}

	/** The provider has not finished with it: a status check is worth asking for. */
	const checkable = $derived(
		!!inv?.einvoice.asp_ref?.trim() &&
			inv.einvoice.env !== 'sandbox' &&
			(inv.einvoice.status === 'submitted' ||
				inv.einvoice.exchange?.status === 'pending' ||
				inv.einvoice.reporting?.status === 'pending' ||
				// A-Cube reports to the FTA apart from the buyer's acceptance.
				(inv.einvoice.provider === 'acube' && inv.einvoice.status === 'accepted' && !inv.einvoice.reporting))
	);
	const has = (tr: EinvoiceTrack | undefined, states: string[]) => !!tr && states.includes(tr.status);
	/** Refused before the buyer or the FTA had it, and the provider done with it (a failed transmission whose other
	 * track is still pending is not): corrected under its number, or sent again (the server checks the same). */
	const correctable = $derived(
		!!inv &&
			!inv.b2c &&
			!inv.imported_cutover &&
			['rejected', 'failed'].includes(inv.einvoice.status) &&
			!(inv.einvoice.status === 'failed' && (has(inv.einvoice.exchange, ['pending']) || has(inv.einvoice.reporting, ['pending']))) &&
			!inv.einvoice.accepted_at &&
			!has(inv.einvoice.exchange, ['delivered', 'accepted']) &&
			!has(inv.einvoice.reporting, ['reported'])
	);
	/** The buyer has it: corrected by a credit note, and re-issued. So is an excluded one issued without what sending it
	 * voluntarily needs (`409 reissue_required`). */
	const reissuable = $derived(
		!!inv &&
			inv.kind === 'invoice' &&
			inv.status === 'issued' &&
			!inv.reissued_as &&
			!inv.reissue_blocked &&
			(inv.einvoice.env ?? 'live') === 'live' &&
			(inv.einvoice.status === 'accepted' ||
				!!inv.einvoice.accepted_at ||
				has(inv.einvoice.reporting, ['reported']) ||
				(!inv.einvoice_voluntary && ['non_taxable_individual', 'board_duties'].includes(inv.einvoice_excluded ?? '')))
	);
	/** Sent 48 hours ago or more, and the FTA's receipt of its tax data still not confirmed. */
	const unconfirmed = $derived(
		!!inv?.einvoice.sent_at &&
			inv.einvoice.env === 'live' &&
			!has(inv.einvoice.reporting, ['reported', 'not_required']) &&
			Date.now() - new Date(inv.einvoice.sent_at).getTime() > 48 * 3_600_000
	);
	const trackTone: Record<string, string> = { delivered: 'ok', accepted: 'ok', reported: 'ok', pending: 'info', rejected: 'danger', failed: 'danger' };
	/** Sent through a sandbox or a test service: not a transmission. */
	const notLive = $derived(!!inv && (inv.einvoice.env ?? 'live') !== 'live' && !['not_sent', 'queued'].includes(inv.einvoice.status));

	async function einvoiceAct(label: string, fn: () => Promise<Invoice>, okText?: string) {
		if (await act(label, fn, okText)) loadRecord();
		else await reload();
	}
	/** Live transmission to the ASP reaches the buyer and the FTA and cannot be undone: asked first. */
	async function submitEinvoice() {
		if (!(await ask({ title: t('mnd.submit_q'), body: t('mnd.submit_body'), confirm: t('view.submit') }))) return;
		await einvoiceAct('submit', () => post<Invoice>(`${base}/submit`), t('view.submitted_toast'));
	}
	/** An excluded transaction sent by choice follows the e-invoicing rules from then on (MD 243/2025 Art. 4(3)): asked. */
	async function sendVoluntarily() {
		if (!(await ask({ title: t('mnd.voluntary_q'), body: t('mnd.voluntary_body'), confirm: t('mnd.send_voluntarily') }))) return;
		await einvoiceAct('submit', () => post<Invoice>(`${base}/submit?voluntary=true`), t('view.submitted_toast'));
	}
	/** After a hand-over that failed the document changed all the same (queued, with the attempt): show it. */
	async function reload() {
		try {
			inv = await get<Invoice>(base);
			loadRecord();
		} catch {
			/* the toast said why */
		}
	}

	let correctOpen = $state(false);
	let fix = $state<{ lines: Line[]; purchase_order: string; buyer_reference: string }>({ lines: [], purchase_order: '', buyer_reference: '' });
	let fixErrors = $state<Record<string, string>>({});
	function openCorrect() {
		if (!inv) return;
		fix = { lines: $state.snapshot(inv.lines), purchase_order: inv.purchase_order ?? '', buyer_reference: inv.buyer_reference ?? '' };
		fixErrors = {};
		correctOpen = true;
	}
	async function submitCorrect(e: SubmitEvent) {
		e.preventDefault();
		busy = 'correct';
		try {
			// As the editor sends them: an emptied field is absent, and a service has no HS code.
			const opt = (v?: string | null) => v?.trim() || undefined;
			const lines = fix.lines.map((l) => ({
				...l,
				name: opt(l.name),
				gtin: opt(l.gtin),
				hs_code: l.item_type === 'S' ? undefined : opt(l.hs_code),
				service_code: l.item_type === 'G' ? undefined : opt(l.service_code)
			}));
			const body = { lines, purchase_order: fix.purchase_order.trim(), buyer_reference: fix.buyer_reference.trim() };
			await setInv(await post<Invoice>(`${base}/einvoice/correct`, body));
			correctOpen = false;
			loadRecord();
			toast(t('einv.corrected_toast'));
		} catch (err) {
			if (err instanceof ApiError && Object.keys(err.fields).length) fixErrors = err.fields;
			else toastError(err);
		} finally {
			busy = null;
		}
	}

	async function reissue() {
		const ok = await ask({ title: t('einv.reissue'), body: t('einv.reissue_body'), confirm: t('einv.reissue') });
		if (!ok) return;
		busy = 'reissue';
		try {
			const out = await post<{ credit_note: Invoice; draft: Invoice }>(`${base}/reissue`, {});
			toast(t('einv.reissued_toast', { number: out.credit_note.number ?? '' }));
			await goto(`/c/${cid}/invoices/${out.draft.id}/edit`);
		} catch (err) {
			toastError(err);
		} finally {
			busy = null;
		}
	}

	const einvClass: Record<string, string> = { not_sent: '', queued: 'warn', submitted: 'info', accepted: 'ok', rejected: 'danger', failed: 'danger' };
	// A "submitted" without a provider reference never reached the provider (older versions): send it again. A
	// sandbox or test transmission is none: it goes again once a live provider is set up. A refused one goes again
	// only as it could be corrected (`correctable`).
	// An excluded transaction (MD 243/2025 Art. 4) is sent only when chosen (`sendVoluntarily`).
	const excluded = $derived(!!inv?.einvoice_excluded && !inv.einvoice_voluntary);
	const canSubmit = $derived(
		!!inv &&
			inv.status === 'issued' &&
			!inv.imported_cutover &&
			!inv.b2c &&
			!inv.raised_by_buyer && // our customer raised it and transmits it
			!excluded &&
			(['not_sent', 'queued'].includes(inv.einvoice.status) ||
				correctable ||
				(inv.einvoice.status === 'submitted' && !inv.einvoice.asp_ref?.trim()) ||
				(inv.einvoice.env ?? 'live') !== 'live')
	);
	const selfBilled = $derived(inv?.kind === 'self_billed');
	// A predefined endpoint: nobody receives the e-invoice over Peppol (MoF guidelines §10.2.2, §10.4); the buyer
	// gets the PDF tax invoice instead (Send, below).
	const reportedOnly = $derived(
		({ '0235:9900000097': t('pe.notice_97'), '0235:9900000098': t('pe.notice_98'), '0235:9900000099': t('pe.notice_99') } as Record<string, string>)[
			inv?.buyer_endpoint ?? ''
		]
	);
	const sbCredit = $derived(selfBilled && !!inv?.credit_note);
	const title = $derived(
		inv?.number ?? (inv?.kind === 'credit_note' ? t('ed.new_credit') : sbCredit ? t('sb.credit_title') : selfBilled ? t('sb.title') : t('inv.draft_number'))
	);
</script>

<svelte:head><title>{title} · {t('app.name')}</title></svelte:head>

<div class="page">
	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !inv || !app.company}
		<div class="stack"><div class="skeleton" style="height: 40px; width: 40%"></div><div class="skeleton" style="height: 480px"></div></div>
	{:else}
		<div class="page-head no-print">
			<div class="stack tight">
				<a href="/c/{cid}/invoices{inv.kind === 'invoice' ? '' : `?kind=${inv.kind}`}" class="small"><span class="back-arrow">←</span> {t('inv.title')}</a>
				<div class="row">
					<h1 class="mono" dir="ltr">{title}</h1>
					<StatusBadges status={inv.status} payment={inv.payment_status} einvoice={inv.einvoice.status} kind={inv.kind} debitNote={!!inv.debit_note} creditNote={sbCredit} deemed={inv.deemed} />
					{#if inv.b2c}<span class="badge info">{t('b2c.badge')}</span>{/if}
					{#if inv.deposit}<span class="badge accent">{t('dep.badge')}</span>{/if}
					{#if inv.deemed || inv.transaction_flags?.[1] === '1'}<span class="badge accent">{t('dm.badge')}</span>{/if}
					{#if inv.imported_cutover}<span class="badge info" title={date(inv.imported_cutover)}>{t('mig.imported_badge')}</span>{/if}
					{#if inv.raised_by_buyer}<span class="badge accent">{t('ei.raised_badge')}</span>{/if}
				</div>
				<p class="muted small">{inv.customer?.name ?? ''} · {money(inv.totals.tax_inclusive, inv.currency)}{#if inv.principal}{' · '}{t('ag.principal')}: {inv.principal.name}{/if}{#if inv.sales_order_id}{' · '}<a href="/c/{cid}/orders/{inv.sales_order_id}">{t('so.view_order')}</a>{/if}</p>
			</div>
			<div class="row actions">
				{#if inv.status === 'draft' && canWrite()}
					<button class="btn danger" onclick={remove} disabled={!!busy}><Icon name="trash" size={18} />{t('common.delete')}</button>
					<a class="btn" href="/c/{cid}/invoices/{inv.id}/edit"><Icon name="edit" size={18} />{t('common.edit')}</a>
					<button class="btn primary" onclick={() => issue()} disabled={!!busy}><Icon name="check" size={18} />{busy === 'issue' ? t('common.loading') : t('view.issue')}</button>
				{:else if inv.status === 'issued'}
					<button class="btn" onclick={() => print()}><Icon name="printer" size={18} />{t('view.print')}</button>
					<button class="btn" onclick={pdf} disabled={!!busy}><Icon name="download" size={18} />{t('view.pdf')}</button>
					{#if !inv.b2c && !excluded}<button class="btn" onclick={() => xml()} disabled={!!busy}><Icon name="download" size={18} />{t('view.xml')}</button>{/if}
					{#if canWrite()}
						{#if inv.kind === 'invoice'}
							<button class="btn" onclick={() => note('credit')} disabled={!!busy}><Icon name="receipt" size={18} />{t('view.credit_note')}</button>
							<button class="btn" onclick={() => note('debit')} disabled={!!busy}><Icon name="plus" size={18} />{t('dn.create')}</button>
							<a class="btn" href="/c/{cid}/justify?invoice={inv.id}"><Icon name="file" size={18} />{t('crm.justify')}</a>
							{#if inv.payment_status !== 'paid' || payDay}
								<button class="btn" onclick={openPay} disabled={!!busy}>{t('view.record_payment')}</button>
							{/if}
						{/if}
						{#if selfBilled && !sbCredit && level('purchases') === 'full'}
							<!-- Executive Regulation Art. 60(4): corrected by a self-billed credit note, booked against its purchase. -->
							<button class="btn" onclick={() => note('credit')} disabled={!!busy}><Icon name="receipt" size={18} />{t('sb.credit_note')}</button>
						{/if}
						{#if canSubmit}
							<button class="btn primary" onclick={submitEinvoice} disabled={!!busy}>
								<Icon name="send" size={18} />{busy === 'submit' ? t('common.loading') : t('view.submit')}
							</button>
						{/if}
					{/if}
				{/if}
				{#if inv.status === 'draft'}
					<button class="btn ghost" onclick={() => print()}><Icon name="printer" size={18} />{t('view.print')}</button>
					<button class="btn ghost" onclick={pdf} disabled={!!busy}><Icon name="download" size={18} />{t('view.pdf')}</button>
				{/if}
				<PluginActions {cid} context="invoice" recordId={inv.id} />
			</div>
		</div>

		{#if mustBeToday}
			<section class="card stack tight no-print today" role="alert" style="margin-bottom: 16px">
				<h2>{t('ei.today_title')}</h2>
				<p class="small muted">{t('ei.today_body', { date: date(inv.issue_date) })}</p>
				<div class="row wrap">
					<button class="btn primary" onclick={() => redate(false)} disabled={!!busy}><Icon name="check" size={18} />{inv.issue_date < today() ? t('ei.today_fix', { date: date(inv.issue_date) }) : t('ei.today_plain')}</button>
					<button class="btn" onclick={() => (keepOpen = !keepOpen)} aria-expanded={keepOpen}>{t('ei.today_keep')}</button>
				</div>
				{#if keepOpen}
					<div class="row wrap end">
						<div class="grow"><Field id="keep-reason" label={t('ei.reason_label')} bind:value={keepReason} maxlength={500} placeholder={t('ei.reason_ph')} /></div>
						<button class="btn" onclick={() => redate(true)} disabled={!!busy || !keepReason.trim()}>{t('view.issue')}</button>
					</div>
				{/if}
			</section>
		{/if}
		{#if problems.filter(([f, c]) => !(f === 'issue_date' && c === 'must_be_today')).length}
			<div class="alert danger stack tight no-print" role="alert" style="margin-bottom: 16px">
				<strong>{t('view.problems')}</strong>
				<ul>
					{#each problems.filter(([f, c]) => !(f === 'issue_date' && c === 'must_be_today')) as [field, code] (field)}<li><strong>{problemLabel(field)}</strong> — {tc('v', code)}</li>{/each}
				</ul>
			</div>
		{/if}
		{#if inv.sanctions_hold}
			<p class="alert danger no-print" role="status" style="margin-bottom: 16px">{t('scr.invoice_hold')}</p>
		{/if}
		{#if inv.raised_by_buyer}
			<p class="alert info no-print" style="margin-bottom: 16px">{t('ei.raised_note')}</p>
		{/if}
		{#if inv.rate_unchecked && inv.status === 'draft'}
			<p class="alert warn no-print" role="status" style="margin-bottom: 16px">{t(inv.exchange_rate ? 'inv.rate_unchecked' : 'inv.rate_missing', { currency: inv.currency })}</p>
		{/if}
		{#if inv.supply_dropped && !inv.supply_date && inv.status === 'draft'}
			<p class="alert warn no-print" role="status" style="margin-bottom: 16px">{t(inv.replaces ? 'einv.supply_dropped' : 'view.late_note', { date: date(inv.supply_dropped) })}</p>
		{/if}
		{#if inv.retention_outside_registration}
			<p class="alert warn no-print" role="status" style="margin-bottom: 16px">{t('ret.outside_registration')}</p>
		{/if}
		{#if inv.vat_outside_registration}
			<p class="alert warn no-print" role="status" style="margin-bottom: 16px">{t(inv.kind === 'credit_note' ? 'inv.vat_outside_note' : 'inv.vat_outside')}</p>
		{/if}

		{#if inv.approval && inv.status === 'draft'}
			<p class="alert {inv.approval.status === 'rejected' ? 'danger' : 'warn'} no-print" role="status" style="margin-bottom: 16px">
				{#if inv.approval.status === 'rejected'}
					{t('wf.approval.rejected', { name: inv.approval.decision?.by_name ?? '', comment: inv.approval.decision?.comment ?? '' })}
				{:else if inv.approval.status === 'pending'}
					{t('wf.approval.pending', { date: date(inv.approval.created_at) })}
				{/if}
			</p>
		{/if}
		{#if inv.b2c && inv.status === 'draft'}
			<p class="alert info no-print" style="margin-bottom: 16px">{t('b2c.draft')}</p>
		{:else if reportedOnly && inv.status === 'draft'}
			<p class="alert info no-print" style="margin-bottom: 16px">{reportedOnly}</p>
		{/if}

		<div class="layout">
			{#if inv.credit_check}
				<p class="alert {inv.credit_check.outcome === 'warned' ? 'warn' : 'info'} small credit-note" role="status">
					{inv.credit_check.outcome === 'warned'
						? t('rcv.issued_warned', { exposure: money(inv.credit_check.exposure), limit: money(inv.credit_check.limit ?? '0') })
						: t('rcv.issued_overridden', { by: inv.credit_check.by, reason: inv.credit_check.reason ?? '' })}
				</p>
			{/if}
			<InvoiceDocument invoice={inv} seller={app.company.profile} {logo} />

			<aside class="stack no-print">
				{#key inv.id}<CustomValues {cid} object="invoice" id={inv.id} values={inv.custom_fields} editable={canWrite() && inv.kind !== 'self_billed'} />{/key}
				{#if inv.status === 'issued'}
					<section class="card stack tight">
						<div class="row between">
							<h2>{t('view.einvoice')}</h2>
							{#if checkable && canWrite()}
								<button class="btn ghost sm" onclick={() => einvoiceAct('refresh', () => post<Invoice>(`${base}/refresh`))} disabled={!!busy} aria-label={t('view.refresh')}>
									<Icon name="refresh" size={16} />{t('view.refresh')}
								</button>
							{/if}
						</div>
						{#if inv.b2c}
							<p class="small muted">{t('b2c.issued')}</p>
						{:else if inv.raised_by_buyer}
							<!-- Our customer raised it under self-billing: its e-invoice is the one received, sent by the customer. -->
							<p class="row wrap small"><span class="badge accent">{t('ei.raised_badge')}</span><span class="muted mono" dir="ltr">{inv.raised_by_buyer.number}</span></p>
						{:else}
							{@const e = inv.einvoice}
							<p class="row wrap small">
								<span class="badge {einvClass[e.status]}">{tc('einv', e.status)}</span>
								{#if notLive}<span class="badge warn">{tc('einv.env', e.env ?? '')}</span>{/if}
								{#if e.updated_at}<span class="muted">{dateTime(e.updated_at)}</span>{/if}
							</p>
							{#if notLive}<p class="small muted">{t(e.env === 'sandbox' ? 'einv.env_note.sandbox' : 'einv.env_note.test')}</p>{/if}
							{#if e.status === 'queued' && e.next_at}<p class="small">{t('einv.queued_note', { time: dateTime(e.next_at) })}</p>{/if}
							{#if e.message && e.env !== 'sandbox'}<p class="small muted">{e.message}</p>{/if}
							{#if e.exchange || e.reporting || (e.sent_at && (e.env ?? 'live') === 'live')}
								<dl class="kv small">
									<dt>{t('einv.delivery')}</dt>
									<dd><span class="badge {trackTone[e.exchange?.status ?? ''] ?? ''}">{tc('einv.track', e.exchange?.status ?? 'unknown')}</span></dd>
									<dt>{t('einv.reporting')}</dt>
									<dd class="row wrap">
										<span class="badge {trackTone[e.reporting?.status ?? ''] ?? ''}">{tc('einv.track', e.reporting?.status ?? 'unknown')}</span>
										{#if e.reporting?.reference}<span class="mono" dir="ltr">{e.reporting.reference}</span>{/if}
									</dd>
								</dl>
							{/if}
							{#if e.reporting?.contradicted}<p class="alert danger small" role="alert">{t('einv.contradicted', { status: tc('einv.track', e.reporting.contradicted) })}</p>{/if}
							{#if unconfirmed}<p class="alert warn small" role="status">{t('einv.unconfirmed')}</p>{/if}
							{#if excluded}
								<div class="alert info stack tight small" role="status">
									<span>{t('mnd.excluded_note', { reason: tc('mnd.excl', inv.einvoice_excluded ?? '') })}</span>
									{#if canWrite() && !inv.imported_cutover}
										<div class="row">
											<button class="btn sm" onclick={sendVoluntarily} disabled={!!busy}>
												{t('mnd.send_voluntarily')}
											</button>
										</div>
									{/if}
								</div>
							{:else if inv.einvoice_due && !['accepted', 'submitted'].includes(e.status) && !has(e.reporting, ['reported'])}
								<p class="small" class:late={inv.einvoice_due < today()}>{t(inv.einvoice_due < today() ? 'mnd.due_passed' : 'mnd.due', { date: date(inv.einvoice_due) })}</p>
							{/if}
							{#if inv.issued_late_days}<p class="small muted">{t('mnd.issued_late', { n: inv.issued_late_days })}</p>{/if}
							{#if correctable && canWrite()}
								<div class="alert danger stack tight small" role="status">
									<span>{t('einv.refused_hint')}</span>
									<div class="row"><button class="btn sm" onclick={openCorrect} disabled={!!busy}>{t('einv.correct')}</button></div>
								</div>
							{/if}
						{/if}
						{#if reportedOnly}<p class="alert info small" role="status">{reportedOnly}</p>{/if}
						<dl class="kv small">
							{#if inv.einvoice.asp_ref}<dt>{t('view.asp_ref')}</dt><dd class="mono"><span dir="ltr">{inv.einvoice.asp_ref}</span></dd>{/if}
							{#if inv.uuid}<dt>{t('view.uuid')}</dt><dd class="mono"><span dir="ltr">{inv.uuid}</span></dd>{/if}
							{#if inv.type_code}<dt>{t('view.type_code')}</dt><dd class="mono">{inv.type_code}</dd>{/if}
							{#if inv.issued_at}<dt>{t('status.issued')}</dt><dd>{dateTime(inv.issued_at)}</dd>{/if}
							{#if inv.replaces}<dt>{t('einv.replaces')}</dt><dd><a href="/c/{cid}/invoices/{inv.replaces}">{t('einv.open')}</a></dd>{/if}
							{#if inv.reissued_as}<dt>{t('einv.reissued_as')}</dt><dd><a href="/c/{cid}/invoices/{inv.reissued_as}">{t('einv.open')}</a></dd>{/if}
						</dl>
						{#if inv.einvoice.attempts?.length}
							<details class="small">
								<summary>{t('einv.attempts', { n: inv.einvoice.attempts.length })}</summary>
								<ul class="list">
									{#each [...inv.einvoice.attempts].reverse() as a, i (i)}
										<li class="stack tight entry">
											<span class="row wrap">
												<span class="badge {a.outcome === 'error' ? 'warn' : (einvClass[a.outcome] ?? '')}">{a.outcome === 'error' ? t('einv.attempt.error') : tc('einv', a.outcome)}</span>
												<span class="muted">{dateTime(a.at)}</span>
											</span>
											{#if a.message}<span class="muted">{a.message}</span>{/if}
										</li>
									{/each}
								</ul>
							</details>
						{/if}
						{#if record.length}
							<details class="small">
								<summary>{t('einv.record')}</summary>
								<p class="muted">{t('einv.record_intro')}</p>
								<ul class="list">
									{#each record as r (r.id)}
										<li class="stack tight entry">
											<span class="row wrap">
												<strong>{tc('einv.record', r.kind)}</strong>
												{#if r.status}<span class="badge {einvClass[r.status] ?? ''}">{tc('einv', r.status)}</span>{/if}
												<span class="muted">{dateTime(r.created_at)}</span>
											</span>
											{#if r.sha256}<span class="mono muted" dir="ltr" title={r.sha256}>SHA-256 {r.sha256.slice(0, 16)}…</span>{/if}
											{#if r.spec}<span class="mono muted" dir="ltr">{r.spec}</span>{/if}
											{#if r.kind === 'attempt' || r.kind === 'sent'}
												<div><button class="btn sm" onclick={() => xml(r.id)} disabled={!!busy}><Icon name="download" size={16} />{t('view.xml')}</button></div>
											{/if}
										</li>
									{/each}
								</ul>
							</details>
						{/if}
						{#if reissuable && canWrite()}
							<div class="row"><button class="btn sm" onclick={reissue} disabled={!!busy}><Icon name="receipt" size={16} />{t('einv.reissue')}</button></div>
						{/if}
					</section>

					{#if selfBilled}
						<!-- A purchase: paid and tracked through the expense it was booked as. -->
						<section class="card stack tight">
							<h2>{sbCredit ? t('sb.credit_booked') : t('sb.booked')}</h2>
							<p class="small muted">{sbCredit ? t('sb.credit_booked_hint') : t('sb.booked_hint')}</p>
							{#if inv.expense_id}<a class="btn sm" href="/c/{cid}/expenses?open={inv.expense_id}">{t('sb.open_expense')}</a>{/if}
						</section>
					{:else}
						<SendShare
							{cid}
							kind="invoice"
							hasXml={!inv.b2c && !excluded && !!inv.buyer_endpoint}
							id={inv.id}
							number={inv.number ?? ''}
							customerEmail={inv.customer?.email ?? null}
							pause={inv.kind === 'invoice' && Number(inv.totals.due) > 0 ? (inv.dunning_pause ?? null) : undefined}
						/>
					{/if}

					{#if inv.kind === 'invoice'}
						{@const link = inv.online_payment?.active ? inv.online_payment : null}
						{@const paid = Number(inv.totals.due) <= 0}
						{#if link || !paid}
							<section class="card stack tight">
								<h2>{t('olp.title')}</h2>
								{#if link && paid}
									<!-- Nothing left to pay online: only revoking a link already shared stays. -->
									<p class="small muted">{t('olp.paid_hint')}</p>
									{#if canWrite()}<div class="row"><button class="btn sm ghost danger" onclick={deactivateLink} disabled={!!busy}>{t('olp.deactivate')}</button></div>{/if}
								{:else if link}
									<input class="mono" readonly value={link.url} dir="ltr" aria-label={t('olp.title')} onfocus={(e) => e.currentTarget.select()} />
									<div class="row wrap">
										<button class="btn sm" onclick={() => copyLink(link.url)}><Icon name="copy" size={16} />{t('common.copy')}</button>
										<a class="btn sm" href={safeUrl(link.url)} target="_blank" rel="noopener noreferrer">{t('olp.open')}</a>
										{#if canShare}<button class="btn sm" onclick={() => shareLink(link.url)}><Icon name="send" size={16} />{t('olp.share')}</button>{/if}
										{#if canWrite()}<button class="btn sm ghost danger" onclick={deactivateLink} disabled={!!busy}>{t('olp.deactivate')}</button>{/if}
									</div>
									{#if link.on_demand}
										{@const name = link.provider === 'stripe' ? 'Stripe' : (providers.find((p) => `plugin:${p.install}` === link.provider)?.name ?? t('plg.pay_provider'))}
										<p class="small muted">{t('plg.pay_on_demand', { name })}</p>
									{:else}
										<p class="small muted">
											{money(link.amount, link.currency)}{#if link.last_checked_at}{' · '}{t('olp.checked', { time: dateTime(link.last_checked_at) })}{/if}
										</p>
									{/if}
									<p class="small muted">{t('olp.auto_hint')}</p>
								{:else if canWrite()}
									<p class="small muted">{t('olp.intro')}</p>
									{#if providers.length}<Picker id="olp-provider" label={t('plg.pay_provider')} bind:value={provider} options={providerOpts} />{/if}
									<button class="btn" onclick={createLink} disabled={!!busy}>{busy === 'link' ? t('common.loading') : t('olp.create')}</button>
									{#if payLinkSetup}
										<p class="err" role="alert">{t('err.payments_not_configured')} <a href="/c/{cid}/settings?tab=payments">{t('olp.setup')}</a></p>
									{/if}
								{:else}
									<p class="small muted">{t('olp.none')}</p>
								{/if}
							</section>
						{/if}
					{/if}
					{#if inv.kind === 'invoice' && level('bank') !== 'none'}
						<InvoiceDirectDebit {cid} invoice={inv} onchange={reloadInvoice} />
					{/if}
						{#if !selfBilled}
						<section class="card stack tight">
							<h2>{credit ? t('cr.title') : t('view.payments')}</h2>
							{#each refunds.filter((r) => r.status !== 'refunded') as r (r.id)}
								<p class="row wrap small">
									<span class="badge {r.status === 'failed' ? 'danger' : 'info'}">{t(r.status === 'failed' ? 'rf.failed' : 'rf.pending')}</span>
									<span class="num strong">{money(r.amount, inv.currency)}</span>
									{#if r.message}<span class="muted">{r.message}</span>{/if}
								</p>
								{#if stuck(r) && (credit || !r.credit_note_id)}
									<div class="alert warn stack tight small">
										<span>{t('rf.stuck', { date: dateTime(r.created_at) })}</span>
										{#if isAdmin()}<button class="btn sm" onclick={() => openClose(r)} disabled={!!busy}>{t('rf.close')}</button>{/if}
									</div>
								{/if}
							{/each}
							{#each returned as r (r.id)}
								<div class="alert danger stack tight small" role="alert">
									<span><strong>{t('rf.returned')} · <span class="num">{money(r.amount, inv.currency)}</span></strong>{r.message ? ` · ${r.message}` : ''}</span>
									<span>{t('rf.returned_hint', { date: dateTime(r.returned_at ?? '') })}</span>
									{#if !credit && r.credit_note_id}
										<a href="/c/{cid}/invoices/{r.credit_note_id}">{t('rf.returned_on')}</a>
									{:else if isAdmin()}
										<div class="row"><button class="btn sm" onclick={() => reverseRefund(r)} disabled={!!busy}>{t('rf.reverse')}</button></div>
									{/if}
								</div>
							{/each}
							{#if inv.payments.length}
								<ul class="list">
									{#each inv.payments as p (p.id)}
										<li class="pay">
											<span class="stack tight grow">
												<span class="row"><span class="strong">{money(p.amount, inv.currency)}</span>{#if p.online}<span class="badge ok">{t('olp.badge')}</span>{/if}</span>
												<span class="small muted">
													{date(p.date)} ·
													{#if p.applied_with}
														{t('cr.applied_entry')} · <a href="/c/{cid}/invoices/{p.applied_with}" class="mono">{p.reference ?? ''}</a>
													{:else}
														{credit ? `${t(Number(p.amount) < 0 && !p.cheque ? 'rf.returned' : 'cr.refund_entry')} · ` : ''}{p.cheque ? '' : p.method === 'loyalty' ? t('pos.tender.loyalty') : tc('pm', p.method)}{p.reference ? `${p.cheque ? '' : ' · '}${p.reference}` : ''}{#if p.voucher}{' · '}<span class="mono">{p.voucher}</span>{/if}
													{/if}
													{#if p.cheque}{' · '}<a href="/c/{cid}/bank?view=cheques&cheque={p.cheque}">{Number(p.amount) < 0 ? t('chq.returned_entry') : t('chq.in_register')}</a>{/if}
													{#if p.rate_missing}{' · '}{t('pay.rate_missing', { date: date(p.rate_missing) })}{/if}
												</span>
											</span>
											<!-- Numbering a voucher writes the payment: read-only members reprint numbered ones only. -->
											{#if !p.applied_with && Number(p.amount) > 0 && (p.voucher || canWrite())}
												<button class="btn ghost icon sm" aria-label={credit ? t('vch.payment') : t('vch.receipt')} title={credit ? t('vch.payment') : t('vch.receipt')} onclick={() => voucher(p)}>
													<Icon name="receipt" size={16} />
												</button>
											{/if}
											{#if canWrite() && !credit && !p.applied_with}
												<a class="btn ghost icon sm" href="/c/{cid}/justify?invoice={inv.id}&payment={p.id}" aria-label={t('crm.justify')} title={t('crm.justify')}>
													<Icon name="file" size={16} />
												</a>
											{/if}
											{#if canWrite() && !p.online && !p.cheque && p.method !== 'marketplace'}
												<button class="btn ghost icon sm" aria-label={t('pay.remove')} onclick={() => removePayment(p.id)} disabled={!!busy}>
													<Icon name="trash" size={16} />
												</button>
											{/if}
										</li>
									{/each}
								</ul>
							{:else}
								<p class="small muted">{credit ? t('cr.none') : t('view.no_payments')}</p>
							{/if}
							<div class="row between strong">
								<span>{credit ? t('cr.left') : t('tot.due')}</span><span class="num">{money(inv.totals.due, inv.currency)}</span>
							</div>
							{#if !credit && inv.online_payment?.last_error}
								<p class="small err" role="alert">{t('olp.check_failed', { message: inv.online_payment.last_error })}</p>
							{/if}
							{#if !credit && Number(inv.overpaid ?? 0) > 0}
								<div class="alert info stack tight small">
									<span>{t('ovp.banner', { amount: money(inv.overpaid, inv.currency) })}</span>
									{#if canWrite() && overLeft > 0}<button class="btn sm" onclick={openOver} disabled={!!busy}>{t('ovp.refund')}</button>{/if}
								</div>
							{/if}
							{#if credit && canWrite() && creditLeft > 0}
								<p class="small muted">{t('cr.hint')}</p>
								<div class="row wrap">
									<button class="btn sm" onclick={openApply} disabled={!!busy}>{t('cr.apply')}</button>
									<button class="btn sm" onclick={openPay} disabled={!!busy}>{t('cr.refund')}</button>
								</div>
							{/if}
						</section>
						{/if}
				{/if}
				{#if inv.imported_cutover && inv.kind === 'invoice' && inv.lines.length === 1 && inv.lines[0]?.tax_category === 'O' && !inv.write_offs?.length && app.company?.profile.vat_registered && canWrite()}
					<OpeningVat path={base} total={inv.totals.tax_inclusive} currency={inv.currency} onchange={(saved: Invoice) => setInv(saved)} />
				{/if}
				{#if inv.imported_cutover}<OpeningDelete {cid} doc={inv} ondeleted={() => goto(`/c/${cid}/invoices`)} />{/if}
				{#if inv.status === 'issued' && inv.kind === 'invoice' && !inv.deemed && !inv.deposit && !inv.principal_id && (Number(inv.totals.due) > 0 || inv.write_offs?.length)}
					<BadDebtCard {cid} {inv} onchange={setInv} />
				{/if}
				{#if inv.status === 'issued' && inv.kind === 'invoice' && inv.retention && inv.retention_totals}<RetentionCard {cid} {inv} onchange={setInv} />{/if}
				{#if inv.export_deadline !== undefined}<ExportEvidenceCard {cid} {inv} onchange={setInv} />{/if}
				{#if inv.embedded?.length || inv.embed_pdf}
					<!-- Supporting documents its e-invoice carries (IBG-24), as frozen on issue. -->
					<section class="card stack tight">
						<h2>{t('ei.embedded')}</h2>
						<ul class="plain stack tight">
							{#each inv.embedded ?? [] as f (f.file_id)}
								<li class="row between small"><a href="/c/{cid}/files?open={f.file_id}" class="ellipsis" dir="auto">{f.filename}</a><span class="muted num">{Math.ceil(f.size / 1024)} KB</span></li>
							{/each}
							{#if inv.embed_pdf}<li class="small muted">{t('ei.att_pdf')}</li>{/if}
						</ul>
					</section>
				{/if}
				<LinkedFiles {cid} kind="invoice" id={inv.id} />
				<History {cid} kind="invoices" id={inv.id} />
			</aside>
		</div>
	{/if}
</div>

<Modal bind:open={correctOpen} title={t('einv.correct')}>
	<form class="stack" onsubmit={submitCorrect} novalidate>
		<p class="small muted">{t('einv.correct_intro')}</p>
		{#if Object.keys(fixErrors).some((f) => !f.startsWith('lines.') && !['purchase_order', 'buyer_reference'].includes(f))}
			<div class="alert danger small" role="alert">
				<ul>
					{#each Object.entries(fixErrors) as [field, code] (field)}<li><strong>{problemLabel(field)}</strong> — {tc('v', code)}</li>{/each}
				</ul>
			</div>
		{/if}
		{#each fix.lines as l, i (i)}
			<fieldset class="stack tight">
				<legend class="small strong">{t('einv.correct_line', { n: i + 1, description: l.description })}</legend>
				<div class="grid c2">
					<Field id="fx-name-{i}" label={t('einv.item_name')} bind:value={l.name} optional error={fixErrors[`lines.${i}.name`]} />
					<Field
						id="fx-type-{i}"
						label={t('line.item_type')}
						bind:value={l.item_type}
						options={ITEM_TYPES.map((v) => ({ value: v, label: tc('item', v) }))}
						error={fixErrors[`lines.${i}.item_type`]}
					/>
					{#if l.item_type !== 'S'}
						<Field id="fx-hs-{i}" label={t('line.hs_code')} bind:value={l.hs_code} optional dir="ltr" inputmode="numeric" error={fixErrors[`lines.${i}.hs_code`]} />
					{/if}
					{#if l.item_type !== 'G'}
						<Field id="fx-sac-{i}" field={`lines.${i}.service_code`} label={t('pv.service_code')} bind:value={l.service_code} optional dir="ltr" maxlength={50} error={fixErrors[`lines.${i}.service_code`]} />
					{/if}
					<Field id="fx-gtin-{i}" label={t('line.gtin')} bind:value={l.gtin} optional dir="ltr" inputmode="numeric" error={fixErrors[`lines.${i}.gtin`]} />
				</div>
			</fieldset>
		{/each}
		<div class="grid c2">
			<Field id="fx-po" field="purchase_order" label={t('ed.po')} bind:value={fix.purchase_order} optional dir="ltr" error={fixErrors.purchase_order} />
			<Field id="fx-ref" label={t('ed.buyer_ref')} bind:value={fix.buyer_reference} optional dir="ltr" error={fixErrors.buyer_reference} />
		</div>
		<div class="row end">
			<button type="button" class="btn" onclick={() => (correctOpen = false)}>{t('common.cancel')}</button>
			<button type="submit" class="btn primary" disabled={busy === 'correct'}>{busy === 'correct' ? t('common.loading') : t('einv.correct')}</button>
		</div>
	</form>
</Modal>

<Modal bind:open={payOpen} title={credit ? t('cr.refund') : t('view.record_payment')}>
	<form class="stack" onsubmit={addPayment} novalidate>
		{#if credit && receipts.length}
			<Picker id="rf-to" label={t('rf.to')} bind:value={refundTo} options={refundOpts} onchange={pickRefund} />
		{/if}
		{#if refundTo}
			<Field id="pay-amount" label={t('pay.amount')} bind:value={pay.amount} inputmode="decimal" dir="ltr" error={payError} />
			<p class="small muted">{t('rf.explain')}</p>
		{:else}
			<div class="grid c2">
				<Field id="pay-date" label={t('pay.date')} type="date" bind:value={pay.date} />
				<Field id="pay-amount" label={t('pay.amount')} bind:value={pay.amount} inputmode="decimal" dir="ltr" error={payError} />
				<Field id="pay-method" label={t('pay.method')} bind:value={pay.method} options={PAYMENT_MEANS.map((m) => ({ value: m, label: tc('pm', m) }))} />
				<Field id="pay-ref" label={t('pay.reference')} bind:value={pay.reference} optional dir="ltr" />
				<Field
					id="pay-into"
					label={credit ? t('mny.into_refund') : t('mny.into')}
					bind:value={pay.account}
					options={[{ value: '', label: t('mny.into_default') }, ...deposits.map((d) => ({ value: d.code, label: `${d.code} · ${accountName(d)}` }))]}
				/>
				{#if inv && inv.currency !== 'AED'}
					<FxRate {cid} id="pay-rate" label={t('mny.rate', { currency: inv.currency })} currency={inv.currency} date={pay.date} vat={false} bind:value={pay.rate} />
				{/if}
			</div>
			{#if payError === 'amount_exceeds_due' && inv}<p class="small strong" role="status">{t('pay.still_due', { amount: money(credit ? creditLeft.toFixed(2) : dueOn(inv, pay.date), inv.currency) })}</p>{/if}
			{#if !credit}<p class="small muted">{t('mny.into_hint')}</p>{/if}
			{#if inv && inv.currency !== 'AED'}<p class="small muted">{t('mny.rate_hint')}</p>{/if}
		{/if}
		<div class="row end">
			<button type="button" class="btn" onclick={() => (payOpen = false)}>{t('common.cancel')}</button>
			<button type="submit" class="btn primary" disabled={busy === 'pay'}>{refundTo ? t('rf.send') : credit ? t('cr.refund') : t('pay.add')}</button>
		</div>
	</form>
</Modal>

<Modal bind:open={overOpen} title={t('ovp.refund')}>
	<form class="stack" onsubmit={submitOver} novalidate>
		<p class="small muted">{t('ovp.explain', { amount: money(String(overLeft), inv?.currency) })}</p>
		<Picker id="ovp-to" label={t('rf.to')} bind:value={refundTo} options={receiptOpts(overLeft)} onchange={pickRefund} />
		<Field id="ovp-amount" label={t('pay.amount')} bind:value={pay.amount} inputmode="decimal" dir="ltr" error={payError} />
		<div class="row end">
			<button type="button" class="btn" onclick={() => (overOpen = false)}>{t('common.cancel')}</button>
			<button type="submit" class="btn primary" disabled={busy === 'pay' || !refundTo}>{t('rf.send')}</button>
		</div>
	</form>
</Modal>

<Modal bind:open={closeOpen} title={t('rf.close_title')}>
	<form class="stack" onsubmit={closeRefund} novalidate>
		<p class="small muted">{t('rf.close_intro', { amount: money(closing?.amount, inv?.currency), reference: closing?.payment_reference ?? '' })}</p>
		<Picker id="rf-outcome" label={t('rf.outcome')} bind:value={close.outcome} options={outcomeOpts} />
		{#if close.outcome === 'refunded'}
			<div class="grid c2">
				<Field id="rf-ref" label={t('rf.reference')} bind:value={close.reference} dir="ltr" error={closeErrors.reference} />
				<Field id="rf-date" label={t('rf.date')} type="date" bind:value={close.date} error={closeErrors.date} />
			</div>
		{/if}
		<Field id="rf-note" label={t('rf.note')} type="textarea" bind:value={close.note} maxlength={500} error={closeErrors.note} />
		<div class="row end">
			<button type="button" class="btn" onclick={() => (closeOpen = false)}>{t('common.cancel')}</button>
			<button type="submit" class="btn primary" disabled={busy === 'close'}>{t('rf.close')}</button>
		</div>
	</form>
</Modal>

<Modal bind:open={applyOpen} title={t('cr.apply')}>
	<form class="stack" onsubmit={applyCredit} novalidate>
		{#if openInvoices.length}
			<Field
				id="ap-inv"
				label={t('cr.invoice')}
				bind:value={apply.invoice_id}
				options={openInvoices.map((i) => ({ value: i.id, label: `${i.number} · ${date(i.issue_date)} · ${money(i.due, i.currency)}` }))}
			/>
			<div class="grid c2">
				<Field id="ap-amount" label={t('pay.amount')} bind:value={apply.amount} inputmode="decimal" dir="ltr" error={applyError} />
				<Field id="ap-date" label={t('pay.date')} type="date" bind:value={apply.date} />
			</div>
		{:else}
			<p class="small muted">{t('cr.no_open', { currency: inv?.currency ?? '' })}</p>
		{/if}
		<div class="row end">
			<button type="button" class="btn" onclick={() => (applyOpen = false)}>{t('common.cancel')}</button>
			<button type="submit" class="btn primary" disabled={busy === 'apply' || !openInvoices.length}>{t('cr.apply')}</button>
		</div>
	</form>
</Modal>

<style>
	.late {
		color: var(--danger);
		font-weight: 600;
	}
	.layout {
		display: grid;
		gap: var(--s3);
		grid-template-columns: minmax(0, 1fr);
	}
	@media (min-width: 1100px) {
		.layout {
			grid-template-columns: minmax(0, 1fr) 300px;
			align-items: start;
		}
	}
	.actions {
		gap: var(--s1);
	}
	/* Each value sits under its label. */
	.kv {
		margin: 0;
	}
	.kv dt {
		color: var(--muted);
	}
	.kv dd {
		margin: 2px 0 10px;
		overflow-wrap: anywhere;
	}
	.kv dd:last-child {
		margin-block-end: 0;
	}
	.entry {
		padding-block: 6px;
		border-block-end: 1px solid var(--border);
	}
	.entry:last-child {
		border-block-end: 0;
	}
	details summary {
		cursor: pointer;
	}
	fieldset {
		border: 1px solid var(--border);
		border-radius: var(--radius, 8px);
		padding: var(--s1) var(--s2);
		margin: 0;
	}
	.pay {
		display: flex;
		align-items: center;
		gap: var(--s1);
		padding-block: 8px;
	}
	ul {
		margin: 0;
		padding-inline-start: 20px;
	}
	ul.list {
		padding: 0;
	}
	@media print {
		.page {
			padding: 0;
			max-width: none;
		}
		.layout {
			display: block;
		}
	}
</style>
