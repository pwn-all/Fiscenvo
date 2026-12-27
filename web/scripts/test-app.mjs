// Stands in for SvelteKit's `$app/navigation` and `$app/state`, and for Svelte's `onDestroy`, in the tests of src/lib (test-hooks.mjs).
/** Every navigation asked for, in order: `[url, options]`. */
export const visits = [];
export const goto = async (url, options) => void visits.push([url, options]);
/** What was asked to run before a page is left, in order. */
export const guards = [];
/** What was asked to run after a page was opened, in order. */
export const arrivals = [];
export const beforeNavigate = (guard) => void guards.push(guard);
export const afterNavigate = (run) => void arrivals.push(run);
export const onDestroy = () => {};
export const page = { url: new URL('https://app.test/') };
