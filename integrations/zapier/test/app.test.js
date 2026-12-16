'use strict';

const { describe, it, beforeEach, afterEach } = require('node:test');
const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const nock = require('nock').default; // nock 15 is an ES module
const zapier = require('zapier-platform-core');
const schema = require('zapier-platform-schema');

const App = require('../index');
const { verify, day } = require('../lib');

const appTester = zapier.createAppTester(App);
const SERVER = 'https://books.example.ae';
const CID = '01a25d2a-4b7b-7569-98c5-a3de4fb1acc3';
const TOKEN = 'einv_0123456789abcdef0123456789abcdef_secret';
const BASE = `/api/companies/${CID}`;
const authData = { server: `${SERVER}/`, company_id: CID, token: TOKEN };
const api = () => nock(SERVER, { reqheaders: { authorization: `Bearer ${TOKEN}` } });

const sign = (secret, body, t = Math.floor(Date.now() / 1000)) =>
  `t=${t},v1=${crypto.createHmac('sha256', secret).update(`${t}.${body}`).digest('hex')}`;

beforeEach(() => nock.disableNetConnect());
afterEach(() => {
  const pending = nock.pendingMocks();
  nock.cleanAll();
  assert.deepEqual(pending, [], 'every mocked call was made');
});

describe('app definition', () => {
  it('matches the Zapier schema', () => {
    const plain = JSON.parse(JSON.stringify(App, (_, v) => (typeof v === 'function' ? '$func$2$f$' : v)));
    assert.deepEqual(schema.validateAppDefinition(plain).errors, []);
  });
});

describe('authentication', () => {
  it('tests the token with a read of the company and labels the connection', async () => {
    api()
      .get(BASE)
      .reply(200, { id: CID, role: 'owner', profile: { legal_name: 'Falcon Trading LLC' } });
    const res = await appTester(App.authentication.test, { authData });
    assert.equal(res.name, 'Falcon Trading LLC');
  });

  it('refuses a server without https and a malformed company id, before any request', async () => {
    await assert.rejects(
      appTester(App.authentication.test, { authData: { ...authData, server: 'http://books.example.ae' } }),
      /https/,
    );
    await assert.rejects(
      appTester(App.authentication.test, { authData: { ...authData, company_id: '../tokens' } }),
      /company ID/,
    );
  });

  it('reports a revoked token as expired auth', async () => {
    api().get(BASE).reply(401, { error: 'invalid_token', message: 'Authentication required' });
    await assert.rejects(appTester(App.authentication.test, { authData }), (e) => e.name === 'ExpiredAuthError');
  });
});

describe('REST hook triggers', () => {
  const trigger = App.triggers.invoice_paid.operation;
  const secret = 'whsec_test';
  const subscribeData = { id: '01a26279-0000-7000-8000-00000000aaaa', event: 'invoice.paid', secret };

  it('subscribes the Zapier URL to its event and unsubscribes by id', async () => {
    api()
      .post(`${BASE}/hooks`, { target_url: 'https://hooks.zapier.com/1/2', event: 'invoice.paid' })
      .reply(201, { ...subscribeData, target_url: 'https://hooks.zapier.com/1/2' });
    const sub = await appTester(trigger.performSubscribe, { authData, targetUrl: 'https://hooks.zapier.com/1/2' });
    assert.equal(sub.secret, secret);
    api().delete(`${BASE}/hooks/${subscribeData.id}`).reply(204);
    await appTester(trigger.performUnsubscribe, { authData, subscribeData });
    // A revoked token took its subscriptions with it: turning the Zap off must still work.
    api().delete(`${BASE}/hooks/${subscribeData.id}`).reply(401, { error: 'invalid_token' });
    await appTester(trigger.performUnsubscribe, { authData, subscribeData });
  });

  it('checks the signature, then reads the invoice', async () => {
    const raw = JSON.stringify({
      id: 'ev1',
      type: 'invoice.paid',
      company_id: CID,
      data: { object: 'invoice', id: 'inv1', status: 'paid' },
    });
    api().get(`${BASE}/invoices/inv1`).reply(200, { id: 'inv1', number: 'INV-00042', payment_status: 'paid' });
    const out = await appTester(trigger.perform, {
      authData,
      subscribeData,
      rawRequest: { content: raw, headers: { 'Http-Fiscenvo-Signature': sign(secret, raw) } },
      cleanedRequest: JSON.parse(raw),
    });
    assert.deepEqual(out, [{ id: 'inv1', number: 'INV-00042', payment_status: 'paid' }]);
  });

  it('refuses a forged or stale delivery without calling the API', async () => {
    const raw = JSON.stringify({ id: 'ev1', type: 'invoice.paid', data: { id: 'inv1' } });
    const forged = { content: raw, headers: { 'Fiscenvo-Signature': sign('whsec_other', raw) } };
    await assert.rejects(appTester(trigger.perform, { authData, subscribeData, rawRequest: forged }), /signature/);
    const stale = {
      content: raw,
      headers: { 'fiscenvo-signature': sign(secret, raw, Math.floor(Date.now() / 1000) - 7200) },
    };
    await assert.rejects(appTester(trigger.perform, { authData, subscribeData, rawRequest: stale }), /signature/);
    await assert.rejects(appTester(trigger.perform, { authData, subscribeData }), /signature/);
  });

  it('lists recent paid invoices as samples, in the shape the hook returns', async () => {
    api()
      .get(`${BASE}/invoices`)
      .query({ kind: 'invoice' })
      .reply(200, [
        { id: 'a', status: 'issued', payment_status: 'unpaid' },
        { id: 'b', status: 'issued', payment_status: 'paid' },
      ]);
    api().get(`${BASE}/invoices/b`).reply(200, { id: 'b', number: 'INV-00002', lines: [] });
    assert.deepEqual(await appTester(trigger.performList, { authData }), [{ id: 'b', number: 'INV-00002', lines: [] }]);
  });

  it('covers the four main events', () => {
    const events = ['invoice_issued', 'invoice_paid', 'customer_created', 'expense_created'];
    assert.deepEqual(
      events.filter((k) => App.triggers[k].operation.type === 'hook'),
      events,
    );
  });
});

