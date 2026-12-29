// What every suite shares: a browser context of its own with its problems watched, sign-up as a person does it, the signed
// API for seeding, and small helpers to fill, press and read a screen.
import assert from 'node:assert/strict';
import { createHmac } from 'node:crypto';
import { appendFileSync, mkdirSync } from 'node:fs';
import { after, test as nodeTest } from 'node:test';
import { chromium } from 'playwright-core';
import * as coverage from './coverage.mjs';

export { assert };
export const BASE = process.env.E2E_URL;
/** How long a step may take before it counts as failed: generous, a busy machine is not a defect. */
const PATIENCE = Number(process.env.E2E_TIMEOUT || 30_000);
export const PASSWORD = 'correct horse battery staple';
const SHOTS = process.env.E2E_SHOTS;

const browser = await chromium.connect(process.env.E2E_BROWSER);
// The limits per address count apart: a suite takes an address of its own, one more per person.
let host = 0;
const net = `10.${process.pid >> 8 & 255}.${process.pid & 255}`;

let where = 'start';
const problems = [];
const pages = new Set();
/** Refusals a test provokes on purpose, by status and path: `expected(/409 .*\/issue/)`. */
let allowed = [];
export const expected = (...patterns) => allowed.push(...patterns);

export async function open(options = {}) {
	const ctx = await browser.newContext({
		viewport: { width: 1440, height: 1000 }, locale: 'en-US', timezoneId: 'Asia/Dubai', acceptDownloads: true, serviceWorkers: 'block',
		extraHTTPHeaders: { 'X-Forwarded-For': `${net}.${++host}` }, permissions: ['clipboard-read', 'clipboard-write'], baseURL: BASE, ...options
	});
	await ctx.addInitScript(() => {
		try {
			if (!localStorage.getItem('locale')) localStorage.setItem('locale', 'en');
		} catch {
			// a sandboxed frame has no storage
		}
	});
	// What the page still waits for, for `settle`: a request whose key is read and that is signed (device.ts), one on its way,
	// or its answer being read; a dialog to tell that it closed, and a change of pages to begin. Those two come with a later
	// frame, which takes long where the processor draws for every page.
	await ctx.addInitScript(() => {
		window.waiting = 0;
		const over = () => setTimeout(() => window.waiting--);
		const count = (of, names, until = (result) => result) => {
			for (const name of names) {
				const real = of?.[name];
				if (!real) continue; // an empty page has no SubtleCrypto
				of[name] = function (...given) {
					window.waiting++;
					const result = real.apply(this, given);
					until(result).then(over, over);
					return result;
				};
			}
		};
		count(window, ['fetch']);
		count(Response.prototype, ['json', 'text', 'blob', 'arrayBuffer']);
		count(window.SubtleCrypto?.prototype, ['digest', 'sign']);
		const answered = (request) => new Promise((done) => (request.addEventListener('success', done), request.addEventListener('error', done)));
		count(IDBFactory.prototype, ['open'], answered);
		count(IDBObjectStore.prototype, ['get', 'put', 'delete'], answered);
		count(Document.prototype, ['startViewTransition'], (change) => change.updateCallbackDone);
		const { close } = HTMLDialogElement.prototype;
		HTMLDialogElement.prototype.close = function (...given) {
			if (this.open) {
				window.waiting++;
				this.addEventListener('close', over, { once: true });
			}
			return close.apply(this, given);
		};
	});
	ctx.on('page', async (page) => {
		watch(page);
		// A window it opens would leave the page behind it, where the browser draws once a second.
		await (await page.opener())?.bringToFront().catch(() => {});
	});
	// Nothing leaves the machine: a page elsewhere (WhatsApp, a consent page) is an empty one.
	await ctx.route(/^https?:\/\/(?!localhost\b)/, (route) => route.fulfill({ contentType: 'text/html', body: '<title>Elsewhere</title>' }));
	if (process.env.E2E_COVERAGE) {
		// A page that leaves for another document waits until what it ran is kept: the counters go with it.
		await ctx.exposeBinding('keepCoverage', ({ page }) => keep(page).catch(() => {}));
		await ctx.addInitScript(() => {
			let kept = window !== top;
			window.navigation?.addEventListener('navigate', (e) => {
				if (kept || !e.cancelable || e.destination.sameDocument || e.downloadRequest !== null || e.formData) return;
				e.preventDefault();
				const { url } = e.destination;
				window.keepCoverage().then(() => {
					kept = true;
					if (e.navigationType === 'reload') location.reload();
					else location[e.navigationType === 'replace' ? 'replace' : 'assign'](url);
				});
			});
		});
	}
	// The rates service asks the Central Bank of the UAE: its answer is a fixed one here.
	await ctx.route(/\/api\/companies\/[^/]+\/fx\?/, (route) => {
		const q = new URL(route.request().url()).searchParams;
		const [date, vat] = [q.get('date') ?? day(), q.get('purpose') === 'vat'];
		const rate = { USD: '3.6725', EUR: '4.012', GBP: '4.65' }[q.get('currency')];
		return route.fulfill(rate ? { json: { provider: 'cbuae', short: 'CBUAE', rate, rate_date: date, date, vat } } : { status: 404, json: { error: 'fx_unavailable', message: 'No rate' } });
	});
	const page = await ctx.newPage();
	await page.ready;
	return page;
}

