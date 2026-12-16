import type { Journal, JournalLine } from './ledger.ts';

/** Supporting files belong only to the entry for which they were chosen (CD 74/2023, Arts. 2 and 4). */
export function journalDraft(date: string, entry?: Pick<Journal, 'memo' | 'reference' | 'lines'>) {
	const side = (amount: string) => (Number(amount) ? amount : '');
	const lines: JournalLine[] = entry
		? entry.lines.map((l) => ({ account: l.account, debit: side(l.debit), credit: side(l.credit), dims: { ...l.dims } }))
		: [{ account: '', debit: '', credit: '' }, { account: '', debit: '', credit: '' }];
	return { date, memo: entry?.memo ?? '', reference: entry?.reference ?? '', lines, attach: [] as File[] };
}
