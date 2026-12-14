-- Bills stay open until a payment is recorded (docs/PURCHASING.md "Bills and payments"). A purchase saved before
-- this release with a payment date still to come (a bill to pay later, a bill in a payment batch) is read with that
-- date as its due date and stays owed until a payment is recorded; one whose payment date had passed by today stays
-- paid on that date, as the books showed it, so filed periods and closed books never move (`ExpenseData::upgrade`).
-- NULL (companies created later): every purchase already has its payments.
ALTER TABLE companies ADD COLUMN bills_open_from DATE;
UPDATE companies SET bills_open_from = (now() AT TIME ZONE 'Asia/Dubai')::date;
