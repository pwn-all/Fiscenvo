// Quick search ("go to") over the destinations a member reaches: labels in the current language, English as keywords.

/** Case-, diacritic- and Arabic-letter-form-insensitive text (أ إ آ → ا through their marks, ى → ي, ة → ه, no tatweel). */
export const fold = (s: string) =>
	s.normalize('NFD').replace(/[\p{M}ـ]/gu, '').replace(/ى/g, 'ي').replace(/ة/g, 'ه').toLowerCase().trim();

const words = (s: string) => s.split(/[^\p{L}\p{N}]+/u).filter(Boolean);

/** How well `q` (folded) fits `text`: 0 starts it, 1 every query word starts one of its words, 2 inside it, null not at all. */
function rank(text: string, q: string): number | null {
	const s = fold(text);
	if (s.startsWith(q)) return 0;
	const ws = words(s);
	const qs = words(q);
	if (qs.length && qs.every((w) => ws.some((x) => x.startsWith(w)))) return 1;
	return s.includes(q) ? 2 : null;
}

/** The items matching `query`, prefix matches first, the label before the English keywords; ties keep their order. */
export function search<T extends { label: string; en?: string }>(items: T[], query: string): T[] {
	const q = fold(query);
	if (!q) return items;
	return items
		.map((item, i) => {
			const own = rank(item.label, q);
			const en = item.en ? rank(item.en, q) : null;
			const score = Math.min(own === null ? Infinity : own * 2, en === null ? Infinity : en * 2 + 1);
			return { item, i, score };
		})
		.filter((x) => x.score !== Infinity)
		.sort((a, b) => a.score - b.score || a.i - b.i)
		.map((x) => x.item);
}
