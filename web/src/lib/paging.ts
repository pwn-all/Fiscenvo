// Client-side paging for short lists (e.g. the 100 most recent audit events).
export type PageInfo = { page: number; pages: number; start: number; end: number };

/** Clamps `page` (1-based) and returns the slice bounds `[start, end)`. */
export function paginate(total: number, page: number, size: number): PageInfo {
	const pages = Math.max(1, Math.ceil(total / size));
	const p = Math.min(Math.max(1, Math.floor(page) || 1), pages);
	const start = (p - 1) * size;
	return { page: p, pages, start, end: Math.min(start + size, total) };
}

/** Compact pager: first, last and up to `around` neighbours of the current page, gaps as null. */
export function pageWindow(page: number, pages: number, around = 1): (number | null)[] {
	const keep = new Set([1, pages]);
	for (let i = page - around; i <= page + around; i++) if (i >= 1 && i <= pages) keep.add(i);
	const out: (number | null)[] = [];
	let prev = 0;
	for (const n of [...keep].sort((a, b) => a - b)) {
		if (n - prev > 1) out.push(null);
		out.push(n);
		prev = n;
	}
	return out;
}
