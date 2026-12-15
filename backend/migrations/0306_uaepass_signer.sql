-- UAE PASS signing (docs/COMPLIANCE.md "UAE PASS signatures"): the signer process UAE PASS created for a signature
-- link, as SHA-256 of its id. UAE PASS sends the signer back with that id; the link's public page passes it on, and
-- only the link of that process is marked signed. The process itself (id, document address) is sealed in the link's
-- data with the company key; the signed PDF is fetched at a member's next visit.
ALTER TABLE file_links ADD COLUMN uaepass_process BYTEA;
