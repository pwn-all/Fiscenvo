// The VAT return's section "From your previous app" (docs/TAX-FILING.md "The period you moved in"): the figures of the
// days before the cut-over, by company (a VAT group's return: each member that moved in the period).
import type { BoxFigure, Filing } from './types.ts';

/** The boxes it takes (the server's list): 2 and 7 are entered for the whole period as EmaraTax shows them. */
export const PREVIOUS_BOXES = ['1a', '1b', '1c', '1d', '1e', '1f', '1g', '3', '4', '5', '6', '9', '10'] as const;

/** By company: its figures and the days they are for. */
export type PreviousForm = Record<string, { from: string; to: string; none: boolean; boxes: Record<string, BoxFigure> }>;

/** The rows shown; `ecommerce`: each emirate's e-commerce supplies on a row of their own. */
export const previousRows = (ecommerce: boolean): string[] =>
	PREVIOUS_BOXES.flatMap((b) => (ecommerce && /^1[a-g]$/.test(b) ? [b, `${b}_online`] : [b]));

/** The form of a return: a company stored without boxes was confirmed to have none. What was entered for other days (another
 * cut-over) is asked for again. */
export function previousForm(f: Pick<Filing, 'previous_app' | 'previous_app_days'>): PreviousForm {
	return Object.fromEntries(
		(f.previous_app_days ?? []).map(({ company, from, to }) => {
			const entered = f.previous_app?.[company];
			const stored = entered?.from === from && entered.to === to ? entered.boxes : undefined;
			const boxes = Object.fromEntries(previousRows(true).map((b) => [b, { ...(stored?.[b] ?? { amount: '', vat: '' }) }]));
			return [company, { from, to, none: !!stored && !Object.keys(stored).length, boxes }];
		})
	);
}

/** What a save sends: the companies with figures, and those confirmed to have none; the others stay asked for. */
export function previousBody(form: PreviousForm, dec: (v: string) => string): Record<string, Record<string, BoxFigure>> {
	const out: Record<string, Record<string, BoxFigure>> = {};
	for (const [company, x] of Object.entries(form)) {
		const typed = Object.entries(x.boxes).filter(([, b]) => b.amount.trim() || b.vat.trim());
		if (x.none) out[company] = {};
		else if (typed.length) out[company] = Object.fromEntries(typed.map(([id, b]) => [id, { amount: dec(b.amount), vat: dec(b.vat) }]));
	}
	return out;
}

/** The days the form's figures are for, sent with them: the server refuses them once the cut-over is another. */
export const previousDays = (form: PreviousForm) => Object.entries(form).map(([company, { from, to }]) => ({ company, from, to }));
