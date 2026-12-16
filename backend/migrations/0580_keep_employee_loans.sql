-- An employee's disbursements are ledger entries. Only a company deletion removes both together.
ALTER TABLE employee_loans
    DROP CONSTRAINT employee_loans_employee_id_fkey,
    ADD CONSTRAINT employee_loans_employee_id_fkey
        FOREIGN KEY (employee_id) REFERENCES employees(id) ON DELETE NO ACTION;
