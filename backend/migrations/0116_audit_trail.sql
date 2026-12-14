-- The amendments of a period across records (GET /audit/amendments, docs/LEDGER.md "Amendments"): revisions by
-- company in id order (UUIDv7, so in time order) for keyset paging.
CREATE INDEX revisions_company_idx ON revisions (company_id, id DESC);
