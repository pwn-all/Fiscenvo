-- The version of a bank rule and of a lease, as every other record with a form has it: a save from a form opened
-- before somebody else's change is refused (`validate::hold_seen`).
ALTER TABLE bank_rules ADD COLUMN updated_at timestamptz NOT NULL DEFAULT now();
ALTER TABLE leases ADD COLUMN updated_at timestamptz NOT NULL DEFAULT now();
