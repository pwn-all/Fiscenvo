// Tracking dimensions (B115, docs/DIMENSIONS.md): a company's own ways to cut its books (branch, cost centre,
// department), each with values. A line names a value of each, or shares itself between values of one by percent.
import { get } from '#lib/api.ts';

export type DimValue = { id: string; name: string; archived?: boolean };
export type Dimension = { id: string; name: string; values: DimValue[]; required_on?: string[]; archived?: boolean; updated_at?: string };
/** Value id → share in percent ("100" for one value). */
export type Dims = Record<string, string>;

export const KINDS = ['sales', 'purchases', 'journals', 'bank'] as const;

const cache = new Map<string, Promise<Dimension[]>>();

/** The company's dimensions, loaded once per company (`fresh` after they change). None when they cannot be loaded, asked
 * for again the next time. */
export function dimensionsOf(cid: string, fresh = false): Promise<Dimension[]> {
	if (fresh || !cache.has(cid)) cache.set(cid, get<Dimension[]>(`/api/companies/${cid}/dimensions`).catch(() => (cache.delete(cid), [])));
	return cache.get(cid)!;
}

/** The values of `d` a line names. */
export function namedIn(d: Dimension, dims: Dims | undefined): string[] {
	return Object.keys(dims ?? {}).filter((k) => d.values.some((v) => v.id === k));
}

/** `dims` with `d`'s values replaced by `shares` (none: the dimension left out). */
export function withShares(d: Dimension, dims: Dims | undefined, shares: Dims): Dims {
	const out: Dims = {};
	for (const [k, v] of Object.entries(dims ?? {})) if (!d.values.some((x) => x.id === k)) out[k] = v;
	return { ...out, ...shares };
}

/** "Dubai 60% · Abu Dhabi 40%" for a split, the value's name for one value. */
export function sharesLabel(d: Dimension, dims: Dims | undefined): string {
	const named = namedIn(d, dims);
	const name = (id: string) => d.values.find((v) => v.id === id)?.name ?? '';
	return named.length === 1 ? name(named[0]) : named.map((id) => `${name(id)} ${Number(dims![id])}%`).join(' · ');
}
