/** The UAE Dirham sign (U+20C3, Unicode 18.0; the Central Bank's symbol since March 2025). */
export const DIRHAM = '⃃';

/** An AED amount with the Dirham sign left of it, never with "AED" (CBUAE guidelines); an isolate keeps the sign left of
 * the number in Arabic text too. Display only. */
export function withDirham(n: number, locale: string, maxDp = 2): string {
	const digits = new Intl.NumberFormat(locale, { minimumFractionDigits: 2, maximumFractionDigits: maxDp }).format(Math.abs(n));
	return `⁦${n < 0 ? '-' : ''}${DIRHAM} ${digits}⁩`;
}
