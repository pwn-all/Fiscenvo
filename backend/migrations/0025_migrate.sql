-- Moving a company from another app: Zoho Books, QuickBooks Online, Xero (OAuth) or Tally (XML).
-- See docs/MIGRATION.md for the cut-over model.

-- One move in progress per row. `data` is sealed with the company key and holds the OAuth tokens
-- (deleted once the move is done), the fetched data and the report. Rows expire after 24 hours.
CREATE TABLE data_migrations (
    id          uuid PRIMARY KEY,
    company_id  uuid NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    user_id     uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    source      text NOT NULL CHECK (source IN ('zoho', 'qbo', 'xero', 'tally')),
    status      text NOT NULL,
    state_hash  bytea,
    data        bytea NOT NULL,
    expires_at  timestamptz NOT NULL,
    created_at  timestamptz NOT NULL DEFAULT now(),
    updated_at  timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX data_migrations_company_idx ON data_migrations (company_id);
CREATE UNIQUE INDEX data_migrations_state_idx ON data_migrations (state_hash) WHERE state_hash IS NOT NULL;

-- What was imported from where, so running the move again skips it.
CREATE TABLE migration_records (
    company_id  uuid NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    source      text NOT NULL,
    kind        text NOT NULL,
    source_id   text NOT NULL,
    target      text NOT NULL,
    PRIMARY KEY (company_id, source, kind, source_id)
);

-- Settled documents from before the cut-over: read-only reference, outside the books and VAT.
CREATE TABLE archived_documents (
    id          uuid PRIMARY KEY,
    company_id  uuid NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    source      text NOT NULL,
    kind        text NOT NULL,
    number      text,
    date        date NOT NULL,
    data        bytea NOT NULL,
    created_at  timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX archived_documents_company_idx ON archived_documents (company_id, date DESC);

-- Open documents brought over at the cut-over date. Their amounts are already in the opening
-- journal, so the books and VAT returns skip them; only payments after the cut-over post.
ALTER TABLE invoices ADD COLUMN imported_cutover date;
ALTER TABLE expenses ADD COLUMN imported_cutover date;
