// Chart scale helpers, kept out of the components so `npm test` covers them.

/** Round tick values covering [lo, hi] (lo ≤ 0 ≤ hi) in about four steps; 0 is always one of them. */
export function niceTicks(lo: number, hi: number): number[] {
	if (hi <= lo) return [0];
	const raw = (hi - lo) / 4;
	const mag = 10 ** Math.floor(Math.log10(raw));
	const step = ([1, 2, 2.5, 5, 10].find((m) => m * mag >= raw) ?? 10) * mag;
	const first = Math.floor(lo / step);
	return Array.from({ length: Math.ceil(hi / step) - first + 1 }, (_, i) => (first + i) * step);
}
