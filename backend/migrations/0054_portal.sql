-- Customer portal (docs/PORTAL.md): one private link per customer to their documents, quotes and
-- statement. `blob` (and each PDF in `portal_files`) is encrypted with the link key (AES-256-GCM), which
-- travels only in the URL fragment; `key_enc` keeps that key sealed with the company key so members and
-- automation can refresh the snapshot. `proof_hash` is SHA-256 of a value the page derives from the key,
-- so the link id alone opens nothing. `open_quotes` lists the quotes (ids, valid-until dates) the
-- customer may still accept or decline. New tables only: safe on databases with existing data.
CREATE TABLE portals (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    customer_id UUID NOT NULL,
    nonce BYTEA NOT NULL,
    blob BYTEA NOT NULL,
    key_enc BYTEA NOT NULL,
    proof_hash BYTEA NOT NULL,
    open_quotes JSONB NOT NULL DEFAULT '[]'::jsonb,
    expires_at TIMESTAMPTZ,
    revoked_at TIMESTAMPTZ,
    views INTEGER NOT NULL DEFAULT 0,
    last_viewed_at TIMESTAMPTZ,
    refreshed_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
-- At most one link per customer that is not revoked (an expired one is retired when a new one is made).
CREATE UNIQUE INDEX portals_customer_idx ON portals(company_id, customer_id) WHERE revoked_at IS NULL;

-- PDF copies, re-rendered only when the document's printable content changes (`hash` is keyed with
-- the link key, so it reveals nothing about the content).
CREATE TABLE portal_files (
    portal_id UUID NOT NULL REFERENCES portals(id) ON DELETE CASCADE,
    doc_id UUID NOT NULL,
    hash BYTEA NOT NULL,
    nonce BYTEA NOT NULL,
    blob BYTEA NOT NULL,
    PRIMARY KEY (portal_id, doc_id)
);

-- A customer's answer to a quote. The quote's status changes at once; its time is written into the
-- encrypted quote by the next member request (`applied_at`).
CREATE TABLE portal_answers (
    id UUID PRIMARY KEY,
    portal_id UUID NOT NULL REFERENCES portals(id) ON DELETE CASCADE,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    quote_id UUID NOT NULL REFERENCES quotes(id) ON DELETE CASCADE,
    decision TEXT NOT NULL CHECK (decision IN ('accepted', 'declined')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    applied_at TIMESTAMPTZ
);
CREATE INDEX portal_answers_pending_idx ON portal_answers(company_id) WHERE applied_at IS NULL;
CREATE INDEX portal_answers_portal_idx ON portal_answers(portal_id);
