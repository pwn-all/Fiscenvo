// Stand-ins for the outside services the server is pointed at (AI and speech providers, Stripe, a bank bridge as
// docs/BANK-CONNECTORS.md describes it, an e-invoicing provider, a Telegram bot, a webhook's receiver), so no test leaves the machine.
// The AI answers whatever schema it is given with plausible values; asked by name to do something, it calls that tool.
import { createServer } from 'node:http';

const today = () => new Date(Date.now() + 4 * 3600_000).toISOString().slice(0, 10);
const VALUES = {
	supplier_name: 'Careem Rides LLC', supplier_trn: '100222333444003', document_number: 'R-55', net_amount: '100.00', vat_amount: '5.00', amount: '105.00', total: '105.00', gross_amount: '105.00',
	currency: 'AED', supplier_country: 'AE', country: 'AE', name: 'Reading lamp', title: 'Service agreement', price: '120', hs_code: '940520', unit_code: 'H87', confidence: 'high', phone: '+971501234567'
};
/** A value that fits a JSON schema. */
function sample(schema, key = '') {
	if (schema.anyOf) return sample(schema.anyOf[0], key);
	const type = [schema.type].flat()[0];
	if (schema.enum) return schema.enum.includes('standard') ? 'standard' : schema.enum.find((v) => v !== null);
	if (type === 'object') return Object.fromEntries(Object.entries(schema.properties ?? {}).map(([k, s]) => [k, sample(s, k)]));
	if (type === 'array') return schema.items ? [sample(schema.items, key.replace(/s$/, ''))] : [];
	if (type === 'boolean') return true;
	if (type === 'number' || type === 'integer') return Number(VALUES[key] ?? 1) || 1;
	if (/date|_on$|_at$/.test(key)) return today();
	return VALUES[key] ?? 'Example';
}
const text = (m) => (typeof m?.content === 'string' ? m.content : (m?.content ?? []).map((c) => c.text ?? '').join(' '));

function anthropic(body) {
	const answer = (content, stop_reason = 'end_turn') => ({ id: 'msg_1', type: 'message', role: 'assistant', model: body.model, content, stop_reason, usage: { input_tokens: 10, output_tokens: 10 } });
	const schema = body.output_config?.format?.schema;
	if (schema) return answer([{ type: 'text', text: JSON.stringify(sample(schema)) }]);
	const last = body.messages.at(-1);
	const results = Array.isArray(last.content) && last.content.some((c) => c.type === 'tool_result');
	const asked = !results && body.tools?.find((x) => text(last).includes(x.name));
	if (!asked) return answer([{ type: 'text', text: results ? 'It is **done**: see the record.\n- One line\n- Another line' : 'You have **no** overdue invoices.' }]);
	const args = /\{.*\}/s.exec(text(last))?.[0];
	return answer([{ type: 'tool_use', id: 'toolu_1', name: asked.name, input: args ? JSON.parse(args) : sample(asked.input_schema) }], 'tool_use');
}

// An e-invoicing provider over the bridge protocol of docs/E-INVOICING.md: it takes a document and has it delivered and
// reported at the next question, except one that says REFUSE in its text.
function provider(method, path, body) {
	if (path === '/asp/documents' && method === 'POST')
		return /REFUSE/.test(body) ? [422, { message: 'The buyer’s identifier is unknown' }] : [200, { id: `ASP-${++made}`, status: 'submitted', exchange_status: 'pending', reporting_status: 'pending' }];
	if (path.startsWith('/asp/documents/')) return [200, { id: path.split('/').pop(), status: 'accepted', exchange_status: 'delivered', reporting_status: 'reported', reporting_reference: 'FTA-1' }];
	if (path.startsWith('/asp/participants/')) return [200, { is_registered: true }];
	if (path === '/asp/inbox') return [200, { documents: [], next: 'n1' }];
}

