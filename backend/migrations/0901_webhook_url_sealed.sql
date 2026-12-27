-- The address of a webhook is a secret itself (Zapier, Make and Slack addresses carry their only credential): it is
-- encrypted under WEBHOOK_KEY like the signing secret. Addresses saved before that are encrypted at start-up
-- (webhooks::seal_urls) and `url` is empty from then on.
ALTER TABLE webhook_endpoints
    ALTER COLUMN url DROP NOT NULL,
    ADD COLUMN url_enc BYTEA,
    ADD CONSTRAINT webhook_endpoints_url CHECK ((url IS NULL) <> (url_enc IS NULL));
