// A document date with a wrong year ("2062", "2016") takes the document out of the period it belongs to: every form that
// saves one asks first.
import { ask } from './dialog.svelte.ts';
import { unlikelyDate } from './dates.ts';
import { date } from './format.ts';
import { t } from './i18n/index.svelte.ts';

/** Dates someone said are right: asked once while the app is open. */
const agreed = new Set<string>();

/** Whether to save a document of this day; `stored` is the date it was opened with, which needs no question. */
export async function dateIsRight(day: string | null | undefined, stored?: string | null): Promise<boolean> {
	if (!day || day === stored || agreed.has(day) || !unlikelyDate(day)) return true;
	if (!(await ask({ title: t('form.date_title', { date: date(day) }), body: t('form.date_body'), confirm: t('form.date_yes') }))) return false;
	agreed.add(day);
	return true;
}