let made = 0;
/** Stripe's checkout sessions by id; the customer has paid once a test says so (`GET /test/paid`). */
const sessions = new Map();
const refunds = new Map();
const STRIPE = {
	'GET /v1/balance': () => ({ object: 'balance', livemode: false, available: [{ amount: 125000, currency: 'aed' }], pending: [{ amount: 5000, currency: 'aed' }] }),
	'GET /v1/prices': () => ({ object: 'list', data: [], has_more: false }),
	'GET /v1/balance_transactions': () => ({ object: 'list', data: [], has_more: false }),
	'GET /v1/checkout/sessions': () => ({ object: 'list', data: [], has_more: false }),
	'POST /v1/prices': () => ({ id: `price_${++made}`, object: 'price' }),
	'POST /v1/payment_links': () => ({ id: `plink_${++made}`, object: 'payment_link', url: 'https://buy.stripe.com/test_1', active: true, livemode: false }),
	'POST /v1/checkout/sessions': (form) => {
		const id = `cs_test_${++made}`;
		sessions.set(id, { id, object: 'checkout.session', url: 'https://checkout.stripe.com/c/pay/cs_test_1', status: 'open', payment_status: 'unpaid', livemode: false, expires_at: Math.floor(Date.now() / 1000) + 86400,
			currency: form.get('line_items[0][price_data][currency]'), amount_total: Number(form.get('line_items[0][price_data][unit_amount]')) });
		return sessions.get(id);
	},
	'GET /v1/refunds': () => ({ object: 'list', data: [], has_more: false }),
	'POST /v1/refunds': (form) => {
		const id = `re_${++made}`;
		refunds.set(id, { id, object: 'refund', status: 'pending', amount: Number(form.get('amount')), metadata: { fiscenvo_refund: form.get('metadata[fiscenvo_refund]') } });
		return refunds.get(id);
	}
};
/** What a test tells the stand-in to have happened meanwhile. */
const HAPPENED = {
	'/test/paid': () => sessions.forEach((s) => s.payment_status === 'unpaid' && Object.assign(s, { status: 'complete', payment_status: 'paid', payment_intent: { id: `pi_${++made}`, latest_charge: { created: Math.floor(Date.now() / 1000) } } })),
	'/test/refunded': () => refunds.forEach((r) => (r.status = 'succeeded'))
};
/** Half a second of silence, as a spoken reply. */
const WAV = Buffer.concat([Buffer.from('RIFF'), Buffer.from(new Uint32Array([36 + 8000]).buffer), Buffer.from('WAVEfmt '), Buffer.from(new Uint32Array([16]).buffer), Buffer.from(new Uint16Array([1, 1]).buffer), Buffer.from(new Uint32Array([8000, 16000]).buffer), Buffer.from(new Uint16Array([2, 16]).buffer), Buffer.from('data'), Buffer.from(new Uint32Array([8000]).buffer), Buffer.alloc(8000)]);

const IBAN = 'AE070331234567890123456';
const day = (n) => new Date(Date.now() + 4 * 3600_000 + n * 86400_000).toISOString().slice(0, 10);
const paid = (status) => (b) => ({ payments: b.payments.map((p, i) => ({ idempotency_key: p.idempotency_key, status, reference: `BR${i + 1}` })) });
// A test bank that can do everything, one behind a consent page, and one that asks for a new consent.
const BRIDGE = {
	'GET /v1/providers': () => ({
		providers: [
			{ id: 'demo', name: 'Demo Bank', country: 'AE', auth: 'credentials', sandbox: true, fields: [{ name: 'company', label: 'Company id', secret: false, required: true }, { name: 'key', label: 'Secret', secret: true, required: false }],
				features: ['statements', 'balances', 'verify_iban', 'payments', 'bill_payments', 'direct_debits', 'virtual_accounts', 'events', 'payroll_files', 'wps_status', 'wage_verification'] },
			{ id: 'consent', name: 'Consent Bank', country: 'AE', auth: 'redirect', sandbox: true, fields: [], features: ['statements'] }
		]
	}),
	'POST /v1/connections': (b) => (b.provider === 'consent' ? { status: 'redirect', redirect_url: `https://consent.example.com/?state=${b.state}`, pending: 'pending-1' } : { status: 'connected', connection: 'conn-1' }),
	'POST /v1/connections/complete': () => ({ status: 'connected', connection: 'conn-2' }),
	'POST /v1/connections/revoke': () => ({ ok: true }),
	'POST /v1/accounts': () => ({ accounts: [{ id: 'demo-aed', name: 'Current account', iban: IBAN, currency: 'AED' }, { id: 'demo-usd', name: 'Dollar account', currency: 'USD' }] }),
	'POST /v1/statements': (b) => ({
		lines: b.account === 'demo-aed' ? [
			{ id: 'L1', booking_date: day(-3), amount: '2100.00', currency: 'AED', description: 'TRANSFER FROM OASIS RETAIL', counterparty: 'Oasis Retail LLC', reference: 'FT1', balance_after: '52100.00', bank_reference: 'BK1' },
			{ id: 'L2', booking_date: day(-2), amount: '-52.50', currency: 'AED', description: 'ACCOUNT FEE', reference: 'FT2', balance_after: '52047.50', bank_reference: 'BK2' }
		] : []
	}),
	'POST /v1/balances': () => ({ current: '52047.50', available: '52047.50', currency: 'AED', as_of: new Date().toISOString() }),
	'POST /v1/verify_iban': (b) => ({ iban: b.iban, valid: true, result: b.iban.endsWith('01') ? 'not_matched' : 'matched', account_title: 'P*** H***', bank_name: 'Emirates NBD', reference: 'V1', checked_at: new Date().toISOString() }),
	'POST /v1/virtual_accounts': (b) => (b.action === 'statement' ? { lines: [{ id: 'V1', booking_date: day(-1), amount: '500.00', currency: 'AED', description: 'INWARD TRANSFER', reference: 'VT1' }] }
		: { virtual_account: { id: '900001', iban: 'AE950210000000693123456', currency: 'AED', status: b.action === 'close' ? 'closed' : 'active' } }),
	'POST /v1/events': () => ({ events: [], more: false }),
	'POST /v1/payments': paid('pending'),
	'POST /v1/payments/status': paid('completed'),
	'POST /v1/bill_payments/billers': () => ({ billers: [{ id: 'dewa', name: 'DEWA', needs_type: false, needs_auth_code: false }, { id: 'etisalat', name: 'Etisalat', needs_type: true, needs_auth_code: true }] }),
	'POST /v1/bill_payments/inquiry': () => ({ amount_due: '1207.50', currency: 'AED', bill_reference: 'DW-1', customer_name: 'AL NOOR' }),
	'POST /v1/bill_payments': paid('pending'),
	'POST /v1/bill_payments/status': paid('completed'),
	'POST /v1/payroll_files': () => ({ status: 'processing', reference: 'WPS-1' }),
	'POST /v1/payroll_files/status': () => ({ status: 'completed', reference: 'WPS-1', records: [{ row: 1, status: 'completed' }] }),
	'POST /v1/wps_status': () => ({ months: [{ month: day(-45).slice(0, 7), status: 'compliant', date: day(-20) }] }),
	'POST /v1/wage_verification': () => ({ employees: [{ emirates_id: '784198512345671', active: true, wage: '9000.00' }, { emirates_id: '784199912345672', active: true, wage: '4000.00' }] }),
	'POST /v1/direct_debits/mandates': (b) => ({ status: 'pending', reference: `REG-${b.idempotency_key.slice(0, 6)}` }),
	'POST /v1/direct_debits/mandates/status': (b) => ({ status: 'active', reference: b.reference, mandate_reference: 'MDT-0001' }),
	'POST /v1/direct_debits/collections': (b) => ({ idempotency_key: b.idempotency_key, status: 'pending', reference: 'COL-1' }),
	'POST /v1/direct_debits/collections/status': (b) => ({ idempotency_key: b.idempotency_key, status: 'paid', reference: 'COL-1', processed_on: day(0) })
};

