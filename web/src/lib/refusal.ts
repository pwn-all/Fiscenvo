// A form in a modal refused with field errors (a 422 with `fields`): the modal lists them at its top and moves to the
// first one (Modal.svelte) instead of a toast. Plain TypeScript for the self-checks.

/** `field`: the server's name of the field the control shows (`data-field`), where its id does not say it. */
export type Problem = { id: string; label: string; message: string; field?: string };

/** A refusal naming fields (ApiError `fields`, from a 422): an open modal shows it, not a toast. */
export const namesFields = (e: unknown): boolean => !!e && typeof e === 'object' && Object.keys((e as { fields?: object }).fields ?? {}).length > 0;

type Node = { textContent: string | null; classList?: { contains(name: string): boolean } };
type Control = Node & { id: string; getAttribute(name: string): string | null };
type Root = {
	querySelectorAll(selector: string): Iterable<Control>;
	querySelector(selector: string): (Node & { childNodes?: Iterable<Node> }) | null;
};

const words = (s: string | null | undefined) => (s ?? '').replace(/\s+/g, ' ').trim();

/** The invalid controls under `root` in page order, once each: Field, Picker, CountrySelect… mark them aria-invalid,
 * label them with `label[for]` (its "(optional)" left out) or aria-label, give the message the id `<id>-err` and the
 * field's server name `data-field`. */
export function problemsIn(root: Root): Problem[] {
	const out: Problem[] = [];
	for (const el of root.querySelectorAll('[aria-invalid="true"][id]')) {
		if (out.some((p) => p.id === el.id)) continue;
		const label = root.querySelector(`label[for="${el.id}"]`);
		const named = label ? [...(label.childNodes ?? [label])].filter((n) => !n.classList?.contains('opt')).map((n) => n.textContent).join('') : el.getAttribute('aria-label');
		const field = el.getAttribute('data-field');
		out.push({ id: el.id, label: words(named), message: words(root.querySelector(`[id="${el.id}-err"]`)?.textContent), ...(field ? { field } : {}) });
	}
	return out;
}

/** Lower-case words of a field name or control id (`air_ticket.every_months`, `emp-ticket-every`). */
const parts = (s: string) => s.toLowerCase().split(/[^a-z]+/).filter((w) => w.length > 1);

/** How many words of a refused field's name the control's id carries: a whole word counts twice an abbreviated one
 * (`desc` of `description`), so a form's prefix (`ba-` of `ba-name`) never ties with a word (`name` over `bank`). */
function likeness(name: string, id: string): number {
	const ids = parts(id);
	return parts(name).reduce((n, w) => n + (ids.includes(w) ? 2 : ids.some((x) => x.startsWith(w) || w.startsWith(x)) ? 1 : 0), 0);
}

/** The refused fields no control here shows (a hidden section, a field not rendered): by their name, after the shown
 * ones. Each shown problem accounts for one refused field: the one it names (`data-field`), first; else the one with
 * its message whose name its id carries most (`emp-name` shows `name`, not `air_ticket.every_months`), so a hidden
 * field refused for the same reason is still listed and a shown one is not listed twice. */
export function hiddenProblems(fields: Record<string, string>, shown: Problem[], message: (code: string) => string): Problem[] {
	const left = Object.entries(fields).map(([name, code]) => ({ name, message: words(message(code)) }));
	const rest: Problem[] = [];
	for (const p of shown) {
		const i = p.field ? left.findIndex((f) => f.name === p.field) : -1;
		if (i >= 0) left.splice(i, 1);
		else rest.push(p);
	}
	for (const p of rest) {
		const same = left.filter((f) => f.message === p.message);
		const best = same.reduce<(typeof same)[number] | undefined>((b, f) => (!b || likeness(f.name, p.id) > likeness(b.name, p.id) ? f : b), undefined);
		if (best) left.splice(left.indexOf(best), 1);
	}
	return left.map((f) => ({ id: '', label: f.name.split('.').map((s) => (/^\d+$/.test(s) ? String(Number(s) + 1) : s.replace(/_/g, ' '))).join(' › '), message: f.message }));
}
