-- The assistant in Telegram and WhatsApp (docs/MESSENGERS.md).
--
-- A per-company opt-in: an owner or admin switches it on (AI must be on) and accepts that the server
-- can open the company key for linked chats while a link exists.
ALTER TABLE companies
    ADD COLUMN messenger_enabled BOOLEAN NOT NULL DEFAULT false,
    ADD COLUMN messenger_enabled_by UUID REFERENCES users(id) ON DELETE SET NULL,
    ADD COLUMN messenger_enabled_at TIMESTAMPTZ,
    ADD COLUMN messenger_consent_version INT;

-- A link is an API token of kind `messenger`: its own key pair and the company key sealed to it like any
-- token grant, so key rotation, removing a member and switching AI off cover it. It never
-- authenticates an HTTP request.
ALTER TABLE api_tokens ADD COLUMN kind TEXT NOT NULL DEFAULT 'api' CHECK (kind IN ('api', 'messenger'));

CREATE TABLE messenger_links (
    id              UUID PRIMARY KEY REFERENCES api_tokens(id) ON DELETE CASCADE,
    company_id      UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    user_id         UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    platform        TEXT NOT NULL CHECK (platform IN ('telegram', 'whatsapp')),
    -- The token's access secret, encrypted under a key derived from the operator's MESSENGER_KEY.
    wrapped_secret  BYTEA NOT NULL,
    -- A keyed hash of the chat id: the chat itself (a phone number on WhatsApp) is never stored.
    chat_hash       BYTEA,
    -- One-time link code (SHA-256), cleared when used.
    code_hash       BYTEA,
    code_expires_at TIMESTAMPTZ,
    -- The conversation in `chats` (encrypted with the company key, purged after 90 days like any chat).
    chat_id         UUID,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    linked_at       TIMESTAMPTZ
);
CREATE UNIQUE INDEX messenger_links_chat_idx ON messenger_links (platform, chat_hash) WHERE chat_hash IS NOT NULL;
CREATE UNIQUE INDEX messenger_links_code_idx ON messenger_links (code_hash) WHERE code_hash IS NOT NULL;
CREATE INDEX messenger_links_company_idx ON messenger_links (company_id);

-- Webhook deliveries already handled (Telegram update_id, WhatsApp message id): platforms retry, and a
-- retry must not run an action twice. Kept for two days.
CREATE TABLE messenger_updates (
    platform   TEXT NOT NULL,
    update_key TEXT NOT NULL,
    seen_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (platform, update_key)
);
