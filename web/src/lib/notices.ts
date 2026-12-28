// In-app notices beyond the tax calendar. Pure functions so they can be unit tested.
import type { FilingNotice } from './types.ts';

/** A notice the user can dismiss; `key` identifies it for dismissal (defaults to code + date). */
export type Notice = FilingNotice & { href?: string; key?: string; tone?: 'warn' | 'danger' | 'info'; n?: number; cta?: string; title?: string };

/** Calendar date `months` after `ymd`, clamped to the month's last day (31 Mar + 3 months = 30 Jun). */
export function addMonths(ymd: string, months: number): string {
	const [y, m, d] = ymd.split('-').map(Number) as [number, number, number];
	const last = new Date(Date.UTC(y, m - 1 + months + 1, 0)).getUTCDate();
	return new Date(Date.UTC(y, m - 1 + months, Math.min(d, last))).toISOString().slice(0, 10);
}

/**
 * Trade licence renewal reminder from 3 months before expiry. The dismissal key changes at 3 months,
 * 30 days and expiry, so a dismissed reminder comes back at the next stage, and for good once the
 * date is updated.
 */
export function licenceNotice(expiry: string | undefined, today: string, href?: string): Notice | null {
	if (!expiry || !/^\d{4}-\d{2}-\d{2}$/.test(expiry) || expiry > addMonths(today, 3)) return null;
	const expired = expiry < today;
	const stage = expired ? 'expired' : expiry <= addMonths(today, 1) ? '1m' : '3m';
	return {
		code: expired ? 'licence_expired' : 'licence_expiry',
		date: expiry,
		href,
		key: `licence:${expiry}:${stage}`,
		tone: expired ? 'danger' : 'warn'
	};
}

/** Items at or below a reorder point (dashboard); dismissed for the day, back tomorrow while still low. */
export function lowStockNotice(count: number | undefined, today: string, href: string, cta: string): Notice | null {
	if (!count) return null;
	return { code: 'low_stock', date: today, n: count, href, cta, key: `low_stock:${today}`, tone: 'warn' };
}

/**
 * Deliveries whose goods are not invoiced yet (`/notifications` `to_invoice`). Past the 14-day deadline for the tax
 * invoice (Decree-Law Art. 67(1)) it is a danger notice counting those; dismissed for the day.
 */
export function toInvoiceNotice(r: { count: number; overdue: number } | null | undefined, today: string, href: string, cta: string): Notice | null {
	if (!r?.count) return null;
	const late = r.overdue > 0;
	return { code: late ? 'to_invoice_late' : 'to_invoice', date: today, n: late ? r.overdue : r.count, href, cta, key: `to_invoice:${today}:${late}`, tone: late ? 'danger' : 'warn' };
}

/** Batches expired or expiring within the warning window, with stock on hand; like low stock, back tomorrow. */
export function expiringNotice(count: number | undefined, today: string, href: string, cta: string): Notice | null {
	if (!count) return null;
	return { code: 'expiring_stock', date: today, n: count, href, cta, key: `expiring_stock:${today}`, tone: 'warn' };
}

/** Received e-invoices the last fetch could not bring in from the provider: it failed, or documents came without their XML
 * or reference. Dismissed for the day; back tomorrow, or with another problem. */
export function fetchNotice(p: { error?: string; incomplete?: number } | null | undefined, today: string, href: string, cta: string): Notice | null {
	if (!p) return null;
	const code = p.error ? 'einvoice_in_failed' : 'einvoice_in_incomplete';
	return { code, date: today, n: p.incomplete ?? 0, href, cta, key: `${code}:${today}:${p.error ?? p.incomplete}`, tone: p.error ? 'danger' : 'warn' };
}

/** What a dismissal remembers: the notice and its stage or date, so a new one shows again. */
export const noticeId = (n: Notice) => n.key ?? `${n.code}:${n.date}`;
export const noticeTone = (n: Notice) => n.tone ?? (n.code === 'einvoicing_golive' ? 'info' : 'warn');

/** Notices dismissed in this company on this device. */
export function dismissedNotices(cid: string): string[] {
	try {
		return JSON.parse(localStorage.getItem(`notices_dismissed:${cid}`) ?? '[]');
	} catch {
		return [];
	}
}

export function dismissNotice(cid: string, n: Notice): string[] {
	const list = [...dismissedNotices(cid), noticeId(n)].slice(-50);
	localStorage.setItem(`notices_dismissed:${cid}`, JSON.stringify(list));
	return list;
}