function watch(page) {
	pages.add(page);
	page.setDefaultTimeout(PATIENCE);
	page.pending = new Set();
	const bad = (what) => problems.push(`${where}: ${what}`);
	page.on('console', (m) => m.type() === 'error' && !/Failed to load resource/.test(m.text()) && bad(`console: ${m.text()}`));
	page.on('pageerror', (e) => bad(`page error: ${e.name} ${e.message} ${e.stack ?? ''}`));
	page.on('request', (r) => r.url().startsWith(BASE) && page.pending.add(r)); // not the parts of a PDF viewer
	page.on('response', (r) => page.pending.delete(r.request())); // a body nobody reads never finishes
	page.on('requestfailed', (r) => page.pending.delete(r));
	page.on('framenavigated', (f) => f === page.mainFrame() && page.pending.clear());
	page.on('response', (r) => {
		const line = `${r.status()} ${r.request().method()} ${r.url().replace(BASE, '')}`;
		if (process.env.E2E_REFUSALS && r.status() >= 400) console.log(`  [${where}] ${line}`);
		if (r.status() >= 500 && !allowed.some((p) => p.test(line))) bad(line);
	});
	if (process.env.E2E_SLOW)
		page.context().newCDPSession(page).then((cdp) => cdp.send('Emulation.setCPUThrottlingRate', { rate: Number(process.env.E2E_SLOW) })).catch(() => {});
	if (process.env.E2E_COVERAGE)
		page.ready = page.context().newCDPSession(page).then(async (cdp) => {
			page.cdp = cdp;
			await cdp.send('Profiler.enable');
			await cdp.send('Profiler.startPreciseCoverage', { callCount: true, detailed: true });
		}).catch((e) => {
			if (!page.isClosed()) throw e; // a window that was gone before it was ready
		});
}

/** Keeps what the page ran so far: a navigation drops its counters. */
export async function keep(page) {
	if (!page.cdp || page.isClosed()) return;
	coverage.add((await page.cdp.send('Profiler.takePreciseCoverage')).result);
}

after(async () => {
	for (const page of pages) await keep(page).catch(() => {});
	if (process.env.E2E_COVERAGE) coverage.save(process.env.E2E_COVERAGE);
	await Promise.all(browser.contexts().map((c) => c.close()));
	await browser.close();
});

/** A test that also fails on a console error, a page error or a 5xx answer of any page while it ran. */
export function test(name, fn) {
	nodeTest(name, { timeout: 600_000 }, async (t) => {
		where = name;
		problems.length = 0;
		allowed = [];
		try {
			await fn(t);
			// What was sent last is answered here, not while the next test runs.
			for (const page of pages) for (const end = Date.now() + 5000; page.pending?.size && !page.isClosed() && Date.now() < end; ) await page.waitForTimeout(30);
			assert.deepEqual(problems, []);
		} catch (e) {
			if (SHOTS) {
				// What failed, where and what the page said, next to its pictures.
				mkdirSync(SHOTS, { recursive: true });
				appendFileSync(`${SHOTS}/failures.txt`, `${name}\n  ${String(e.message).slice(0, 700).replace(/\n/g, '\n  ')}\n  ${(e.stack ?? '').split('\n').filter((l) => /test\.mjs/.test(l)).join('\n  ')}\n${problems.map((x) => `  ${x.slice(0, 400)}\n`).join('')}`);
				for (const page of pages)
					if (!page.isClosed()) {
						const said = await page.locator('[role=alert]:visible, .err:visible, .toast:visible').allInnerTexts().catch(() => []);
						appendFileSync(`${SHOTS}/failures.txt`, `  ${page.url().replace(BASE, '')} says: ${said.join(' | ').slice(0, 400)}\n`);
					}
				let i = 0;
				for (const page of pages) if (!page.isClosed()) await page.screenshot({ path: `${SHOTS}/${name.replace(/\W+/g, '-').slice(0, 60)}-${i++}.png` }).catch(() => {});
			}
			throw e;
		}
	});
}

