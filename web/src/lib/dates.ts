/** The UAE calendar day (UTC+4), whatever the browser's time zone: the server validates and books every date by it, so
 * every date a form defaults to or is limited by is this day (`format.ts` `today`). */
export function uaeToday(now = new Date()): string {
	return new Intl.DateTimeFormat('en-CA', { timeZone: 'Asia/Dubai' }).format(now);
}
