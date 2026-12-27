-- One delivery in flight per endpoint, claimed on the endpoint itself (docs/WEBHOOKS.md "Delivery, retries and pausing"):
-- `busy_until` is that claim's lease, `held_until` holds the endpoint's deliveries back after a failure, and
-- `failing_since` is the first failure since its last success, which decides when it is paused.
ALTER TABLE webhook_endpoints
    ADD COLUMN busy_until    TIMESTAMPTZ,
    ADD COLUMN held_until    TIMESTAMPTZ,
    ADD COLUMN failing_since TIMESTAMPTZ;
CREATE INDEX webhook_deliveries_open_idx ON webhook_deliveries (endpoint_id, next_attempt_at)
    WHERE state IN ('pending', 'delivering');