/** Waits until nothing is on the way from the server and the page had a moment to draw it. */
export async function settle(page, quiet = 150) {
	const start = Date.now();
	let last = [];
	for (let calm = start; Date.now() - start < PATIENCE; await page.waitForTimeout(30)) {
		if (page.pending.size) [calm, last] = [Date.now(), [...page.pending]];
		else if (Date.now() - calm > quiet) {
			// Quiet on the wire; on a busy machine the page may still have to draw it, and ask for more.
			const waiting = await page.evaluate(() => new Promise((done) => requestIdleCallback(() => done(window.waiting), { timeout: 1000 }))).catch(() => 0);
			if (!waiting && !page.pending.size) break;
		}
	}
	if (process.env.E2E_TRACE && Date.now() - start > 900) console.log(`  ${Date.now() - start} ms for ${last.map((r) => `${r.method()} ${r.url()}`).join(', ')}`);
}

export async function go(page, path) {
	await keep(page);
	const url = path.startsWith('http') ? path : BASE + path;
	if (url.includes('#') && url.split('#')[0] === page.url().split('#')[0]) await page.goto('about:blank'); // another fragment alone loads nothing
	await page.goto(url, { waitUntil: 'load' });
	await page.locator('h1:visible, h2:visible, main:visible').first().waitFor({ timeout: 10_000 }).catch(() => {});
	await settle(page);
}

export function totp(b32) {
	const bits = [...b32.replace(/\s/g, '')].map((c) => 'ABCDEFGHIJKLMNOPQRSTUVWXYZ234567'.indexOf(c).toString(2).padStart(5, '0')).join('');
	const counter = Buffer.alloc(8);
	counter.writeBigUInt64BE(BigInt(Math.floor(Date.now() / 30000)));
	const h = createHmac('sha1', Buffer.from(bits.match(/.{8}/g).map((b) => parseInt(b, 2)))).update(counter).digest();
	return String((h.readUInt32BE(h[19] & 15) & 0x7fffffff) % 1e6).padStart(6, '0');
}
const used = new Map();
/** A code nobody used yet, and not in its last seconds: it would expire on the way. */
export const freshCode = async (secret) => {
	const step = () => Math.floor(Date.now() / 30000);
	const left = () => 30000 - (Date.now() % 30000);
	if (used.get(secret) === step() || left() < 4000) await new Promise((r) => setTimeout(r, left() + 200));
	used.set(secret, step());
	return totp(secret);
};

/** The first match of `pattern` in a letter to this address. */
export async function mail(to, pattern) {
	for (const end = Date.now() + PATIENCE; Date.now() < end; ) {
		const list = await (await fetch(`${process.env.E2E_MAIL_URL}/api/v1/search?query=${encodeURIComponent(`addressed:${to}`)}`)).json();
		for (const { ID } of list.messages ?? []) {
			const letter = await (await fetch(`${process.env.E2E_MAIL_URL}/api/v1/message/${ID}`)).json();
			const hit = pattern.exec(`${letter.Text}\n${letter.Subject}`);
			if (hit) return hit[0];
		}
		await new Promise((r) => setTimeout(r, 250));
	}
	throw new Error(`no letter to ${to} with ${pattern}`);
}

let people = 0;
/** Signs up through the screens (authenticator app, e-mail confirmed from the letter) and returns the person's page. */
export async function signUp(name, page, email) {
	page ??= await open();
	email ??= `${name.toLowerCase().replace(/\W+/g, '.')}.${process.pid}.${++people}.${Date.now() % 1e6}@gulf-trading-contracting.example.com`;
	await go(page, '/register');
	await fill(page, { '#name': name, '#email': email, '#password': PASSWORD, '#repeat': PASSWORD });
	await page.locator('form button[type=submit]').click();
	await page.waitForURL(/\/mfa/);
	await fill(page, { '#mfa-password': PASSWORD });
	await page.locator('section[aria-labelledby=mfa-totp] button').first().click();
	const secret = (await page.locator('code.secret').textContent()).replace(/\s/g, '');
	await page.fill('#mfa-code', await freshCode(secret));
	await page.locator('section[aria-labelledby=mfa-totp] form button[type=submit]').click({ timeout: 2000 }).catch(() => {}); // the last digit may send it
	await page.waitForURL(/\/(onboarding|invite|c\/)/);
	await settle(page);
	const link = await mail(email, /https?:\/\/\S+\/verify-email\S+/);
	await go(page, link);
	page.person = { name, email, secret };
	return page;
}

/** Signs in with the password and a code. */
export async function signIn(page, password = PASSWORD) {
	await fill(page, { '#email': page.person.email, '#password': password });
	await page.locator('form button[type=submit]').click();
	await page.locator('#totp').waitFor();
	await page.fill('#totp', await freshCode(page.person.secret));
	await page.locator('form button[type=submit]').click({ timeout: 2000 }).catch(() => {}); // the last digit may send it
	await page.waitForURL((u) => !/login/.test(u.pathname));
	await settle(page);
}

