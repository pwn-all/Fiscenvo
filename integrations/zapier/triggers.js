'use strict';

const { api, verify, header } = require('./lib');
const samples = require('./samples');

/**
 * An instant trigger on one Fiscenvo event (REST hook). Deliveries are thin and signed: check the
 * signature with the secret Fiscenvo returned on subscribe, then read the record through the API.
 */
const hook = ({ key, noun, label, description, event, path, list, sample }) => ({
  key,
  noun,
  display: { label, description },
  operation: {
    type: 'hook',
    performSubscribe: async (z, bundle) => {
      const res = await z.request({
        url: api(z, bundle, '/hooks'),
        method: 'POST',
        body: { target_url: bundle.targetUrl, event },
      });
      return res.data; // { id, target_url, event, secret }: kept by Zapier as bundle.subscribeData
    },
    performUnsubscribe: async (z, bundle) => {
      await z.request({
        url: api(z, bundle, `/hooks/${encodeURIComponent(bundle.subscribeData.id)}`),
        method: 'DELETE',
        skipThrowForStatus: true, // already gone (deleted in Settings, or with its revoked token) is fine
      });
      return {};
    },
    perform: async (z, bundle) => {
      const raw = (bundle.rawRequest || {}).content || '';
      const sig = header((bundle.rawRequest || {}).headers, 'fiscenvo-signature');
      if (!verify(bundle.subscribeData.secret, sig, raw)) {
        throw new z.errors.Error('Fiscenvo signature does not match', 'bad_signature', 401);
      }
      const ev = JSON.parse(raw);
      if (ev.type !== event || !ev.data || !ev.data.id) return [];
      const res = await z.request({ url: api(z, bundle, `/${path}/${encodeURIComponent(ev.data.id)}`) });
      return [res.data];
    },
    performList: async (z, bundle) => {
      const res = await z.request({ url: api(z, bundle, list.url) });
      const picked = res.data.filter(list.filter || (() => true)).slice(0, 3);
      if (!list.full) return picked;
      // Lists hold summaries; a sample must look like what the hook returns.
      return Promise.all(picked.map(async (r) => (await z.request({ url: api(z, bundle, `/${path}/${r.id}`) })).data));
    },
    sample,
  },
});

const triggers = [
  hook({
    key: 'invoice_issued',
    noun: 'Invoice',
    label: 'Invoice Issued',
    description: 'Triggers when an invoice is issued (it gets its number).',
    event: 'invoice.issued',
    path: 'invoices',
    list: { url: '/invoices?kind=invoice', filter: (r) => r.status === 'issued', full: true },
    sample: samples.invoice,
  }),
  hook({
    key: 'invoice_paid',
    noun: 'Invoice',
    label: 'Invoice Paid',
    description: 'Triggers when an invoice is paid in full.',
    event: 'invoice.paid',
    path: 'invoices',
    list: { url: '/invoices?kind=invoice', filter: (r) => r.payment_status === 'paid', full: true },
    sample: samples.invoice,
  }),
  hook({
    key: 'customer_created',
    noun: 'Customer',
    label: 'New Customer',
    description: 'Triggers when a customer is added.',
    event: 'customer.created',
    path: 'customers',
    list: { url: '/customers' },
    sample: samples.customer,
  }),
  hook({
    key: 'expense_created',
    noun: 'Expense',
    label: 'New Expense',
    description: 'Triggers when an expense is recorded (or submitted for approval).',
    event: 'expense.created',
    path: 'expenses',
    list: { url: '/expenses' },
    sample: samples.expense,
  }),
];

// Feeds the customer dropdown of "Create Invoice Draft".
const customerList = {
  key: 'customer_list',
  noun: 'Customer',
  display: { label: 'List Customers', description: 'Lists customers for dropdowns.', hidden: true },
  operation: {
    perform: async (z, bundle) => (await z.request({ url: api(z, bundle, '/customers') })).data,
    sample: samples.customer,
  },
};

module.exports = [...triggers, customerList];
