-- Review flags. record_id and kind are plaintext so a purged record can drop its flag without the company
-- key. The note, the reason and who reviewed it are sealed.

CREATE TABLE review_items (
    company_id UUID NOT NULL REFERENCES companies (id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    record_id UUID NOT NULL,
    open BOOLEAN NOT NULL DEFAULT true,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    data BYTEA NOT NULL,
    PRIMARY KEY (company_id, kind, record_id)
);
CREATE INDEX review_items_open ON review_items (company_id) WHERE open;
