-- Files (docs/FILES.md): the company's document store. Names, tags, links to records, access rules,
-- retention and everything a person wrote are sealed with the company key; plaintext columns hold only ids,
-- the folder tree, sizes, types and timestamps.

CREATE TABLE file_folders (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    -- Deferred: a restore inserts a folder tree in id order, which need not be parents first.
    parent_id UUID REFERENCES file_folders(id) ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED,
    data BYTEA NOT NULL,                -- encrypted: name, access area, members, retention
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    deleted_at TIMESTAMPTZ,
    deleted_by UUID REFERENCES users(id) ON DELETE SET NULL
);
CREATE INDEX file_folders_company_idx ON file_folders(company_id) WHERE deleted_at IS NULL;

CREATE TABLE files (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    folder_id UUID REFERENCES file_folders(id) ON DELETE CASCADE,
    data BYTEA NOT NULL,                -- encrypted: name, tags, description, date, links, archived
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    deleted_at TIMESTAMPTZ,
    deleted_by UUID REFERENCES users(id) ON DELETE SET NULL
);
CREATE INDEX files_company_idx ON files(company_id) WHERE deleted_at IS NULL;

-- Every upload of a file; the newest is the current one. Versions are never deleted on their own.
CREATE TABLE file_versions (
    id UUID PRIMARY KEY,
    file_id UUID NOT NULL REFERENCES files(id) ON DELETE CASCADE,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    mime TEXT NOT NULL,
    size INT NOT NULL,
    file_enc BYTEA NOT NULL,            -- the file, encrypted with the company key
    data BYTEA NOT NULL,                -- encrypted: file name, who uploaded it, a signature's evidence
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX file_versions_file_idx ON file_versions(file_id, created_at DESC);

-- Public links: a file or folder shared, a signature asked for, a document requested. Zero-knowledge like
-- share links (sales.rs): the page and its files are encrypted with a random key that exists in plain form
-- only in the link's URL fragment and, sealed with the company key, in `key_enc`; what arrives through the
-- link (an acceptance, an upload) is encrypted by the visitor's browser with that key.
CREATE TABLE file_links (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('share', 'signature', 'request')),
    file_id UUID REFERENCES files(id) ON DELETE CASCADE,
    folder_id UUID REFERENCES file_folders(id) ON DELETE CASCADE,
    status TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'received', 'accepted', 'signed')),
    recipient_id UUID REFERENCES users(id) ON DELETE SET NULL,   -- a member asked to upload (their bell)
    created_by UUID REFERENCES users(id) ON DELETE SET NULL,
    due_date DATE,
    expires_at TIMESTAMPTZ,
    revoked_at TIMESTAMPTZ,
    reminded_at TIMESTAMPTZ,
    done_at TIMESTAMPTZ,
    uses INT NOT NULL DEFAULT 0,        -- downloads of a share, uploads to a request
    last_used_at TIMESTAMPTZ,
    key_enc BYTEA NOT NULL,             -- the link key, sealed with the company key
    proof_hash BYTEA NOT NULL,          -- SHA-256 of the proof the page derives from the key
    password BYTEA,                     -- Argon2id salt and verifier of an optional password
    nonce BYTEA NOT NULL,
    blob BYTEA NOT NULL,                -- the page, encrypted with the link key
    answer BYTEA,                       -- a signer's typed name, encrypted by their browser with the link key
    answer_ip TEXT,
    answer_agent TEXT,
    data BYTEA NOT NULL,                -- encrypted: recipient, title, message, record links, evidence
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX file_links_company_idx ON file_links(company_id, kind);

-- Files behind a link: sent (a shared file, the document to sign) or received (an upload), each encrypted
-- with the link key. Received ones move into the company's files when a member next opens the company.
CREATE TABLE file_link_items (
    id UUID PRIMARY KEY,
    link_id UUID NOT NULL REFERENCES file_links(id) ON DELETE CASCADE,
    incoming BOOLEAN NOT NULL,
    nonce BYTEA NOT NULL,
    blob BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX file_link_items_link_idx ON file_link_items(link_id, incoming);
