import { ApiError, get, onUnauthorized } from './api';
import { t, tc } from './i18n/index.svelte';
import type { Company, Me } from './types';

export const app = $state<{ me: Me | null; company: Company | null; online: boolean }>({
	me: null,
	company: null,
	online: typeof navigator === 'undefined' ? true : navigator.onLine
});

onUnauthorized(() => {
	app.me = null;
	app.company = null;
});

export async function loadMe(): Promise<Me> {
	app.me = await get<Me>('/api/me');
	return app.me;
}

export type Toast = { id: number; kind: 'ok' | 'err'; text: string };
export const toasts = $state<Toast[]>([]);
let seq = 0;

export function toast(text: string, kind: Toast['kind'] = 'ok') {
	const id = ++seq;
	toasts.push({ id, kind, text });
	setTimeout(() => {
		const i = toasts.findIndex((x) => x.id === id);
		if (i >= 0) toasts.splice(i, 1);
	}, kind === 'err' ? 7000 : 3500);
}

/** Human message for any thrown error, translated by API error code. */
export function errorText(e: unknown): string {
	if (e instanceof ApiError) {
		const msg = tc('err', e.error);
		return msg === e.error ? e.message || t('err.unknown') : msg;
	}
	return t('err.unknown');
}

export function toastError(e: unknown) {
	toast(errorText(e), 'err');
}

/** Field errors from a 422, keyed by field path, translated. */
export function fieldErrors(e: unknown): Record<string, string> {
	return e instanceof ApiError ? e.fields : {};
}

export const canWrite = () => !!app.company && app.company.role !== 'viewer';
export const isAdmin = () => !!app.company && (app.company.role === 'owner' || app.company.role === 'admin');
export const isOwner = () => app.company?.role === 'owner';
