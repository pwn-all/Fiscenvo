// The browser tests: a server on a fresh database, a mail box, stand-ins for the outside services, one Chromium shared by
// every suite, and `node --test` over e2e/*.test.mjs and scripts/*.test.mjs (CONTRIBUTING.md, "Browser tests").
//   node e2e/run.mjs [--coverage] [--test-… options of node] [files…]
import { spawn } from 'node:child_process';
import { mkdirSync, readdirSync, rmSync } from 'node:fs';
import { cpus, tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { chromium } from 'playwright-core';
import { report } from './coverage.mjs';
import { startServices } from './services.mjs';

const args = process.argv.slice(2);
const coverage = args.includes('--coverage');
const env = process.env;
const SERVER = resolve(env.E2E_SERVER || '../backend/target/debug/fiscenvo');
const DATABASE = env.E2E_DATABASE_URL || 'postgres://einv:einv@localhost/einv_e2e';
const PORT = env.E2E_PORT || '18210';
const BASE = `http://localhost:${PORT}`; // a name, not an address: passkeys need one

const run = (cmd, argv, options = {}) =>
	new Promise((done) => spawn(cmd, argv, { stdio: 'inherit', ...options }).on('error', (e) => (console.error(String(e)), done(1))).on('exit', (code) => done(code ?? 1)));

const db = new URL(DATABASE);
const name = db.pathname.slice(1);
const admin = Object.assign(new URL(DATABASE), { pathname: '/postgres' }).href;
if (await run('psql', [admin, '-qc', `DROP DATABASE IF EXISTS "${name}" WITH (FORCE)`, '-c', `CREATE DATABASE "${name}"`])) process.exit(1);

const services = await startServices();
const server = spawn(SERVER, {
	stdio: 'inherit',
	env: {
		PATH: env.PATH, HOME: env.HOME, RUST_LOG: env.RUST_LOG || 'error', BIND_ADDR: `127.0.0.1:${PORT}`, DATABASE_URL: DATABASE, PUBLIC_URL: BASE,
		COOKIE_SECURE: 'false', WEB_DIR: resolve('build'), SMTP_URL: env.E2E_SMTP_URL || 'smtp://127.0.0.1:1025', MAIL_FROM: 'Fiscenvo <no-reply@example.com>',
		// Each suite calls from an address of its own (lib.mjs), so the limits per address count apart.
		TRUST_PROXY: 'true',
		ARGON2_MEMORY_KIB: '19456', ARGON2_ITERATIONS: '2',
		// The frames of a debug build are several times those of a release: the longest chain of the assistant needs over 2 MB.
		RUST_MIN_STACK: env.RUST_MIN_STACK || String(8 << 20),
		// Nothing goes out: every other https call of the server meets a closed door.
		HTTPS_PROXY: 'http://127.0.0.1:9',
		AI_ANTHROPIC_URL: services.url, AI_OPENAI_URL: services.url, AI_GOOGLE_URL: services.url, AI_XAI_URL: services.url, STRIPE_API_URL: services.url,
		BANK_BRIDGE_URL: services.url, BANK_BRIDGE_TOKEN: 'bridge-token',
		TELEGRAM_API_URL: services.url, TELEGRAM_BOT_TOKEN: '1:test', TELEGRAM_BOT_USERNAME: 'fiscenvo_test_bot', TELEGRAM_WEBHOOK_SECRET: 'telegram',
		ALLOW_INSECURE_ASP: 'true', ALLOW_PRIVATE_WEBHOOKS: 'true', // the stand-ins are on this machine, without TLS
		PLUGINS: 'any', PLUGIN_KEY: 'a1'.repeat(32), WEBHOOK_KEY: 'b2'.repeat(32), AGENT_KEY: 'c3'.repeat(32), MESSENGER_KEY: 'd4'.repeat(32)
	}
});
let stopped = false;
server.on('exit', (code) => stopped || (console.error(`the server stopped (${code})`), process.exit(1)));
for (let i = 0; ; i++) {
	if (await fetch(`${BASE}/api/health`).then((r) => r.ok, () => false)) break;
	if (i > 120) throw new Error('the server does not answer');
	await new Promise((r) => setTimeout(r, 500));
}

const browser = await chromium.launchServer({ executablePath: env.CHROMIUM_PATH || undefined, args: ['--use-fake-device-for-media-stream', '--use-fake-ui-for-media-stream'] });
browser.process().on('exit', (code, signal) => stopped || console.error(`the browser stopped (${code ?? signal})`));
const lines = join(tmpdir(), `fiscenvo-e2e-${process.pid}`);
mkdirSync(lines);
const named = args.filter((a) => !a.startsWith('--'));
const files = named.length ? named : ['e2e', 'scripts'].flatMap((d) => readdirSync(d).filter((f) => f.endsWith('.test.mjs')).map((f) => join(d, f)));
const code = await run(process.execPath, ['--test', `--test-concurrency=${env.E2E_WORKERS || Math.min(4, cpus().length)}`, '--test-reporter=spec', ...args.filter((a) => a.startsWith('--test-')), ...files], {
	env: { ...env, E2E_URL: BASE, E2E_BROWSER: browser.wsEndpoint(), E2E_MAIL_URL: env.E2E_MAIL_URL || 'http://127.0.0.1:8025', E2E_SERVICES: services.url, ...(coverage ? { E2E_COVERAGE: lines } : {}) }
});
stopped = true;
server.kill();
services.close();
await browser.close();
if (coverage) report(lines);
rmSync(lines, { recursive: true });
process.exit(code);
