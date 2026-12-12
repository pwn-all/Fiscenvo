// Screenshots for the FTA Tax Accounting Software answer pack (docs/fta/test-cases.md, "Screens").
// Signs in to a running Fiscenvo server and captures the screens the checklist and test cases refer to.
// No secrets live here: everything comes from the environment.
//
//   FTA_URL=https://demo.example FTA_EMAIL=… FTA_PASSWORD=… FTA_TOTP_SECRET=<base32> \
//   [FTA_COMPANY=<company id>] [FTA_OUT=./fta-screens] [FTA_PERIOD_FROM=2026-10-01 FTA_PERIOD_TO=2026-12-31] \
//   [FTA_VAT_START=2026-10-01] [FTA_LOCKED_FROM=2026-07-01 FTA_LOCKED_TO=2026-09-30] [FTA_INVOICE_ID=<id>] \
//   node scripts/fta-screens.mjs
//
// Playwright comes from `playwright` or the module path in PLAYWRIGHT_MODULE; CHROMIUM_PATH picks the browser.
import { createHmac } from 'node:crypto';
import { mkdirSync } from 'node:fs';
import path from 'node:path';

const env = process.env;
for (const k of ['FTA_URL', 'FTA_EMAIL', 'FTA_PASSWORD', 'FTA_TOTP_SECRET']) if (!env[k]) throw new Error(`${k} is required`);
const BASE = env.FTA_URL.replace(/\/+$/, '');
// Never against the local development or preview servers by accident.
if (['8080', '8106'].includes(new URL(BASE).port) && env.FTA_ALLOW_PORT !== '1') throw new Error('refusing ports 8080/8106 (set FTA_ALLOW_PORT=1 to override)');
const OUT = env.FTA_OUT || './fta-screens';
mkdirSync(OUT, { recursive: true });

// Default period: the current calendar quarter (UTC).
const now = new Date();
const q = Math.floor(now.getUTCMonth() / 3) * 3;
const iso = (d) => d.toISOString().slice(0, 10);
const FROM = env.FTA_PERIOD_FROM || iso(new Date(Date.UTC(now.getUTCFullYear(), q, 1)));
const TO = env.FTA_PERIOD_TO || iso(new Date(Date.UTC(now.getUTCFullYear(), q + 3, 0)));
const VAT_START = env.FTA_VAT_START || FROM;

/** RFC 6238 code for the step `at` (ms). */
function totp(b32, at) {
	const a = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ234567';
	let bits = '';
	for (const c of b32.replace(/[=\s]+/g, '').toUpperCase()) bits += a.indexOf(c).toString(2).padStart(5, '0');
	const key = Buffer.from(bits.match(/.{8}/g).map((b) => parseInt(b, 2)));
	const ctr = Buffer.alloc(8);
	ctr.writeBigUInt64BE(BigInt(Math.floor(at / 30000)));
	const h = createHmac('sha1', key).update(ctr).digest();
	const o = h[19] & 15;
	return String((h.readUInt32BE(o) & 0x7fffffff) % 1e6).padStart(6, '0');
}
// RFC 6238 test vector (SHA-1, T=59 s): the 8-digit code is 94287082, so the 6-digit one is 287082.
if (totp('GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ', 59000) !== '287082') throw new Error('totp self-check failed');

const pw = await import(env.PLAYWRIGHT_MODULE || 'playwright');
const { chromium } = pw.chromium ? pw : pw.default;
const browser = await chromium.launch(env.CHROMIUM_PATH ? { executablePath: env.CHROMIUM_PATH } : {});
const context = await browser.newContext({ viewport: { width: 1440, height: 1000 } });
const page = await context.newPage();
const problems = [];
const written = [];
page.on('console', (m) => m.type() === 'error' && problems.push(`console: ${m.text()}`));
page.on('pageerror', (e) => problems.push(`pageerror: ${e.message}`));
page.on('response', (r) => r.status() >= 400 && r.url().includes('/api/') && problems.push(`${r.status()} ${r.request().method()} ${r.url()}`));

const settle = async () => {
	await page.waitForLoadState('networkidle').catch(() => {});
	await page.waitForTimeout(600);
};
async function snap(name, { full = true } = {}) {
	const file = path.join(OUT, `${name}.png`);
	await page.screenshot({ path: file, fullPage: full });
	written.push(file);
}
async function shot(name, fn) {
	try {
		await fn();
	} catch (e) {
		problems.push(`${name}: ${e.message.split('\n')[0]}`);
	}
}
const open = async (url) => {
	await page.goto(BASE + url);
	await settle();
};

// --- Sign in: password, then the second factor ---------------------------------------------------------
await page.goto(`${BASE}/login`);
await page.fill('#email', env.FTA_EMAIL);
await page.fill('#password', env.FTA_PASSWORD);
await page.keyboard.press('Enter');
await page.waitForSelector('#totp');
await snap('01-login-second-factor');
// The server takes each step once: skip the last seconds of a step so the code is still fresh when it arrives.
if (Date.now() % 30000 > 27000) await page.waitForTimeout(30000 - (Date.now() % 30000) + 500);
await page.fill('#totp', totp(env.FTA_TOTP_SECRET, Date.now()));
await page.keyboard.press('Enter');
await page.waitForURL(/\/c\/[^/]+/, { timeout: 20000 });
const CID = env.FTA_COMPANY || new URL(page.url()).pathname.split('/')[2];
const c = `/c/${CID}`;
await settle();

