-- Provider accounts set in the panel by owners and admins (docs/OPERATIONS.md "Set in the panel vs set on
-- the server"). The environment variables stay the instance-wide default for companies that set nothing.

-- Sealed with the company key and rotated with it: the Twilio account and calling rules (docs/CALLS.md), the
-- OAuth apps for moving from other accounting apps (docs/MIGRATION.md), the bank bridge
-- (docs/BANK-CONNECTORS.md).
ALTER TABLE companies
    ADD COLUMN calls_enc BYTEA,
    ADD COLUMN migrate_enc BYTEA,
    ADD COLUMN bridge_enc BYTEA;

-- A call placed on a company's own Twilio account carries a copy of that account encrypted under the call's
-- own random key, which only the callback URLs given to Twilio carry (and the call's sealed data). Twilio's
-- callbacks arrive with no company key: they are verified with that copy's auth token. Cleared an hour
-- after the call ends.
ALTER TABLE calls ADD COLUMN account_sealed BYTEA;

-- A company's own Telegram bot or WhatsApp number (docs/MESSENGERS.md). Webhooks arrive with no company key,
-- so the settings are encrypted under a key derived from the operator's MESSENGER_KEY, like link secrets.
CREATE TABLE messenger_bots (
    id         UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    platform   TEXT NOT NULL CHECK (platform IN ('telegram', 'whatsapp')),
    wrapped    BYTEA NOT NULL,
    -- Which MESSENGER_KEY wrapped it (an HKDF fingerprint): a bot of another key must be entered again.
    key_fp     BYTEA NOT NULL,
    updated_by UUID REFERENCES users(id) ON DELETE SET NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (company_id, platform)
);

-- The bot a link or a delivery belongs to; NULL is the operator's bot.
ALTER TABLE messenger_links ADD COLUMN bot_id UUID REFERENCES messenger_bots(id) ON DELETE CASCADE;
ALTER TABLE messenger_updates ADD COLUMN bot_id UUID;