/** Drops a file on a place of the page, as from the desktop. */
export async function drop(page, place, { name, mimeType, buffer }) {
	const data = await page.evaluateHandle(([name, type, bytes]) => {
		const t = new DataTransfer();
		t.items.add(new File([Uint8Array.from(atob(bytes), (c) => c.charCodeAt(0))], name, { type }));
		return t;
	}, [name, mimeType, buffer.toString('base64')]);
	for (const type of ['dragover', 'drop']) await place.dispatchEvent(type, { dataTransfer: data });
	await settle(page, 300);
}

/** Ends the session of this page's browser, as when it has expired: the next request finds out. */
export const loseSession = (page) => page.context().clearCookies();
/** Signs in again over the page (<SignInAgain>), after a wrong password. */
export async function signInOver(page) {
	const box = page.locator('dialog[open][aria-labelledby=again-title]');
	const send = () => box.locator('button[type=submit]').click({ timeout: 2000 }).catch(() => {}); // the last digit may send it
	await fill(page, { '#again-password': 'not the password' });
	await send();
	await box.locator('[role=alert]').waitFor();
	await fill(page, { '#again-password': PASSWORD });
	await send();
	await fill(page, { '#again-totp': await freshCode(page.person.secret) });
	await send();
	await box.waitFor({ state: 'detached' });
	await settle(page);
}
/** The server gets and does the next such write; its answer is lost on the way back. */
export async function loseAnswer(page, url, method = 'POST') {
	let done = false; // taken away while it works, the route would let the request through
	await page.route(url, async (r) => {
		if (done || r.request().method() !== method) return r.fallback();
		done = true;
		await r.fetch();
		await r.abort();
	});
}
export const LOST = 'The server’s answer was lost';

/** Invites someone into the company and joins as them, through the letter and the screens; returns their page. */
export async function join(owner, co, name, role) {
	const page = await open();
	const email = `${name.toLowerCase().replace(/\W+/g, '.')}.${process.pid}.${++people}.${Date.now() % 1e6}@gulf-trading-contracting.example.com`;
	await co('POST', 'invitations', { email, role });
	const link = await mail(email, /https?:\/\/\S+\/invite#\S+/);
	await go(page, link);
	await signUp(name, page, email);
	await go(page, link);
	await press(page, 'Accept invitation');
	await page.waitForURL(new RegExp(co.id));
	await settle(page);
	return page;
}

/** The API as the app calls it: signed with the device key of this page's browser. */
export async function api(page, method, path, body) {
	return page.evaluate(
		async ([method, path, body]) => {
			const hex = (b) => [...new Uint8Array(b)].map((x) => x.toString(16).padStart(2, '0')).join('');
			const sha = async (s) => hex(await crypto.subtle.digest('SHA-256', new TextEncoder().encode(s)));
			const done = (r) => new Promise((ok, no) => ((r.onsuccess = () => ok(r.result)), (r.onerror = no)));
			const db = await done(indexedDB.open('einv', 1));
			const pair = await done(db.transaction('keys', 'readonly').objectStore('keys').get('device'));
			const print = await sha(JSON.stringify([navigator.userAgent, navigator.languages.join(','), Intl.DateTimeFormat().resolvedOptions().timeZone,
				navigator.hardwareConcurrency ?? 0, navigator.platform ?? '', screen.colorDepth]));
			const text = body === null ? '' : JSON.stringify(body);
			const ts = Date.now().toString();
			const sig = await crypto.subtle.sign({ name: 'ECDSA', hash: 'SHA-256' }, pair.privateKey, new TextEncoder().encode(`${ts}\n${method}\n${path}\n${await sha(text)}`));
			const headers = { 'X-Einv-Fp': print, 'X-Einv-Ts': ts, 'X-Einv-Sig': btoa(String.fromCharCode(...new Uint8Array(sig))).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '') };
			if (text) headers['Content-Type'] = 'application/json';
			const r = await fetch(path, { method, headers, body: text || undefined });
			const raw = await r.text();
			try {
				return { status: r.status, json: JSON.parse(raw) };
			} catch {
				return { status: r.status, json: raw };
			}
		},
		[method, path, body ?? null]
	);
}

const PROFILE = {
	legal_name: 'Al Noor Trading LLC', legal_name_ar: 'النور للتجارة ذ.م.م', legal_form: 'llc', legal_id_type: 'TL', legal_id: '1234567', legal_id_authority: 'Dubai DET',
	vat_registered: true, trn: '100123456700003', email: 'accounts@alnoor.example.com', phone: '+97141234567',
	address: { street: 'Sheikh Zayed Road', city: 'Dubai', emirate: 'DXB', country: 'AE' }, bank: { iban: 'AE070331234567890123456' }
};

