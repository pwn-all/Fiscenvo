// Mail providers offered in Settings → Email server. Picking one fills the server fields; "other"
// leaves them to the user. Checked 11 Dec 2026: Microsoft 365 blocks password sign-in over IMAP (since
// 2022) and switches it off by default for SMTP from the end of December 2026 (admins can allow it).
// shortcut: password sign-in only; add OAuth (XOAUTH2) when Microsoft 365 users need it.

export type Security = 'starttls' | 'tls';
export type MailPreset = {
	id: 'google' | 'microsoft' | 'zoho' | 'other';
	smtp?: { host: string; port: number; security: Security };
	/** `null`: the provider does not allow password sign-in over IMAP. */
	imap?: { host: string; port: number } | null;
};

export const MAIL_PRESETS: MailPreset[] = [
	{ id: 'google', smtp: { host: 'smtp.gmail.com', port: 587, security: 'starttls' }, imap: { host: 'imap.gmail.com', port: 993 } },
	{ id: 'microsoft', smtp: { host: 'smtp.office365.com', port: 587, security: 'starttls' }, imap: null },
	{ id: 'zoho', smtp: { host: 'smtppro.zoho.com', port: 465, security: 'tls' }, imap: { host: 'imappro.zoho.com', port: 993 } },
	{ id: 'other' }
];

const DOMAINS: Record<string, MailPreset['id']> = {
	'gmail.com': 'google',
	'office365.com': 'microsoft',
	'outlook.com': 'microsoft',
	'zoho.com': 'zoho',
	'zoho.eu': 'zoho',
	'zoho.in': 'zoho',
	'zoho.com.au': 'zoho'
};

/** The preset a saved host belongs to ("other" for anything else, `null` when nothing is saved). */
export function presetOf(host: string | undefined | null): MailPreset['id'] | null {
	const h = host?.trim().toLowerCase();
	if (!h) return null;
	const hit = Object.keys(DOMAINS).find((d) => h === d || h.endsWith(`.${d}`));
	return hit ? DOMAINS[hit] : 'other';
}

export const preset = (id: string) => MAIL_PRESETS.find((p) => p.id === id) ?? MAIL_PRESETS[MAIL_PRESETS.length - 1];
