-- Payroll and HR extras (docs/PAYROLL.md, docs/PEOPLE.md): employees ask for certificates in self-service and HR
-- issues or refuses them. A request has no number until it is issued; certificates issued before keep theirs.
ALTER TABLE employee_certificates ALTER COLUMN number DROP NOT NULL;
ALTER TABLE employee_certificates ADD COLUMN status TEXT NOT NULL DEFAULT 'issued'
    CHECK (status IN ('requested', 'issued', 'rejected'));
ALTER TABLE employee_certificates ADD CONSTRAINT employee_certificates_numbered
    CHECK ((status = 'issued') = (number IS NOT NULL));
