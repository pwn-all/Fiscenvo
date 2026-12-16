-- Each project invoice keeps the exact purchase lines it recharged. An older
-- link has no line numbers. Its single project can be read from its sealed invoice.
ALTER TABLE project_expense_billings
    DROP CONSTRAINT project_expense_billings_pkey,
    ADD COLUMN project_id UUID REFERENCES projects(id) ON DELETE CASCADE,
    ADD COLUMN line_numbers INTEGER[],
    ADD PRIMARY KEY (expense_id, invoice_id),
    ADD CHECK ((project_id IS NULL) = (line_numbers IS NULL));
CREATE INDEX project_expense_billings_invoice_idx ON project_expense_billings(invoice_id);
