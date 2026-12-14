-- Every version of a purchase's source file (docs/FILES.md "Purchase files"; FTA Requirements Document 3.2.2: "prevent
-- the editing and deleting of entries", the previous and the current entry; VAT Decree-Law Art. 78 records): a row per
-- version with its SHA-256, size, pages, who added it and when, and who replaced or removed it and when. The current
-- file stays in expenses.attachment_enc (its row's file_enc is NULL); a replaced or removed file moves into its row,
-- sealed with the company key (AAD expense-files:<id>), and stays while the purchase does. A file a purchase had before
-- this migration keeps its place and gets its row the first time it is replaced or removed: nothing is copied or lost.
CREATE TABLE expense_files (
    id          UUID PRIMARY KEY,
    company_id  UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    expense_id  UUID NOT NULL REFERENCES expenses(id) ON DELETE CASCADE,
    version     INT NOT NULL,
    sha256      TEXT NOT NULL,
    mime        TEXT NOT NULL,
    size        INT NOT NULL,
    pages       INT,
    file_enc    BYTEA,
    added_by    UUID REFERENCES users(id) ON DELETE SET NULL,
    added_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    removed_by  UUID REFERENCES users(id) ON DELETE SET NULL,
    removed_at  TIMESTAMPTZ,
    UNIQUE (expense_id, version)
);
CREATE INDEX expense_files_company_idx ON expense_files (company_id);