describe('actions and search', () => {
  it('uses the UAE day for instants and keeps calendar inputs unchanged', () => {
    assert.equal(day('2026-03-31T19:59:59Z'), '2026-03-31');
    assert.equal(day('2026-03-31T20:00:00Z'), '2026-04-01');
    assert.equal(day('2026-04-01T00:30:00+05:30'), '2026-03-31');
    assert.equal(day('2026-03-31'), '2026-03-31');
    assert.equal(day('2026-03-31T23:59:59'), '2026-03-31');
    assert.equal(day(), undefined);
  });

  it('defaults the draft to today in the UAE and converts its due date', async (t) => {
    t.mock.timers.enable({ apis: ['Date'], now: Date.parse('2026-03-31T21:00:00Z') });
    let sent;
    api()
      .post(`${BASE}/invoices`, (b) => (sent = b))
      .reply(201, { id: 'draft', status: 'draft' });
    await appTester(App.creates.create_invoice.operation.perform, {
      authData,
      inputData: { customer_id: 'c1', due_date: '2026-04-30T22:00:00Z' },
    });
    assert.equal(sent.issue_date, '2026-04-01');
    assert.equal(sent.due_date, '2026-05-01');
  });

  it('creates an invoice draft with decimal strings and defaults', async () => {
    let sent;
    api()
      .post(`${BASE}/invoices`, (b) => (sent = b))
      .reply(201, { id: 'inv9', status: 'draft' });
    const out = await appTester(App.creates.create_invoice.operation.perform, {
      authData,
      inputData: {
        customer_id: 'c1',
        issue_date: '2026-12-11T10:00:00+04:00',
        lines: [{ description: 'Consulting', quantity: 2, unit_price: '500.50' }],
      },
    });
    assert.equal(out.id, 'inv9');
    assert.equal(sent.issue_date, '2026-12-11');
    assert.equal(sent.currency, 'AED');
    assert.deepEqual(sent.lines, [
      {
        description: 'Consulting',
        quantity: '2',
        unit_price: '500.50',
        tax_category: 'S',
        item_type: 'S',
        unit_code: 'C62',
      },
    ]);
  });

  it('creates a customer with its address', async () => {
    api()
      .post(`${BASE}/customers`, {
        kind: 'individual',
        name: 'Walk-in',
        address: { street: 'x', city: 'Dubai', emirate: 'DXB', country: 'AE' },
      })
      .reply(201, { id: 'c2' });
    const input = { kind: 'individual', name: 'Walk-in', street: 'x', city: 'Dubai', emirate: 'DXB' };
    assert.equal(
      (await appTester(App.creates.create_customer.operation.perform, { authData, inputData: input })).id,
      'c2',
    );
  });

  it('creates an expense and explains validation errors', async () => {
    api()
      .post(`${BASE}/expenses`)
      .reply(422, {
        error: 'validation_failed',
        message: 'Some fields are invalid',
        fields: { supplier_trn: 'invalid_trn' },
      });
    const input = {
      date: '2026-12-03',
      supplier_name: 'S',
      description: 'Paper',
      category: 'office',
      net_amount: '200',
      vat_amount: '10',
      treatment: 'standard',
    };
    await assert.rejects(
      appTester(App.creates.create_expense.operation.perform, { authData, inputData: input }),
      /supplier_trn invalid_trn/,
    );
  });

  it('finds a customer by exact email or TRN first, then by name', async () => {
    const list = [
      { id: '1', name: 'Oasis Retail', email: 'a@oasis.example' },
      { id: '2', name: 'Blue Oasis', trn: '100765432100003' },
    ];
    api().get(`${BASE}/customers`).times(2).reply(200, list);
    const find = (query) => appTester(App.searches.find_customer.operation.perform, { authData, inputData: { query } });
    assert.deepEqual(
      (await find('oasis')).map((c) => c.id),
      ['1', '2'],
    );
    assert.deepEqual(
      (await find('100765432100003')).map((c) => c.id),
      ['2'],
    );
  });
});

describe('signature check', () => {
  it('matches the server recipe (backend/src/webhooks.rs test vector)', () => {
    const header = 't=1700000000,v1=35495024f4ef3f94e5a93e22221544c4b75e9a42300cd965ab81cb85cd994e91';
    assert.equal(verify('whsec_test', header, '{}', 1700000000), true);
    assert.equal(verify('whsec_test', header, '{} ', 1700000000), false);
  });

  it('refuses a missing or empty secret', () => {
    const forged = (key) => `t=1700000000,v1=${crypto.createHmac('sha256', key).update('1700000000.{}').digest('hex')}`;
    assert.equal(verify(undefined, forged('undefined'), '{}', 1700000000), false);
    assert.equal(verify(null, forged('null'), '{}', 1700000000), false);
    assert.equal(verify('', forged(''), '{}', 1700000000), false);
  });
});