const faf = () => page.locator('section.card', { has: page.locator('#faf-from') });
async function fafCheck() {
	await page.fill('#faf-from', FROM);
	await page.fill('#faf-to', TO);
	await faf().locator('.end-items > button.btn:not(.primary)').click();
	await faf().locator('[role=status]').waitFor({ timeout: 30000 });
	await settle();
}
async function expensesIn(from, to) {
	await open(`${c}/expenses`);
	await page.fill('#exp-from', from);
	await page.fill('#exp-to', to);
	await page.locator('form:has(#exp-from) button[type=submit]').click();
	await settle();
}
async function firstExpense() {
	await page.locator('ul.list .list-item').first().click();
	await page.locator('dialog[open]').waitFor();
	await settle();
}
let invoiceUrl = env.FTA_INVOICE_ID ? `${c}/invoices/${env.FTA_INVOICE_ID}` : null;

await shot('02-settings-security', async () => (await open(`${c}/settings?tab=security`), await snap('02-settings-security')));
await shot('03-team-roles-and-audit-log', async () => (await open(`${c}/team`), await snap('03-team-roles-and-audit-log')));
await shot('04-company-profile', async () => (await open(`${c}/settings?tab=company`), await snap('04-company-profile')));
await shot('05-tax-settings', async () => (await open(`${c}/settings?tab=tax`), await snap('05-tax-settings')));
await shot('06-invoices', async () => {
	await open(`${c}/invoices`);
	await snap('06-invoices');
	if (!invoiceUrl) {
		const hrefs = await page.locator('a[href*="/invoices/"]').evaluateAll((as) => as.map((a) => a.getAttribute('href')));
		invoiceUrl = hrefs.find((h) => /\/invoices\/[0-9a-f-]{36}$/.test(h)) ?? null;
	}
});
await shot('07-invoice-detail', async () => {
	if (!invoiceUrl) throw new Error('no invoice found (set FTA_INVOICE_ID)');
	await open(invoiceUrl);
	await snap('07-invoice-detail');
});
await shot('08-invoice-new-incomplete', async () => {
	await open(`${c}/invoices/new`);
	await page.locator('form.editor button[type=submit]').click();
	await page.locator('form.editor .err').first().waitFor({ timeout: 10000 });
	await snap('08-invoice-new-incomplete');
});
await shot('09-expenses', async () => (await expensesIn(FROM, TO), await snap('09-expenses')));
await shot('10-expense-history', async () => (await firstExpense(), await snap('10-expense-history', { full: false })));
if (env.FTA_LOCKED_FROM && env.FTA_LOCKED_TO) {
	await shot('11-expense-locked', async () => {
		await expensesIn(env.FTA_LOCKED_FROM, env.FTA_LOCKED_TO);
		await firstExpense();
		await snap('11-expense-locked', { full: false });
	});
}
await shot('12-tax-returns', async () => (await open(`${c}/tax`), await snap('12-tax-returns')));
await shot('13-vat-return', async () => (await open(`${c}/tax/vat/${VAT_START}`), await snap('13-vat-return')));
await shot('14-faf-check', async () => {
	await open(`${c}/tax`);
	await fafCheck();
	await faf().scrollIntoViewIfNeeded();
	await snap('14-faf-check');
});
await shot('15-faf-excise', async () => {
	const tab = faf().locator('[role=tab]').nth(1);
	if (!(await tab.count())) return; // not registered for excise: no Excise FAF
	await tab.click();
	await fafCheck();
	await snap('15-faf-excise');
});
await shot('16-journal', async () => (await open(`${c}/accounting?tab=journal`), await snap('16-journal')));
await shot('17-reports', async () => (await open(`${c}/accounting?tab=reports`), await snap('17-reports')));
await shot('18-backup-restore', async () => (await open(`${c}/settings?tab=data`), await snap('18-backup-restore')));
await shot('19-about-build', async () => {
	await open(`${c}/settings?tab=preferences`);
	await page.locator('#about-title').scrollIntoViewIfNeeded();
	await snap('19-about-build');
});

// --- Arabic (right to left) in the same signed-in tab: the session is bound to this browser's device key ---
await page.evaluate(() => localStorage.setItem('locale', 'ar'));
await shot('20-invoice-detail-ar', async () => {
	if (!invoiceUrl) throw new Error('no invoice found (set FTA_INVOICE_ID)');
	await open(invoiceUrl);
	await snap('20-invoice-detail-ar');
});
await shot('21-tax-ar', async () => (await open(`${c}/tax`), await snap('21-tax-ar')));
await shot('22-mobile-invoice-ar', async () => {
	if (!invoiceUrl) throw new Error('no invoice found (set FTA_INVOICE_ID)');
	await page.setViewportSize({ width: 390, height: 844 });
	await open(invoiceUrl);
	await snap('22-mobile-invoice-ar');
});
await page.evaluate(() => localStorage.setItem('locale', 'en'));

await browser.close();
console.log(`Written (${written.length}):\n${written.join('\n')}`);
console.log(problems.length ? `Problems:\n${problems.join('\n')}` : 'No console or API problems.');
