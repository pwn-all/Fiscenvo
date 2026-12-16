-- Historical log entries represent completed stages. New stages can be pending
-- and remember which members the SMTP server already accepted on a previous run.
ALTER TABLE reminder_log
    ALTER COLUMN sent_at DROP NOT NULL,
    ADD COLUMN delivered_to uuid[] NOT NULL DEFAULT '{}';
