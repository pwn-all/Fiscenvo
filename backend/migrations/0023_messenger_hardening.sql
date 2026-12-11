-- Hardening of the assistant in Telegram and WhatsApp (docs/MESSENGERS.md).

-- Which MESSENGER_KEY wrapped a paired link: an HKDF fingerprint, never the key. At start-up, links of
-- any other key (or every link when none is set) are revoked, because a replaced key may have leaked.
ALTER TABLE messenger_links ADD COLUMN key_fp BYTEA;

-- Set when links were revoked that way: the company key is rotated the next time an owner or admin
-- opens the company (the server cannot rotate a key it does not hold).
ALTER TABLE companies ADD COLUMN rotate_requested BOOLEAN NOT NULL DEFAULT false;

-- Webhook deliveries become stored work: a delivery is saved (encrypted with a key derived from
-- MESSENGER_KEY) before it is acknowledged, handled once, in order per chat, and its payload is
-- dropped as soon as it is done. Rows from before this migration count as done.
ALTER TABLE messenger_updates
    ADD COLUMN state TEXT NOT NULL DEFAULT 'done' CHECK (state IN ('pending', 'processing', 'done')),
    ADD COLUMN chat_hash BYTEA,
    ADD COLUMN payload BYTEA,
    ADD COLUMN attempts INT NOT NULL DEFAULT 0,
    ADD COLUMN lease_until TIMESTAMPTZ;
CREATE INDEX messenger_updates_open_idx ON messenger_updates (seen_at) WHERE state <> 'done';
