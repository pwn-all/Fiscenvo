-- Keys this server keeps for itself and never sends out. `vat_return`: the HMAC key that seals every exported
-- VAT return file, so the app can tell whether a file was changed after export (docs/TAX-FILING.md "Return
-- files"). Created on first use. A server's key, not a company's: not in company backups.
CREATE TABLE server_keys (
    name       TEXT PRIMARY KEY,
    secret     BYTEA NOT NULL CHECK (length(secret) = 32),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