/** A company of this person, made through the API; returns `co(method, path, body)` for its data. */
export async function company(page, profile = {}, settings = {}) {
	const made = await api(page, 'POST', '/api/companies', { profile: { ...PROFILE, ...profile } });
	assert.equal(made.status, 201, JSON.stringify(made.json));
	const co = books(page, made.json.company.id);
	if (settings) await co('PUT', 'tax-settings', { vat_period_months: 3, vat_first_period_start: `${year(-1)}-01-01`, ct_year_end_month: 12, ...settings });
	return co;
}
export function books(page, id) {
	const co = async (method, path, body) => {
		const r = await api(page, method, `/api/companies/${id}${path ? `/${path}` : ''}`, body);
		assert.ok(r.status < 300, `${method} ${path} -> ${r.status} ${JSON.stringify(r.json)}`);
		return r.json;
	};
	Object.assign(co, { id, at: (path = '') => `/c/${id}${path}` });
	page.co ??= co; // the first one is the suite's
	return co;
}

// Dates in the UAE.
const now = () => new Date(Date.now() + 4 * 3600_000);
const iso = (d) => d.toISOString().slice(0, 10);
export const day = (n = 0) => iso(new Date(now().getTime() + n * 86400_000));
/** The first day of a month, `n` months from this one. */
export const month = (n = 0) => iso(new Date(Date.UTC(now().getUTCFullYear(), now().getUTCMonth() + n, 1)));
export const monthEnd = (n = 0) => iso(new Date(Date.UTC(now().getUTCFullYear(), now().getUTCMonth() + n + 1, 0)));
export const year = (n = 0) => now().getUTCFullYear() + n;

/** What the person looks at: the dialog on top, else the page. */
export async function top(page) {
	const dialogs = page.locator('dialog[open]');
	const n = await dialogs.count();
	return n ? dialogs.nth(n - 1) : page.locator('body');
}

/** Fills fields by selector: text, dates, selects (value or label), check boxes (true/false), radios, files and pickers. */
export async function fill(page, values, scope) {
	for (const [selector, value] of Object.entries(values)) {
		const el = (scope ?? page).locator(selector).first();
		const kind = await el.evaluate((e) => (e.getAttribute('role') === 'combobox' && e.tagName === 'BUTTON' ? 'picker' : e.tagName === 'SELECT' ? 'select' : e.type)).catch((e) => {
			throw new Error(`${selector}: ${e.message}`);
		});
		if (kind === 'picker') await pick(page, el, value);
		else if (await el.evaluate((e) => e.id && e.getAttribute('role') === 'combobox')) {
			// A country: searched by its code, taken from the list.
			await el.fill(value);
			await page.locator(`[id="${await el.getAttribute('id')}-o-${value}"]`).click();
		}
		else if (kind === 'select') await el.selectOption(value).catch(() => el.selectOption({ label: value }));
		else if (kind === 'checkbox' || kind === 'radio') await (kind === 'radio' || value !== (await el.isChecked()) ? el.setChecked(value, { force: true }) : null);
		else if (kind === 'file') await el.setInputFiles(value);
		else await el.fill(value);
	}
}
/** Opens a picker and takes the option with this text. */
export async function pick(page, trigger, text) {
	await (typeof trigger === 'string' ? page.locator(trigger) : trigger).click();
	await page.locator('[role=listbox]:visible [role=option]').filter({ hasText: text }).first().click();
}

