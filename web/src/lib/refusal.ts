// A form in a modal refused with field errors (a 422 with `fields`): the modal lists them at its top and moves to the
// first one (Modal.svelte) instead of a toast. Plain TypeScript for the self-checks.

export type Problem = { id: string; label: string; message: string };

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
 * label them with `label[for]` (its "(optional)" left out) or aria-label, and give the message the id `<id>-err`. */
export function problemsIn(root: Root): Problem[] {
	const out: Problem[] = [];
	for (const el of root.querySelectorAll('[aria-invalid="true"][id]')) {
		if (out.some((p) => p.id === el.id)) continue;
		const label = root.querySelector(`label[for="${el.id}"]`);
		const named = label ? [...(label.childNodes ?? [label])].filter((n) => !n.classList?.contains('opt')).map((n) => n.textContent).join('') : el.getAttribute('aria-label');
		out.push({ id: el.id, label: words(named), message: words(root.querySelector(`[id="${el.id}-err"]`)?.textContent) });
	}
	return out;
}

/** Lower-case words of a field name or control id (`air_ticket.every_months`, `emp-ticket-every`). */
const parts = (s: string) => s.toLowerCase().split(/[^a-z]+/).filter((w) => w.length > 1);

/** How many words of a refused field's name the control's id carries, one abbreviated (`desc` of `description`). */
function likeness(name: string, id: string): number {
	const ids = parts(id);
	return parts(name).filter((w) => ids.some((x) => x.startsWith(w) || w.startsWith(x))).length;
}

/** The refused fields no control here shows (a hidden section, a field not rendered): by their name, after the shown
 * ones. Each shown problem accounts for one refused field with its message: the one whose name its id carries most
 * (`emp-name` shows `name`, not `air_ticket.every_months`), so a hidden field refused for the same reason is still
 * listed and a shown one is not listed twice. */
export function hiddenProblems(fields: Record<string, string>, shown: Problem[], message: (code: string) => string): Problem[] {
	const left = Object.entries(fields).map(([name, code]) => ({ name, message: words(message(code)) }));
	for (const p of shown) {
		const same = left.filter((f) => f.message === p.message);
		const best = same.reduce<(typeof same)[number] | undefined>((b, f) => (!b || likeness(f.name, p.id) > likeness(b.name, p.id) ? f : b), undefined);
		if (best) left.splice(left.indexOf(best), 1);
	}
	return left.map((f) => ({ id: '', label: f.name.split('.').map((s) => s.replace(/_/g, ' ')).join(' › '), message: f.message }));
}
