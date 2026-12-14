-- Sanctions lists are public reference data of the server, not a company's books. Names never leave
-- the server: matching is local. screening_hits are the company's own decisions and are sealed.

CREATE TABLE sanctions_lists (
    id UUID PRIMARY KEY,
    version TEXT NOT NULL UNIQUE,
    source TEXT NOT NULL,
    loaded_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE sanctions_entries (
    id UUID PRIMARY KEY,
    list_id UUID NOT NULL REFERENCES sanctions_lists (id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    name_key TEXT NOT NULL,
    dob DATE,
    kind TEXT NOT NULL DEFAULT 'person'
);
CREATE INDEX sanctions_entries_key ON sanctions_entries (name_key);

-- enabled stays false until this company loads or adopts a list, so a company with no list is not held.
CREATE TABLE screening_settings (
    company_id UUID PRIMARY KEY REFERENCES companies (id) ON DELETE CASCADE,
    enabled BOOLEAN NOT NULL DEFAULT false,
    list_version TEXT
);

CREATE TABLE screening_hits (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies (id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    contact_id UUID NOT NULL,
    list_version TEXT NOT NULL,
    entry_id UUID,
    status TEXT NOT NULL CHECK (status IN ('potential', 'confirmed', 'false_positive')),
    deadline DATE,
    data BYTEA NOT NULL,
    UNIQUE (company_id, kind, contact_id)
);
