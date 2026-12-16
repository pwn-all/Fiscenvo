-- A Tax Group with what it marked filed lives with its member companies, each keeping it sealed with its own company key
-- (`data`, AAD `tax_group_records:<id>`) and in its backups: a group return and its disclosures are tax records kept 7
-- years (CT Law Art. 56), whoever defined the group, and a member's own Corporate Tax returns know its group periods
-- (docs/CORPORATE-TAX.md "Tax Groups"). A group defined before is moved here from its user's own sealed copy
-- (`consolidation_groups`) the next time that user opens it: the server holds neither key.
CREATE TABLE tax_group_records (
    id uuid PRIMARY KEY,
    company_id uuid NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    group_id uuid NOT NULL,
    data bytea NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (company_id, group_id)
);
CREATE INDEX tax_group_records_group_idx ON tax_group_records(group_id);