/** Presses the first visible button, link or tab with this text in what is on top, and waits for the answer. */
export async function press(page, text, scope) {
	let button;
	// What is on top may change meanwhile: a question comes once the server answered.
	for (const end = Date.now() + PATIENCE; ; await page.waitForTimeout(50)) {
		const within = scope ? (typeof scope === 'string' ? page.locator(scope) : scope) : await top(page);
		button = within.locator('button:visible, a:visible, summary:visible, [role=tab]:visible, label.btn:visible').filter({ hasText: text }).first();
		if ((await button.count()) || Date.now() > end) break;
	}
	await button.click();
	await settle(page);
}
/** Answers a question (<ConfirmHost>): its main button, after the password or the reason when it asks for one. */
export async function confirm(page, answer = PASSWORD) {
	const box = page.locator(QUESTION).last();
	await box.waitFor();
	for (const id of ['#confirm-password', '#confirm-reason']) if (await box.locator(id).count()) await box.locator(id).fill(answer);
	await box.locator('button[type=submit]').click();
	await settle(page);
}
/** Opens a card of the settings (<SetupCard>) by its id and returns it. */
export async function card(page, id) {
	const it = page.locator(`section[aria-labelledby="${id}-title"]`);
	const head = it.locator('button[aria-expanded]').first();
	if ((await head.getAttribute('aria-expanded')) !== 'true') await head.click();
	await settle(page, 250);
	return it;
}
/** Opens every folded part of what is on top (or of this part). */
export const unfold = async (page, scope) => (scope ?? page.locator('dialog[open]').last()).locator('details').evaluateAll((all) => all.forEach((d) => (d.open = true)));
/** A security key of this browser, answering by itself (user verification and PRF, as the platform ones do). */
export async function securityKey(page) {
	const cdp = await page.context().newCDPSession(page);
	await cdp.send('WebAuthn.enable');
	await cdp.send('WebAuthn.addVirtualAuthenticator', { options: { protocol: 'ctap2', ctap2Version: 'ctap2_1', transport: 'internal', hasResidentKey: true, hasUserVerification: true, hasPrf: true, isUserVerified: true, automaticPresenceSimulation: true } });
}
/** Sends the form on top (or this one). */
export async function submit(page, scope) {
	const box = scope ?? page.locator('dialog[open]').last();
	await box.waitFor();
	const named = box.locator('button[type=submit]:visible');
	// Some forms leave the type out: a button of a form sends it.
	await ((await named.count()) ? named : box.locator('form button:not([type]):visible').or(box.locator('xpath=self::form//button[not(@type)]')).filter({ visible: true })).last().click();
	await settle(page);
}
/** The file a press gives. */
export async function download(page, press) {
	const [file] = await Promise.all([page.waitForEvent('download'), press()]);
	return file;
}
/** What a downloaded file holds. */
export async function contents(file) {
	const parts = [];
	for await (const chunk of await file.createReadStream()) parts.push(chunk);
	return Buffer.concat(parts);
}
// The question of <ConfirmHost>: a form with nothing to fill in but the password or the reason.
const QUESTION = 'dialog[open] form:not(:has(input:not([id^=confirm-]), select, textarea:not([id^=confirm-]), [role=combobox])):has(> .row.end > button[type=submit])';
/** Answers yes when a question came up. */
export async function agree(page, answer) {
	for (let i = 0; i < 10; i++) {
		if (await page.locator(QUESTION).count()) return confirm(page, answer);
		await page.waitForTimeout(50);
	}
}
/** Closes what is on top, giving up its changes. */
export async function dismiss(page) {
	const dialogs = page.locator('dialog[open]');
	for (let i = 0; i < 6 && (await dialogs.count()); i++) {
		await page.keyboard.press('Escape');
		await page.waitForTimeout(80);
		const discard = dialogs.last().locator('button.danger');
		if ((await dialogs.count()) && (await discard.count()) && /Discard|تجاهل/.test((await discard.first().textContent()) ?? '')) {
			await discard.first().click();
			await page.waitForTimeout(80);
		}
	}
	assert.equal(await dialogs.count(), 0, 'the dialog closes');
}
/** What was sent was taken: no dialog is left; else what it says. */
export async function closed(page) {
	const left = page.locator('dialog[open]');
	assert.equal((await left.count()) ? await left.last().innerText() : '', '');
}
/** The text is on the screen (or comes within the time limit). */
export async function sees(page, text, scope = 'body') {
	const el = typeof scope === 'string' ? page.locator(scope).first() : scope;
	const has = async () => {
		const shown = ((await el.innerText().catch(() => '')) + (await page.evaluate(() => [...document.querySelectorAll('input,textarea')].map((i) => i.value).join('\n')))).replace(/[\u200e\u200f\u2066-\u2069]/g, '').replace(/\u00a0/g, ' ');
		return text instanceof RegExp ? text.test(shown) : shown.includes(text);
	};
	for (const end = Date.now() + PATIENCE; Date.now() < end; await page.waitForTimeout(100)) if (await has()) return;
	assert.fail(`${text} is not on the screen (${page.url().replace(BASE, '')})\n${(await page.locator('dialog[open], main').last().innerText().catch(() => '')).replace(/\s+/g, ' ').slice(0, 900)}`);
}

export async function fits(page, name = page.url()) {
	const over = await page.evaluate(() => {
		const root = document.documentElement;
		const wide = root.scrollWidth - innerWidth;
		if (wide <= 0) return null;
		const scrolls = (e) => e && e !== document.body && (getComputedStyle(e).overflowX !== 'visible' || scrolls(e.parentElement));
		const out = [...document.body.querySelectorAll('*')].filter((e) => {
			const r = e.getBoundingClientRect();
			return r.width && (r.right > innerWidth + 1 || r.left < -1) && !scrolls(e.parentElement);
		});
		return `${wide}px wider than the screen: ${out.slice(0, 4).map((e) => `<${e.tagName.toLowerCase()} class="${e.className}"> ${(e.textContent ?? '').trim().slice(0, 40)}`).join(', ')}`;
	});
	assert.equal(over, null, `${name} is ${over}`);
}

