'use strict';

const { api, day } = require('./lib');
const samples = require('./samples');

const EMIRATES = {
  AUH: 'Abu Dhabi',
  DXB: 'Dubai',
  SHJ: 'Sharjah',
  AJM: 'Ajman',
  UAQ: 'Umm Al Quwain',
  RAK: 'Ras Al Khaimah',
  FUJ: 'Fujairah',
};
const TAX = { S: 'Standard rate 5%', Z: 'Zero-rated', E: 'Exempt', O: 'Out of scope' };
const CATEGORIES = [
  'cost_of_sales',
  'rent',
  'utilities',
  'salaries',
  'travel',
  'entertainment',
  'vehicles',
  'professional_fees',
  'software',
  'marketing',
  'office',
  'bank_charges',
  'other',
];
const TREATMENTS = {
  standard: 'Standard 5% VAT on a UAE tax invoice',
  zero: 'Zero-rated',
  exempt: 'Exempt',
  out_of_scope: 'Out of scope',
  reverse_charge: 'Reverse charge (imported services)',
  import_goods: 'Imported goods (customs)',
};
const money = (v) => (v === undefined || v === null || v === '' ? undefined : String(v));

const post = async (z, bundle, path, body) =>
  (await z.request({ url: api(z, bundle, path), method: 'POST', body })).data;

const createCustomer = {
  key: 'create_customer',
  noun: 'Customer',
  display: { label: 'Create Customer', description: 'Adds a customer.' },
  operation: {
    inputFields: [
      {
        key: 'kind',
        label: 'Kind',
        required: true,
        default: 'business',
        choices: { business: 'Business', government: 'Government', individual: 'Individual' },
      },
      { key: 'name', label: 'Display name', required: true },
      { key: 'legal_name', label: 'Legal name', helpText: 'Required for businesses and government entities.' },
      { key: 'trn', label: 'TRN', helpText: '15 digits, for VAT-registered customers.' },
      { key: 'email', label: 'Email' },
      { key: 'phone', label: 'Phone', helpText: 'E.164, e.g. +97143001234.' },
      { key: 'street', label: 'Street', required: true },
      { key: 'city', label: 'City', required: true },
      { key: 'emirate', label: 'Emirate', choices: EMIRATES, helpText: 'Required when the country is AE.' },
      { key: 'region', label: 'Region', helpText: 'State or province, required outside the UAE.' },
      { key: 'country', label: 'Country', default: 'AE', helpText: 'ISO code, e.g. AE, SA, GB.' },
      { key: 'notes', label: 'Notes', type: 'text' },
    ],
    perform: (z, bundle) => {
      const d = bundle.inputData;
      return post(z, bundle, '/customers', {
        kind: d.kind,
        name: d.name,
        legal_name: d.legal_name,
        trn: d.trn,
        email: d.email,
        phone: d.phone,
        notes: d.notes,
        address: { street: d.street, city: d.city, emirate: d.emirate, region: d.region, country: d.country || 'AE' },
      });
    },
    sample: samples.customer,
  },
};

