'use strict';

const { api } = require('./lib');
const samples = require('./samples');

const findCustomer = {
  key: 'find_customer',
  noun: 'Customer',
  display: { label: 'Find Customer', description: 'Finds a customer by name, email or TRN.' },
  operation: {
    inputFields: [{ key: 'query', label: 'Name, email or TRN', required: true }],
    perform: async (z, bundle) => {
      // shortcut: names are encrypted, so the server cannot search them; this reads the whole list.
      // Fine for an SME's customer book; add a server-side filter if lists grow to many thousands.
      const q = String(bundle.inputData.query).trim().toLowerCase();
      const all = (await z.request({ url: api(z, bundle, '/customers') })).data;
      const exact = (c) => [c.email, c.trn].some((v) => v && v.toLowerCase() === q);
      const named = (c) => [c.name, c.legal_name].some((v) => v && v.toLowerCase().includes(q));
      return [...all.filter(exact), ...all.filter((c) => !exact(c) && named(c))];
    },
    sample: samples.customer,
  },
};

module.exports = [findCustomer];