export async function startServices() {
	const server = createServer(async (req, res) => {
		const chunks = [];
		for await (const chunk of req) chunks.push(chunk);
		const path = req.url.split('?')[0];
		const send = (body, status = 200) => res.writeHead(status, { 'content-type': 'application/json' }).end(JSON.stringify(body));
		if (path === '/v1/messages') {
			if (/wrong/.test(req.headers['x-api-key'])) return send({ type: 'error', error: { type: 'authentication_error', message: 'invalid x-api-key' } }, 401);
			return send(anthropic(JSON.parse(Buffer.concat(chunks))));
		}
		const body = Buffer.concat(chunks).toString();
		if (HAPPENED[path]) return (HAPPENED[path](), send({ ok: true }));
		const answer = provider(req.method, path, body);
		if (answer) return send(answer[1], answer[0]);
		if (path === '/hook') return send({ ok: true });
		if (path === '/v1/audio/transcriptions') return send({ text: 'Which invoices are overdue' });
		if (path === '/v1/tts') return res.writeHead(200, { 'content-type': 'audio/wav' }).end(WAV);
		if (/^\/bot[^/]+\//.test(path)) return send({ ok: true, result: path.endsWith('/getMe') ? { id: 1, is_bot: true, username: 'fiscenvo_test_bot' } : true });
		const [, kind, id, verb] = /^\/v1\/(checkout\/sessions|refunds)\/([^/]+)(\/expire)?$/.exec(path) ?? [];
		if (kind) {
			const it = (kind === 'refunds' ? refunds : sessions).get(id);
			if (verb && it?.status === 'open') it.status = 'expired';
			return it ? send(it) : send({ error: { type: 'invalid_request_error', code: 'resource_missing', message: 'No such object' } }, 404);
		}
		const stripe = STRIPE[`${req.method} ${path}`];
		if (stripe) return send(stripe(new URLSearchParams(body)));
		const bank = req.headers.authorization === 'Bearer bridge-token' && BRIDGE[`${req.method} ${path}`];
		if (bank) return send(bank(chunks.length ? JSON.parse(Buffer.concat(chunks)) : {}));
		send({ error: { message: `no stand-in for ${req.method} ${path}` } }, 404);
	});
	await new Promise((done) => server.listen(0, '127.0.0.1', done));
	return { url: `http://127.0.0.1:${server.address().port}`, close: () => server.close() };
}
