-- Email-to-bill (B091; docs/PURCHASING.md "Bills by email"): the mailbox for bills, its sign-in sealed with the company
-- key (written in a browser session by owners and admins only), where reading it got to, and the messages already
-- taken (a hash of the company and the Message-ID: no address or subject in plaintext).
ALTER TABLE companies ADD COLUMN bills_imap_enc BYTEA;
CREATE TABLE bills_mailbox_state (
    company_id   UUID PRIMARY KEY REFERENCES companies(id) ON DELETE CASCADE,
    uid_validity BIGINT,
    last_uid     BIGINT NOT NULL DEFAULT 0,
    checked_at   TIMESTAMPTZ,
    -- The last run's counts and reason codes (no names, no addresses).
    last_result  JSONB
);
CREATE TABLE bills_mailbox_seen (
    company_id   UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    message_hash BYTEA NOT NULL,
    seen_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (company_id, message_hash)
);
-- E-invoice XML received as an email attachment: a copy, not a delivery through the e-invoicing network.
ALTER TABLE inbound_invoices DROP CONSTRAINT inbound_invoices_source_check;
ALTER TABLE inbound_invoices ADD CONSTRAINT inbound_invoices_source_check
    CHECK (source IN ('upload', 'inbox', 'supplier', 'asp', 'email'));
