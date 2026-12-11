-- AI outreach campaigns (docs/OUTREACH.md): goals pursued by email (and calls, see the calls module)
-- by an assistant that runs while nobody is signed in.

-- The autonomous assistant is an API token of kind `agent`: its own key pair and the company key sealed
-- to it like any grant; its secret is wrapped under the operator's AGENT_KEY (agent_grants).
ALTER TABLE api_tokens DROP CONSTRAINT IF EXISTS api_tokens_kind_check;
ALTER TABLE api_tokens ADD CONSTRAINT api_tokens_kind_check CHECK (kind IN ('api', 'messenger', 'agent'));

ALTER TABLE companies
    ADD COLUMN agent_enabled BOOLEAN NOT NULL DEFAULT false,
    ADD COLUMN agent_enabled_by UUID REFERENCES users(id) ON DELETE SET NULL,
    ADD COLUMN agent_enabled_at TIMESTAMPTZ,
    ADD COLUMN agent_consent_version INTEGER,
    -- The company mailbox (IMAP) that receives replies, sealed with the company key.
    ADD COLUMN imap_enc BYTEA;

CREATE TABLE agent_grants (
    company_id     UUID PRIMARY KEY REFERENCES companies(id) ON DELETE CASCADE,
    token_id       UUID NOT NULL REFERENCES api_tokens(id) ON DELETE CASCADE,
    -- The token secret, encrypted under HKDF(AGENT_KEY, token id); key_fp tells which AGENT_KEY.
    wrapped_secret BYTEA NOT NULL,
    key_fp         BYTEA NOT NULL,
    created_at     TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE outreach_campaigns (
    id          UUID PRIMARY KEY,
    company_id  UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    status      TEXT NOT NULL DEFAULT 'draft' CHECK (status IN ('draft', 'active', 'paused', 'ended')),
    data        BYTEA NOT NULL,
    created_by  UUID REFERENCES users(id) ON DELETE SET NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX outreach_campaigns_company_idx ON outreach_campaigns (company_id);

-- One customer in a campaign. State and outcome are plain so the scheduler can find due work.
CREATE TABLE outreach_targets (
    id          UUID PRIMARY KEY,
    campaign_id UUID NOT NULL REFERENCES outreach_campaigns(id) ON DELETE CASCADE,
    company_id  UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    customer_id UUID NOT NULL,
    deal_id     UUID,
    -- pending → contacted → replied → done; waiting while a draft waits for approval.
    state       TEXT NOT NULL DEFAULT 'pending',
    outcome     TEXT,
    step        INTEGER NOT NULL DEFAULT 0,
    touches     INTEGER NOT NULL DEFAULT 0,
    next_at     TIMESTAMPTZ,
    attempts    INTEGER NOT NULL DEFAULT 0,
    last_error  TEXT,
    -- A random token carried in Message-IDs, so replies find their thread.
    thread      TEXT NOT NULL,
    data        BYTEA NOT NULL,
    updated_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (campaign_id, customer_id)
);
CREATE INDEX outreach_targets_due_idx ON outreach_targets (next_at) WHERE next_at IS NOT NULL;

-- Messages and calls of a target: drafts waiting for approval, sent mail, received replies.
CREATE TABLE outreach_messages (
    id          UUID PRIMARY KEY,
    company_id  UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    target_id   UUID NOT NULL REFERENCES outreach_targets(id) ON DELETE CASCADE,
    direction   TEXT NOT NULL CHECK (direction IN ('out', 'in')),
    channel     TEXT NOT NULL CHECK (channel IN ('email', 'call')),
    status      TEXT NOT NULL,
    -- The RFC 5322 Message-ID (threading and deduplication of fetched replies).
    message_id  TEXT,
    step        INTEGER,
    data        BYTEA NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    decided_by  UUID REFERENCES users(id) ON DELETE SET NULL,
    decided_at  TIMESTAMPTZ,
    UNIQUE (company_id, message_id)
);
CREATE INDEX outreach_messages_target_idx ON outreach_messages (target_id, created_at);
CREATE INDEX outreach_messages_drafts_idx ON outreach_messages (company_id) WHERE status = 'draft';

-- Consent and do-not-contact per customer (guardrails, docs/OUTREACH.md "Compliance").
CREATE TABLE outreach_contacts (
    company_id     UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    customer_id    UUID NOT NULL,
    do_not_contact BOOLEAN NOT NULL DEFAULT false,
    dncr           BOOLEAN NOT NULL DEFAULT false,
    call_consent   BOOLEAN NOT NULL DEFAULT false,
    email_opt_out  BOOLEAN NOT NULL DEFAULT false,
    call_rejected  BOOLEAN NOT NULL DEFAULT false,
    updated_at     TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (company_id, customer_id)
);

-- Where reading the mailbox got to.
CREATE TABLE outreach_mailbox_state (
    company_id   UUID PRIMARY KEY REFERENCES companies(id) ON DELETE CASCADE,
    uid_validity BIGINT,
    last_uid     BIGINT NOT NULL DEFAULT 0,
    checked_at   TIMESTAMPTZ
);
