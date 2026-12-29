import { page } from '$app/state';
import { ApiError, get, onSettled, onUnauthorized } from './api';
import { areaOf, type Area, type Level } from './access';
import { t, tc } from './i18n/index.svelte';
import type { Company, Me } from './types';
import { modals, signedOut } from './dialog.svelte';
import { hasUnsaved } from './unsaved';
import { namesFields } from './refusal';

export const app = $state<{ me: Me | null; company: Company | null; online: boolean; worked: number }>({
	me: null,
	company: null,
	online: typeof navigator === 'undefined' ? true : navigator.onLine,
	/** Automatic runs that changed something since the app was opened: a page of figures loads them again. */
	worked: 0
});

/** Whether an automatic run did anything (`POST /automation/run`): a count above zero, or `true`, anywhere in its answer. */
export const didWork = (r: unknown): boolean =>
	r === true || (typeof r === 'number' ? r > 0 : !!r && typeof r === 'object' && Object.values(r).some(didWork));

onUnauthorized((reason, background) => {
	if ((app.me || app.company) && (background || hasUnsaved())) {
		signedOut.reason ??= reason;
		return true;
	}
	if (background) return true;
	signedOut.reason = null;
	app.me = null;
	app.company = null;
	return false;
});

export async function loadMe(): Promise<Me> {
	app.me = await get<Me>('/api/me');
	return app.me;
}

/** Data residency set by the operator: in `ae` mode company data only goes to approved in-country services. */
// `unknown` until /api/health answers: treated as restrictive, so nothing reaches a blocked service meanwhile.
export const residency = $state<{ mode: 'unknown' | 'off' | 'ae'; services: Record<string, boolean> }>({ mode: 'unknown', services: {} });
let residencyLoaded: Promise<void> | null = null;
export function loadResidency(): Promise<void> {
	residencyLoaded ??= get<{ residency?: typeof residency }>('/api/health').then(
		(h) => void (h.residency && Object.assign(residency, h.residency)),
		() => void (residencyLoaded = null)
	);
	return residencyLoaded;
}
/** False when data residency forbids sending company data to this service (anthropic, stripe, gleif…). */
export const allowed = (service: string) => residency.mode === 'off' || residency.services[service] === true;

export type Toast = { id: number; kind: 'ok' | 'err'; text: string };
export const toasts = $state<Toast[]>([]);
let seq = 0;

export function toast(text: string, kind: Toast['kind'] = 'ok') {
	if (!text) return;
	const id = ++seq;
	toasts.push({ id, kind, text });
	setTimeout(() => {
		const i = toasts.findIndex((x) => x.id === id);
		if (i >= 0) toasts.splice(i, 1);
	}, kind === 'err' ? 7000 : 3500);
}

onSettled((state) => (state === 'done' ? toast(t('common.done_after_all')) : toast(t('err.request_interrupted'), 'err')));

/** Codes too generic to say what went wrong: the server's own message says more. */
const GENERIC = ['conflict', 'bad_request', 'payment_error', 'payment_refused', 'stripe_key_rejected'];

/** Human message for any thrown error, translated by API error code. None for a lost session while the page stays: the
 * dialog that asks to sign in says it, and here it would stay after that. */
export function errorText(e: unknown): string {
	if (e instanceof ApiError) {
		if (e.data.asked) return '';
		if (e.error === 'network' && e.data.lost) return t('err.answer_lost');
		// The server ends this refusal with what is left, in codes and amounts.
		const msg = tc('err', e.error, { left: e.message.slice(e.message.indexOf(': ') + 2) });
		if (msg === e.error || (GENERIC.includes(e.error) && e.message)) return e.message || t('err.unknown');
		return msg;
	}
	return t('err.unknown');
}

export function toastError(e: unknown) {
	// A form refused with field errors in an open modal: the modal lists them itself, at its top.
	if (namesFields(e) && modals.open.length) {
		modals.fields = (e as ApiError).fields;
		return void modals.refused++;
	}
	toast(errorText(e), 'err');
}

/** Field errors from a 422, keyed by field path, translated. */
export function fieldErrors(e: unknown): Record<string, string> {
	return e instanceof ApiError ? e.fields : {};
}

// Below viewer a member keeps no books: a cashier only sells at the point of sale (docs/POS.md), an employee
// only submits their own expense claims (docs/EXPENSE-CLAIMS.md).
// A member restricted to view only in an area (docs/SECURITY-MODEL.md "Access per area") keeps no books there either.
export const canWrite = (area: Area | null = areaOf(page.url.pathname)) =>
	!!app.company && !['viewer', 'cashier', 'employee'].includes(app.company.role) && level(area) === 'full';
/** Opens the till and sells: cashiers, who reach nothing else, and whoever has it in full. */
export const canSell = () => !!app.company && !['viewer', 'employee'].includes(app.company.role) && level('pos') === 'full';
/** What this member reaches in an area; pages outside the areas (null) are the role's alone. */
export const level = (area: Area | null): Level => (area && app.company?.access?.[area]) || 'full';
/** Staff who only submit their own expense claims (the server refuses them everything else). */
export const isEmployee = () => app.company?.role === 'employee';
export const isAdmin = () => !!app.company && (app.company.role === 'owner' || app.company.role === 'admin');
export const isOwner = () => app.company?.role === 'owner';
