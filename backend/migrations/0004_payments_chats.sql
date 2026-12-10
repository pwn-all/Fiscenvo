-- Phase 4: online payment settings and AI agent chats.

ALTER TABLE companies ADD COLUMN payments_enc BYTEA;  -- encrypted payment-provider settings (Stripe key)

CREATE TABLE chats (
    id          UUID PRIMARY KEY,
    company_id  UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    user_id     UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    data        BYTEA NOT NULL,                 -- encrypted title and messages
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at  TIMESTAMPTZ NOT NULL DEFAULT now()  -- purged 90 days after the last message
);
CREATE INDEX chats_owner_idx ON chats(company_id, user_id, updated_at DESC);
