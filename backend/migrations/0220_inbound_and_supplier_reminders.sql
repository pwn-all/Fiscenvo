-- Alternative delivery references have the same scope as asp_ref.
ALTER TABLE inbound_invoices ADD COLUMN asp_aliases text[] NOT NULL DEFAULT '{}';
ALTER TABLE supplier_checks ADD COLUMN reminded boolean NOT NULL DEFAULT false;
