-- "Corrections by adjusting entries only" (docs/LEDGER.md "Corrections by adjusting entries", FTA checklist 2.23):
-- while on, a posted purchase or fixed asset is corrected by reversing it and entering it again, never edited in
-- its amounts, tax, dates, supplier or accounts, nor deleted. Off for every existing company, so nothing changes
-- until an owner or admin switches it on. Plaintext, like the close-the-books date: a switch, no business data.
ALTER TABLE companies ADD COLUMN adjusting_entries_only BOOLEAN NOT NULL DEFAULT false;

-- An owner or admin asked this user to change their password at the next sign-in (FTA checklist 2.14,
-- docs/SECURITY-MODEL.md "Passwords"): until they do, their sessions reach only the password change and sign-out.
ALTER TABLE users ADD COLUMN password_change_required BOOLEAN NOT NULL DEFAULT false;
