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

/** The refused fields no control here shows (a hidden section, a field not rendered): by their name, after the shown
 * ones. A field counts as shown while a shown problem carries its message. */
export function hiddenProblems(fields: Record<string, string>, shown: Problem[], message: (code: string) => string): Problem[] {
	const left = shown.map((p) => p.message);
	const out: Problem[] = [];
	for (const [name, code] of Object.entries(fields)) {
		const m = words(message(code));
		const i = left.indexOf(m);
		if (i >= 0) left.splice(i, 1);
		else out.push({ id: '', label: name.split('.').map((s) => s.replace(/_/g, ' ')).join(' › '), message: m });
	}
	return out;
}
