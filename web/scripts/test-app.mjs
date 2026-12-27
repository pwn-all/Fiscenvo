// Stands in for SvelteKit's `$app/navigation` and `$app/state` in the tests of src/lib (test-hooks.mjs).
/** Every navigation asked for, in order: `[url, options]`. */
export const visits = [];
export const goto = async (url, options) => void visits.push([url, options]);
export const page = { url: new URL('https://app.test/') };
