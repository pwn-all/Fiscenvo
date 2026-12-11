'use strict';

// Shapes follow docs/API.md (Invoice, Customer, Expense); money is decimal strings.
const customer = {
  id: '01a2627c-0000-7000-8000-000000000001',
  kind: 'business',
  name: 'Oasis Retail',
  legal_name: 'Oasis Retail LLC',
  trn: '100765432100003',
  email: 'accounts@oasis.example',
  address: { street: 'Khalifa St', city: 'Abu Dhabi', emirate: 'AUH', country: 'AE' },
  created_at: '2026-12-01T09:00:00Z',
  updated_at: '2026-12-01T09:00:00Z',
};

const invoice = {
  id: '01a2627c-0000-7000-8000-000000000002',
  kind: 'invoice',
  status: 'issued',
  payment_status: 'paid',
  number: 'INV-00042',
  customer_id: customer.id,
  customer,
  issue_date: '2026-12-01',
  due_date: '2026-12-31',
  currency: 'AED',
  lines: [
    {
      description: 'Consulting',
      item_type: 'S',
      quantity: '1',
      unit_code: 'C62',
      unit_price: '1000.00',
      tax_category: 'S',
    },
  ],
  totals: { tax_exclusive: '1000.00', tax_total: '50.00', tax_inclusive: '1050.00', paid: '1050.00', due: '0.00' },
  created_at: '2026-12-01T09:00:00Z',
  updated_at: '2026-12-02T10:00:00Z',
};

const expense = {
  id: '01a2627c-0000-7000-8000-000000000003',
  date: '2026-12-03',
  supplier_name: 'Dubai Office Supplies',
  supplier_trn: '100111222300003',
  supplier_country: 'AE',
  description: 'Printer paper',
  category: 'office',
  currency: 'AED',
  net_amount: '200.00',
  vat_amount: '10.00',
  treatment: 'standard',
  recoverable_percent: '100',
  totals: { net_aed: '200.00', vat_aed: '10.00', recoverable_vat_aed: '10.00', total_aed: '210.00' },
  created_at: '2026-12-03T08:00:00Z',
  updated_at: '2026-12-03T08:00:00Z',
};

module.exports = { customer, invoice, expense };
