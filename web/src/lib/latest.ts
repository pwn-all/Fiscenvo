/**
 * Answers can arrive out of order: `const last = latest()` once per list, then `await last(get(…))` at each load. Every
 * load ends with the answer (or the error) of the question asked last, so a slower earlier one never replaces it.
 */
export function latest() {
	let newest: Promise<unknown>;
	return async <T>(question: Promise<T>): Promise<T> => {
		newest = question;
		for (;;) {
			const asked = newest as Promise<T>;
			const [answer] = await Promise.allSettled([asked]);
			if (asked !== newest) continue;
			if (answer.status === 'rejected') throw answer.reason;
			return answer.value;
		}
	};
}