const createInvoice = {
  key: 'create_invoice',
  noun: 'Invoice',
  display: { label: 'Create Invoice Draft', description: 'Creates a draft invoice. Issue it in Fiscenvo.' },
  operation: {
    inputFields: [
      {
        key: 'customer_id',
        label: 'Customer',
        required: true,
        dynamic: 'customer_list.id.name',
        search: 'find_customer.id',
      },
      { key: 'issue_date', label: 'Issue date', type: 'datetime', helpText: 'Defaults to today.' },
      { key: 'due_date', label: 'Due date', type: 'datetime' },
      { key: 'currency', label: 'Currency', default: 'AED' },
      { key: 'exchange_rate', label: 'Exchange rate to AED', helpText: 'Required when the currency is not AED.' },
      { key: 'purchase_order', label: 'Purchase order' },
      {
        key: 'lines',
        label: 'Lines',
        required: true,
        children: [
          { key: 'description', label: 'Description', required: true },
          { key: 'quantity', label: 'Quantity', required: true },
          { key: 'unit_price', label: 'Unit price (excl. VAT)', required: true },
          { key: 'tax_category', label: 'VAT', choices: TAX, helpText: 'Defaults to standard rate 5%.' },
          {
            key: 'exemption_code',
            label: 'Exemption code',
            choices: ['DL8.46.1', 'DL8.46.2', 'DL8.46.3', 'DL8.46.4'],
            helpText: 'Required for exempt lines.',
          },
          {
            key: 'item_type',
            label: 'Type',
            choices: { S: 'Services', G: 'Goods', B: 'Both' },
            helpText: 'Defaults to services.',
          },
          { key: 'hs_code', label: 'HS code', helpText: 'Required for goods.' },
          {
            key: 'unit_code',
            label: 'Unit',
            helpText: 'UN/ECE code: C62 unit (default), H87 piece, HUR hour, DAY, KGM.',
          },
        ],
      },
      { key: 'notes', label: 'Notes', type: 'text' },
    ],
    perform: (z, bundle) => {
      const d = bundle.inputData;
      return post(z, bundle, '/invoices', {
        kind: 'invoice',
        customer_id: d.customer_id,
        issue_date: day(d.issue_date) || new Date().toISOString().slice(0, 10),
        due_date: day(d.due_date),
        currency: d.currency || 'AED',
        exchange_rate: money(d.exchange_rate),
        purchase_order: d.purchase_order,
        transaction_flags: '00000000',
        payment_means: '30',
        notes: d.notes,
        lines: (d.lines || []).map((l) => ({
          description: l.description,
          quantity: money(l.quantity),
          unit_price: money(l.unit_price),
          tax_category: l.tax_category || 'S',
          exemption_code: l.exemption_code,
          item_type: l.item_type || 'S',
          hs_code: l.hs_code,
          unit_code: l.unit_code || 'C62',
        })),
      });
    },
    sample: { ...samples.invoice, status: 'draft', payment_status: 'unpaid', number: null },
  },
};

const createExpense = {
  key: 'create_expense',
  noun: 'Expense',
  display: { label: 'Create Expense', description: 'Records a purchase with its VAT.' },
  operation: {
    inputFields: [
      { key: 'date', label: 'Tax invoice date', type: 'datetime', required: true },
      { key: 'supplier_name', label: 'Supplier', required: true },
      { key: 'supplier_trn', label: 'Supplier TRN', helpText: 'Needed to recover standard-rated VAT.' },
      { key: 'supplier_country', label: 'Supplier country', default: 'AE' },
      { key: 'document_number', label: 'Supplier invoice number' },
      { key: 'description', label: 'Description', required: true },
      { key: 'category', label: 'Category', required: true, default: 'other', choices: CATEGORIES },
      { key: 'currency', label: 'Currency', default: 'AED' },
      { key: 'exchange_rate', label: 'Exchange rate to AED', helpText: 'Required when the currency is not AED.' },
      { key: 'net_amount', label: 'Net amount (excl. VAT)', required: true },
      { key: 'vat_amount', label: 'VAT amount', required: true, default: '0' },
      { key: 'treatment', label: 'VAT treatment', required: true, default: 'standard', choices: TREATMENTS },
      {
        key: 'recoverable_percent',
        label: 'Recoverable VAT %',
        default: '100',
        helpText: 'Use 0 for entertainment and most vehicle costs (blocked input tax).',
      },
      { key: 'notes', label: 'Notes', type: 'text' },
    ],
    perform: (z, bundle) => {
      const d = bundle.inputData;
      return post(z, bundle, '/expenses', {
        date: day(d.date),
        supplier_name: d.supplier_name,
        supplier_trn: d.supplier_trn,
        supplier_country: d.supplier_country || 'AE',
        document_number: d.document_number,
        description: d.description,
        category: d.category,
        currency: d.currency || 'AED',
        exchange_rate: money(d.exchange_rate),
        net_amount: money(d.net_amount),
        vat_amount: money(d.vat_amount) || '0',
        treatment: d.treatment,
        recoverable_percent: money(d.recoverable_percent) || '100',
        notes: d.notes,
      });
    },
    sample: samples.expense,
  },
};

module.exports = [createCustomer, createInvoice, createExpense];
