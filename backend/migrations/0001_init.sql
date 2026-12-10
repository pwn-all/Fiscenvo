-- Schema for Fiscenvo.
-- Business data lives in `data`/`*_enc` BYTEA columns encrypted with the company key (XChaCha20-Poly1305).
-- Only identifiers, foreign keys, statuses and timestamps are stored in plaintext.

CREATE TABLE users (
    id              UUID PRIMARY KEY,
    email           TEXT NOT NULL UNIQUE,           -- lower-cased
    name            TEXT NOT NULL,
    kdf_salt        BYTEA NOT NULL,
    kdf_params      TEXT NOT NULL,                  -- "m=65536,t=3,p=1"
    auth_hash       BYTEA NOT NULL,                 -- SHA-256 of the Argon2id-derived auth key
    public_key      BYTEA NOT NULL,                 -- X25519 public key
    secret_key_enc  BYTEA NOT NULL,                 -- X25519 secret, encrypted with the password-derived KEK
    totp_enc        BYTEA,                          -- TOTP secret, encrypted with the KEK
    totp_last_step  BIGINT NOT NULL DEFAULT 0,      -- replay protection for TOTP codes
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE sessions (
    id_hash         BYTEA PRIMARY KEY,              -- SHA-256 of the session id from the cookie
    user_id         UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    secret_enc      BYTEA NOT NULL,                 -- user's X25519 secret, encrypted with the cookie-held session key
    device_key      BYTEA NOT NULL,                 -- P-256 public key of the browser (non-extractable private key)
    fingerprint     TEXT NOT NULL,
    user_agent      TEXT NOT NULL,
    ip              TEXT NOT NULL,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_seen_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    expires_at      TIMESTAMPTZ NOT NULL
);
CREATE INDEX sessions_user_idx ON sessions(user_id);

CREATE TABLE companies (
    id                    UUID PRIMARY KEY,
    key_version           INT NOT NULL DEFAULT 1,
    invoice_seq           BIGINT NOT NULL DEFAULT 0,
    credit_note_seq       BIGINT NOT NULL DEFAULT 0,
    recovery_public_key   BYTEA NOT NULL,
    recovery_wrapped_dek  BYTEA NOT NULL,           -- company key sealed to the recovery key
    data                  BYTEA NOT NULL,           -- encrypted CompanyProfile
    logo_enc              BYTEA,
    asp_enc               BYTEA,                    -- encrypted e-invoicing provider settings
    created_at            TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE memberships (
    company_id   UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    user_id      UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    role         TEXT NOT NULL CHECK (role IN ('owner', 'admin', 'accountant', 'viewer')),
    wrapped_dek  BYTEA,                             -- company key sealed to the member; NULL = waiting for re-grant
    created_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (company_id, user_id)
);
CREATE INDEX memberships_user_idx ON memberships(user_id);

CREATE TABLE invitations (
    id           UUID PRIMARY KEY,
    company_id   UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    email        TEXT NOT NULL,
    role         TEXT NOT NULL CHECK (role IN ('admin', 'accountant', 'viewer')),
    token_hash   BYTEA NOT NULL UNIQUE,
    wrapped_dek  BYTEA NOT NULL,                    -- company key encrypted with a key derived from the token
    key_version  INT NOT NULL,
    invited_by   UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    expires_at   TIMESTAMPTZ NOT NULL,
    created_at   TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE customers (
    id          UUID PRIMARY KEY,
    company_id  UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    data        BYTEA NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX customers_company_idx ON customers(company_id);

CREATE TABLE invoices (
    id          UUID PRIMARY KEY,
    company_id  UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    kind        TEXT NOT NULL CHECK (kind IN ('invoice', 'credit_note')),
    status      TEXT NOT NULL CHECK (status IN ('draft', 'issued')),
    number      TEXT,
    data        BYTEA NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (company_id, number)
);
CREATE INDEX invoices_company_idx ON invoices(company_id, created_at DESC);

CREATE TABLE audit_log (
    id          BIGSERIAL PRIMARY KEY,
    company_id  UUID REFERENCES companies(id) ON DELETE CASCADE,
    user_id     UUID REFERENCES users(id) ON DELETE SET NULL,
    action      TEXT NOT NULL,
    details     JSONB NOT NULL DEFAULT '{}'::jsonb,
    ip          TEXT,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX audit_company_idx ON audit_log(company_id, id DESC);
