-- A VAT group member's owner lets the representative's return be prepared without an owner of this member signed in
-- (docs/TAX-FILING.md "VAT groups"): a grant made like the e-invoice webhooks' (einvoice_grants), a token of kind
-- `plugin` with the company key sealed to it, its secret wrapped under PLUGIN_KEY. Only the group return's reading of
-- this member (`vat_group::participants`) opens it, and only for the group its own sealed registration names.
-- Deleting the token (revoking, a replaced PLUGIN_KEY, the granting owner leaving) deletes the row.
CREATE TABLE vat_group_grants (
    company_id     UUID PRIMARY KEY REFERENCES companies(id) ON DELETE CASCADE,
    token_id       UUID NOT NULL REFERENCES api_tokens(id) ON DELETE CASCADE,
    wrapped_secret BYTEA NOT NULL,
    key_fp         BYTEA NOT NULL,
    created_at     TIMESTAMPTZ NOT NULL DEFAULT now()
);
