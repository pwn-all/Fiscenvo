/** UAE calendar day used by the server for payment dates, regardless of the browser's time zone. */
export function uaeToday(now = new Date()): string {
	return new Intl.DateTimeFormat('en-CA', { timeZone: 'Asia/Dubai' }).format(now);
}
