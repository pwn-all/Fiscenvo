-- Outbound webhooks (docs/WEBHOOKS.md). Events are thin (ids, numbers, statuses: metadata that is
-- already plaintext) so a background worker can deliver them without a company key; receivers fetch
-- details through the API. Signing secrets are encrypted under the operator's WEBHOOK_KEY.

CREATE TABLE webhook_endpoints (
    id             UUID PRIMARY KEY,
    company_id     UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    url            TEXT NOT NULL,
    description    TEXT NOT NULL DEFAULT '',
    events         TEXT[] NOT NULL,
    active         BOOLEAN NOT NULL DEFAULT true,
    -- Consecutive failed attempts; reset by a success. Too many pause the endpoint.
    failures       INTEGER NOT NULL DEFAULT 0,
    paused_reason  TEXT,
    wrapped_secret BYTEA NOT NULL,
    created_by     UUID REFERENCES users(id) ON DELETE SET NULL,
    created_at     TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX webhook_endpoints_company_idx ON webhook_endpoints (company_id);

CREATE TABLE webhook_events (
    id          UUID PRIMARY KEY,
    company_id  UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    type        TEXT NOT NULL,
    data        JSONB NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- The outbox: one row per event and endpoint, claimed with FOR UPDATE SKIP LOCKED and a lease, so
-- any number of instances deliver each row at least once and a crash only delays it.
CREATE TABLE webhook_deliveries (
    id               UUID PRIMARY KEY,
    endpoint_id      UUID NOT NULL REFERENCES webhook_endpoints(id) ON DELETE CASCADE,
    event_id         UUID NOT NULL REFERENCES webhook_events(id) ON DELETE CASCADE,
    state            TEXT NOT NULL DEFAULT 'pending' CHECK (state IN ('pending', 'delivering', 'delivered', 'failed')),
    attempts         INTEGER NOT NULL DEFAULT 0,
    next_attempt_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    lease_until      TIMESTAMPTZ,
    last_status      INTEGER,
    last_error       TEXT,
    duration_ms      INTEGER,
    delivered_at     TIMESTAMPTZ,
    created_at       TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX webhook_deliveries_due_idx ON webhook_deliveries (next_attempt_at) WHERE state IN ('pending', 'delivering');
CREATE INDEX webhook_deliveries_endpoint_idx ON webhook_deliveries (endpoint_id, created_at DESC);
