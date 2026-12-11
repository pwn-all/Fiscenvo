-- Bank feeds through the bank bridge (docs/BANK-CONNECTORS.md). One row per connection of a company.
-- `data` is sealed with the company key: the bridge's opaque connection, the pending redirect step,
-- the account mapping and the last sync result. Credentials are never kept after connecting.
CREATE TABLE bank_feeds (
    id           uuid PRIMARY KEY,
    company_id   uuid NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    provider     text NOT NULL,
    -- pending (waiting for the bank's consent page), connected, needs_reconnect or error.
    status       text NOT NULL CHECK (status IN ('pending', 'connected', 'needs_reconnect', 'error')),
    created_by   uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    created_at   timestamptz NOT NULL DEFAULT now(),
    updated_at   timestamptz NOT NULL DEFAULT now(),
    last_sync_at timestamptz,
    -- An error code from the bridge (never a message or a secret).
    last_error   text,
    data         bytea NOT NULL
);
CREATE INDEX bank_feeds_company_idx ON bank_feeds (company_id);
