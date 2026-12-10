// Safe rendering of assistant replies: plain text with line breaks and **bold**, no HTML.
export type Segment = { text: string; bold: boolean };

/** Splits text into lines of segments; `**…**` marks bold. An unmatched `**` stays literal. */
export function formatMessage(text: string): Segment[][] {
	return text.split(/\r?\n/).map((line) => {
		const out: Segment[] = [];
		const re = /\*\*(.+?)\*\*/g;
		let last = 0;
		for (const m of line.matchAll(re)) {
			if (m.index! > last) out.push({ text: line.slice(last, m.index), bold: false });
			out.push({ text: m[1], bold: true });
			last = m.index! + m[0].length;
		}
		if (last < line.length) out.push({ text: line.slice(last), bold: false });
		return out;
	});
}

/** Text worth reading aloud: no markdown markers, at most ~1,500 characters. */
export function speakable(markdown: string): string {
	const plain = markdown
		.replace(/\*\*|__|`/g, '')
		.replace(/^\s*[-*•]\s+/gm, '')
		.replace(/\[([^\]]+)\]\([^)]+\)/g, '$1')
		.replace(/\s+/g, ' ')
		.trim();
	if (plain.length <= 1500) return plain;
	const cut = plain.slice(0, 1500);
	return cut.slice(0, Math.max(cut.lastIndexOf('. '), 1000) + 1);
}