/** One test per page: nothing on it breaks when pressed (`everyControl`), first while no write reaches the server. */
export function everyPress(page, paths, options) {
	const shut = (r) => (r.request().method() === 'GET' ? r.fallback() : r.abort());
	for (const [i, path] of paths.entries()) {
		const at = () => page.co.at(typeof path === 'function' ? path() : path);
		const what = typeof path === 'function' ? `record ${i}` : path || 'the dashboard';
		test(`nothing breaks when nothing is taken: ${what}`, async () => {
			await page.route('**/api/**', shut);
			await everyControl(page, at(), options).finally(() => page.unroute('**/api/**', shut));
		});
		test(`nothing breaks when pressed: ${what}`, () => everyControl(page, at(), options));
	}
}

/** The pages whose data does not come say so, and do not wait for ever. */
async function everyOutage(page, paths) {
	// The company itself is there; what the page reads of it is not, and what the frame around the page reads is not its matter.
	const data = /\/api\/groups|\/api\/companies\/[^/]+\/(?!logo|notifications|setup$|automation|idempotency|[a-z-]+\/count)/;
	const silent = [];
	for (const path of paths) {
		let asked = 0;
		const shut = (r) => (asked++, r.abort());
		await page.route(data, shut);
		await go(page, path);
		const told = async () => (await page.locator('[role=alert]:visible, .toast:visible').allInnerTexts()).some((x) => /network/i.test(x));
		let said = await told();
		for (const end = Date.now() + 5000; asked && !said && Date.now() < end; said = await told()) await page.waitForTimeout(100);
		if (asked && !said) silent.push(path.replace(/.*\/c\/[^/]+/, ''));
		await page.unroute(data, shut);
	}
	assert.deepEqual(silent, [], 'these pages say nothing');
}

/** Every page in English, in Arabic and on a phone: it answers, draws a heading and is not wider than the screen. */
export function everyShape(page, name, paths) {
	const all = () => (typeof paths === 'function' ? paths() : paths);
	test(`${name}: every page says when its data does not come`, () => everyOutage(typeof page === 'function' ? page() : page, all()));
	for (const [shape, locale, size] of [['in Arabic', 'ar', [1440, 1000]], ['on a phone', 'en', [390, 844]], ['in Arabic on a phone', 'ar', [390, 844]]])
		test(`${name}: every page ${shape}`, async () => {
			const p = typeof page === 'function' ? page() : page;
			await p.evaluate((l) => localStorage.setItem('locale', l), locale);
			await p.setViewportSize({ width: size[0], height: size[1] });
			try {
				for (const path of all()) {
					await go(p, path);
					assert.equal(await p.locator('html').getAttribute('dir'), locale === 'ar' ? 'rtl' : 'ltr', path);
					await p.locator('h1, h2').first().waitFor({ state: 'attached' }).catch(() => assert.fail(`${path} has no heading`));
					await fits(p, `${path} ${shape}`);
				}
			} finally {
				await p.evaluate(() => localStorage.setItem('locale', 'en'));
				await p.setViewportSize({ width: 1440, height: 1000 });
			}
		});
}

const LEAVE = /sign out|log out|delete company|delete this company|leave company/i;
// A list's rows differ by their names and figures: of a list, the first two rows stand for all.
const nameOf = (els) => els.map((e) => {
	const row = e.closest('li, tr, .list-item');
	const nth = row ? [...row.parentElement.children].indexOf(row) : 0;
	return nth > 1 ? '' : `${(e.getAttribute('aria-label') || e.innerText || e.title || e.id || '').trim().replace(/\s+/g, ' ').replace(/\d+/g, '0').slice(0, 60)}`;
});

