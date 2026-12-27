// Receivables follow-up (docs/STATEMENTS.md): statements, ageing, credit control, payment reminders and WhatsApp links.
// Types of the API's answers and the pure helpers the pages share.

export type StatementLine = { date: string; doc_date?: string; kind: string; number: string; doc_id: string; amount: string; balance: string };
export type OpenItem = {
	doc_id: string;
	party_id: string | null;
	party: string;
	kind: 'invoice' | 'credit_note' | 'bill' | 'advance';
	number: string;
	date: string;
	due_date: string | null;
	currency: string;
	total: string;
	open: string;
	aed: string;
	days: number;
	bucket: number;
};
export type StatementAccount = { currency: string; opening: string; lines: StatementLine[]; closing: string; items: OpenItem[]; aging: string[] };
export type Statement = {
	party: { id: string; name: string; trn?: string | null; email?: string | null };
	from: string;
	to: string;
	accounts: StatementAccount[];
};
export type AgingRow = { party_id: string | null; party: string; currency: string; amounts: string[]; total: string; total_aed: string };
/** A stock receipt or landed cost whose supplier's bill is not in the books yet, whole or in part. */
export type Unbilled = { date: string; days: number; reference: string; description: string; party?: string; aed: string };
export type Aging = {
	as_of: string;
	by: 'due' | 'date';
	buckets: number[];
	labels: string[];
	rows: AgingRow[];
	totals: string[];
	total: string;
	items: OpenItem[];
	reconciliation: { account: string; ledger: string; documents: string; received_not_billed: string | null; unbilled: Unbilled[]; revaluation: string; difference: string };
};
export type Credit = { limit: string | null; hold: boolean; owed: string; orders: string; exposure: string; mode: CreditMode; include_orders: boolean };
export type CreditMode = 'off' | 'warn' | 'block';
export type CreditCheck = { limit: string | null; hold: boolean; exposure: string; outcome: 'warned' | 'overridden'; reason?: string; by: string; at: string };
export type DunningPause = { until?: string | null; reason?: string | null };
export type Level = { days: number; subject?: string | null; message_en?: string | null; message_ar?: string | null; attach_statement?: boolean; hold?: boolean };
export type StatementRun = { enabled: boolean; day: number; type: 'activity' | 'open'; filter: 'balance' | 'overdue' | 'all'; message?: string | null };
export type ReceivableSettings = {
	reminders: { enabled: boolean; offsets: number[]; message?: string | null; levels: Level[] };
	statements: StatementRun;
	credit: { mode: CreditMode; include_orders: boolean };
	email_enabled: boolean;
};

/** Buckets in days after the due date: 0 not due yet, then each range, then over the last. */
export function bucketOf(days: number, buckets: number[]): number {
	if (days <= 0) return 0;
	return 1 + buckets.filter((b) => days > b).length;
}

/** `1234567.8` → `1,234,567.80`, the same in every language (a WhatsApp text is read in both). */
export function grouped(amount: string | number): string {
	const n = Math.abs(Number(amount));
	const [int, frac] = n.toFixed(2).split('.');
	return `${Number(amount) < 0 ? '-' : ''}${int!.replace(/\B(?=(\d{3})+(?!\d))/g, ',')}.${frac}`;
}

/** The `wa.me` link opening a chat with `phone` (E.164 as customers store it: `+971501234567`) and `text`; none without a valid number. */
export function whatsappUrl(phone: string | null | undefined, text: string): string | null {
	const p = (phone ?? '').replace(/[\s()-]/g, '');
	if (!/^\+[1-9]\d{7,14}$/.test(p)) return null;
	return `https://wa.me/${p.slice(1)}?text=${encodeURIComponent(text)}`;
}

export type WhatsappDoc = {
	kind: 'invoice' | 'credit-note' | 'quote' | 'sales-order' | 'delivery-note' | 'portal';
	company: string;
	number?: string;
	currency?: string;
	/** What is still due on an invoice, what a credit note credits, else the total; none on a delivery note or the portal. */
	amount?: string | null;
	date?: string | null;
	url: string;
	pay_url?: string | null;
};

/** The short message in English and Arabic: the document's number, at most one amount and its link (never its lines). */
export function whatsappText(d: WhatsappDoc): string {
	const amount = d.amount != null && d.currency ? `${d.currency} ${grouped(d.amount)}` : '';
	const [n, c, date] = [d.number ?? '', d.company, d.date ?? ''];
	const en: Record<WhatsappDoc['kind'], string> = {
		invoice: `${c}: invoice ${n}, ${amount} due${date ? ` by ${date}` : ''}.`,
		'credit-note': `${c}: credit note ${n}, ${amount} credited to your account.`,
		quote: `${c}: quotation ${n}, ${amount}${date ? `, valid until ${date}` : ''}.`,
		'sales-order': `${c}: sales order ${n}, ${amount}.`,
		'delivery-note': `${c}: delivery note ${n}.`,
		portal: `${c}: your account, statement and documents.`
	};
	const ar: Record<WhatsappDoc['kind'], string> = {
		invoice: `${c}: الفاتورة ${n}، ${amount} مستحقة${date ? ` بحلول ${date}` : ''}.`,
		'credit-note': `${c}: الإشعار الدائن ${n}، ${amount} مقيَّدة لصالحكم في حسابكم.`,
		quote: `${c}: عرض السعر ${n}، ${amount}${date ? `، صالح حتى ${date}` : ''}.`,
		'sales-order': `${c}: أمر البيع ${n}، ${amount}.`,
		'delivery-note': `${c}: إشعار التسليم ${n}.`,
		portal: `${c}: حسابكم وكشف الحساب والمستندات.`
	};
	const pay = d.pay_url ? `\nPay online / الدفع عبر الإنترنت: ${d.pay_url}` : '';
	return `${en[d.kind]}\n${ar[d.kind]}\n${d.url}${pay}`;
}

/** A tab opened on the click itself, before the link is fetched (a tab opened after an await is blocked as a pop-up). */
export function blankTab(): Window | null {
	return window.open('about:blank', '_blank');
}

/** Opens WhatsApp with the text for `phone` in `tab`, else the device's share sheet, else copies the text. */
export async function openWhatsapp(tab: Window | null, phone: string | null | undefined, text: string): Promise<'opened' | 'shared' | 'copied'> {
	const url = whatsappUrl(phone, text);
	if (url && tab) {
		tab.opener = null;
		tab.location.href = url;
		return 'opened';
	}
	tab?.close();
	if (url && window.open(url, '_blank', 'noopener,noreferrer')) return 'opened';
	if (navigator.share) {
		try {
			await navigator.share({ text });
			return 'shared';
		} catch {
			// cancelled, or not allowed after the request: copy instead
		}
	}
	await navigator.clipboard.writeText(text);
	return 'copied';
}
