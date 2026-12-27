// The six boxes of a one-time code (components/CodeInput.svelte). Plain TypeScript for the self-checks. The boxes
// are an array, so clearing one in the middle leaves it empty instead of shifting the digits after it. They read
// left to right in Arabic too (the group is dir="ltr"), so ArrowLeft is always the box before.
import { normalizeDigits } from './calc.ts';

export const CODE_LENGTH = 6;
export type Boxes = { boxes: string[]; focus: number };

/** The digits of what was typed, pasted or filled in by the device; Arabic-Indic digits read as 0–9. */
export const codeDigits = (text: string): string[] => [...normalizeDigits(text).replace(/\D/g, '')];

export const complete = (boxes: string[]) => boxes.length === CODE_LENGTH && boxes.every((d) => /^\d$/.test(d));

/** Text entered in box `at`: a digit fills it and moves on; several (a paste, the code the device offers) fill the
 * boxes from there, and a whole code fills all six whichever box it lands in. Anything else changes nothing. */
export function enter(boxes: string[], at: number, text: string): Boxes {
	const digits = codeDigits(text);
	if (!digits.length) return { boxes, focus: at };
	const from = digits.length >= CODE_LENGTH ? 0 : at;
	const next = [...boxes];
	digits.slice(0, CODE_LENGTH - from).forEach((d, i) => (next[from + i] = d));
	return { boxes: next, focus: Math.min(from + digits.length, CODE_LENGTH - 1) };
}

/** A key in box `at`: Backspace clears it, or the box before when it is empty, and stays on the cleared box;
 * Delete clears it; the arrows, Home and End move. Null: not ours (typing goes through `enter`). */
export function press(boxes: string[], at: number, key: string): Boxes | null {
	const clear = (i: number): Boxes => ({ boxes: boxes.map((d, j) => (j === i ? '' : d)), focus: i });
	const last = CODE_LENGTH - 1;
	switch (key) {
		case 'Backspace':
			return clear(boxes[at] ? at : Math.max(at - 1, 0));
		case 'Delete':
			return clear(at);
		case 'ArrowLeft':
			return { boxes, focus: Math.max(at - 1, 0) };
		case 'ArrowRight':
			return { boxes, focus: Math.min(at + 1, last) };
		case 'Home':
			return { boxes, focus: 0 };
		case 'End':
			return { boxes, focus: last };
		default:
			return null;
	}
}