/** Fills a form the way a hurried person does, whatever it asks, and sends it: it must take it or say what is wrong. */
export async function anyForm(page, scope, send = true) {
	const act = (p) => p.catch(() => {});
	const quick = { timeout: 1200 };
	const fields = scope.locator('select:visible:enabled');
	// Every choice once, for the parts of the form it opens; the first one with a value stays.
	for (let i = 0; i < Math.min(await fields.count(), 14); i++) {
		const options = await fields.nth(i).evaluate((e) => [...e.options].filter((o) => !o.disabled).map((o) => o.value), null, quick).catch(() => []);
		const before = await fields.nth(i).inputValue(quick).catch(() => '');
		if (options.length <= 14) for (const o of options) (await act(fields.nth(i).selectOption(o, quick)), await page.waitForTimeout(15));
		await act(fields.nth(i).selectOption(before || options.find(Boolean) || '', quick));
		await page.waitForTimeout(15);
	}
	const pickers = scope.locator('button[role=combobox]:visible:enabled');
	for (let i = 0; i < Math.min(await pickers.count(), 6); i++) {
		await act(pickers.nth(i).press('Enter', quick));
		await act(pickers.nth(i).press('ArrowDown', quick));
		await act(pickers.nth(i).press('Enter', quick));
	}
	const boxes = scope.locator('input[type=checkbox]:visible:enabled, input[type=radio]:visible:enabled');
	for (let i = 0; i < Math.min(await boxes.count(), 16); i++) (await act(boxes.nth(i).check(quick)), await page.waitForTimeout(15));
	const inputs = scope.locator('input:visible:enabled, textarea:visible:enabled');
	for (let i = 0; i < Math.min(await inputs.count(), 40); i++) {
		const value = await inputs
			.nth(i)
			.evaluate((e, dates) => {
				if (e.value || e.readOnly) return null;
				const what = `${e.id} ${e.dataset.field ?? ''} ${e.labels?.[0]?.innerText ?? ''} ${e.placeholder}`.toLowerCase();
				if (e.type === 'date') return /expir|until|end|due|valid|to\b/.test(what) ? dates.later : dates.today;
				if (e.type === 'month') return dates.today.slice(0, 7);
				if (e.type === 'time') return '09:00';
				if (e.type === 'datetime-local') return `${dates.today}T09:00`;
				if (e.type === 'email' || /e-?mail/.test(what)) return 'someone@example.com';
				if (e.type === 'url' || /https?:/.test(what)) return 'https://example.com/hook';
				if (e.type === 'tel' || /phone|mobile/.test(what)) return '+971501234567';
				if (/iban/.test(what)) return 'AE070331234567890123456';
				if (/\btrn\b/.test(what)) return '100222333444003';
				if (e.type === 'number' || e.inputMode === 'decimal' || e.inputMode === 'numeric') return /percent|%/.test(what) ? '10' : '100';
				if (['checkbox', 'radio', 'file', 'color', 'search'].includes(e.type)) return null;
				return 'Example';
			}, { today: day(), later: day(200) }, quick)
			.catch(() => null);
		if (value) await act(inputs.nth(i).fill(value, quick));
	}
	await settle(page, 60);
	await fits(page, 'the filled form');
	const button = scope.locator('button[type=submit]:visible:enabled, button.primary:visible:enabled').last();
	if (!send || !(await button.count())) return;
	await act(button.click(quick));
	await settle(page, 120);
	// A question on top (<ConfirmHost>): yes.
	await act(agree(page));
	await settle(page, 60);
}

/** Presses every control of a page in turn (tabs, sections, buttons), fills and sends the forms that open, and gives up
 * what stays open: none may break the page. What a press changes is checked by the suites one by one. */
export async function everyControl(page, path, { skip, forms = true, inline = false } = {}) {
	await go(page, path);
	const seen = new Set();
	const home = page.url();
	const controls = 'main button:visible:not([disabled]):not([role=combobox]), main summary:visible, main [role=tab]:visible';
	const dialogs = page.locator('dialog[open]');
	for (let guard = 0; guard < 90; guard++) {
		const names = await page.locator(controls).evaluateAll(nameOf).catch(() => settle(page).then(() => page.locator(controls).evaluateAll(nameOf))); // the page changed under it
		const i = names.findIndex((n) => n && !seen.has(n) && !LEAVE.test(n) && !skip?.test(n));
		if (i < 0) break;
		seen.add(names[i]);
		if (process.env.E2E_TRACE) console.log(`  ${path} > ${names[i]}`);
		await page.locator(controls).nth(i).click({ timeout: 2000 }).catch(() => {});
		await settle(page, 60);
		await fits(page, `${path} > ${names[i]}`);
		if (forms && (await dialogs.count())) {
			// The buttons of the dialog that open more of it, then the whole form.
			const more = dialogs.last().locator('button[type=button]:visible:enabled:not([role=combobox])');
			const inside = await more.evaluateAll(nameOf);
			for (let j = 0; j < Math.min(inside.length, 12); j++)
				if (inside[j] && !/close|cancel|back|delete|remove/i.test(inside[j]) && !seen.has(`+${inside[j]}`) && (await dialogs.count())) {
					seen.add(`+${inside[j]}`);
					await more.nth(j).click({ timeout: 1000 }).catch(() => {});
					await settle(page, 60);
				}
			const same = `#${await dialogs.last().locator('[id]:is(input, select, textarea)').evaluateAll((els) => els.map((e) => e.id).join()).catch(() => '')}`;
			if ((await dialogs.count()) && !seen.has(same)) await anyForm(page, dialogs.last());
			seen.add(same);
			await fits(page, `${path} > ${names[i]}, sent`);
		}
		await dismiss(page).catch(() => {});
		if (page.url().split('?')[0] !== home.split('?')[0] || (await dialogs.count())) await go(page, path);
	}
	if (inline) {
		await go(page, path);
		const own = page.locator('main form:visible');
		for (let i = 0; i < Math.min(await own.count(), 8); i++) await anyForm(page, own.nth(i));
		await dismiss(page).catch(() => {});
	}
	return seen;
}
