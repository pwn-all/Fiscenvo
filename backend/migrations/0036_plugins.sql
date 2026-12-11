-- Plugins (docs/PLUGINS.md): signed WebAssembly packages installed per company.

-- A plugin's background grant is an API token of kind `plugin` (its own key pair, the company key sealed
-- to it); its secret is wrapped under the operator's PLUGIN_KEY (plugin_grants).
ALTER TABLE api_tokens DROP CONSTRAINT IF EXISTS api_tokens_kind_check;
ALTER TABLE api_tokens ADD CONSTRAINT api_tokens_kind_check
    CHECK (kind IN ('api', 'messenger', 'agent', 'call', 'plugin'));

-- Packages are code, shared by the installs that use them; deleted with their last install.
CREATE TABLE plugin_packages (
    -- Hex SHA-256 over SHA-256(manifest) ‖ SHA-256(wasm), the signed message.
    hash          TEXT PRIMARY KEY,
    plugin_id     TEXT NOT NULL,
    version       TEXT NOT NULL,
    manifest      BYTEA NOT NULL,
    wasm          BYTEA NOT NULL,
    signature     BYTEA NOT NULL,
    publisher_key BYTEA NOT NULL,
    created_at    TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE plugin_installs (
    id            UUID PRIMARY KEY,
    company_id    UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    plugin_id     TEXT NOT NULL,
    version       TEXT NOT NULL,
    package_hash  TEXT NOT NULL REFERENCES plugin_packages(hash),
    publisher_key BYTEA NOT NULL,
    granted       TEXT[] NOT NULL DEFAULT '{}',
    -- Asked for by an update, not accepted yet.
    pending       TEXT[] NOT NULL DEFAULT '{}',
    -- From the manifest, so emitting an event finds its plugins without opening packages.
    events        TEXT[] NOT NULL DEFAULT '{}',
    enabled       BOOLEAN NOT NULL DEFAULT true,
    -- Sealed with the company key: setting values, secrets (write-only) and the plugin's own storage.
    settings_enc  BYTEA,
    secrets_enc   BYTEA,
    storage_enc   BYTEA,
    installed_by  UUID REFERENCES users(id) ON DELETE SET NULL,
    installed_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (company_id, plugin_id)
);
CREATE INDEX plugin_installs_package_idx ON plugin_installs (package_hash);

-- Background work: the token secret, encrypted under HKDF(PLUGIN_KEY, token id); key_fp tells which key.
CREATE TABLE plugin_grants (
    install_id     UUID PRIMARY KEY REFERENCES plugin_installs(id) ON DELETE CASCADE,
    company_id     UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    token_id       UUID NOT NULL REFERENCES api_tokens(id) ON DELETE CASCADE,
    wrapped_secret BYTEA NOT NULL,
    key_fp         BYTEA NOT NULL,
    created_at     TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Events, schedules and received webhooks waiting for the plugin. Identifiers only: `data` holds the
-- thin event (object, id, number, status, as webhooks send it); a webhook body is `payload`, encrypted
-- under HKDF(PLUGIN_KEY, job id) and deleted once handled.
CREATE TABLE plugin_jobs (
    id          UUID PRIMARY KEY,
    install_id  UUID NOT NULL REFERENCES plugin_installs(id) ON DELETE CASCADE,
    company_id  UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    kind        TEXT NOT NULL CHECK (kind IN ('event', 'schedule', 'webhook')),
    name        TEXT NOT NULL,
    data        JSONB,
    payload     BYTEA,
    state       TEXT NOT NULL DEFAULT 'pending' CHECK (state IN ('pending', 'running', 'done', 'failed')),
    attempts    INTEGER NOT NULL DEFAULT 0,
    run_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    lease_until TIMESTAMPTZ,
    last_error  TEXT,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX plugin_jobs_due_idx ON plugin_jobs (run_at) WHERE state IN ('pending', 'running');
-- One upcoming run per schedule.
CREATE UNIQUE INDEX plugin_jobs_schedule_idx ON plugin_jobs (install_id, name)
    WHERE kind = 'schedule' AND state IN ('pending', 'running');

-- Inbound webhook addresses: the secret is HKDF(PLUGIN_KEY, salt), so admins can be shown the URL again;
-- only its hash is stored.
CREATE TABLE plugin_hooks (
    install_id  UUID NOT NULL REFERENCES plugin_installs(id) ON DELETE CASCADE,
    name        TEXT NOT NULL,
    salt        BYTEA NOT NULL,
    secret_hash BYTEA NOT NULL,
    PRIMARY KEY (install_id, name)
);
