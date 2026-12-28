-- What the last fetch of received e-invoices could not bring in ({error, at} or {incomplete, at}), shown on
-- Purchases -> Incoming e-invoices and in the bell until a fetch brings in everything. No names, amounts or numbers.
ALTER TABLE companies ADD COLUMN einvoice_inbound_problem JSONB;
