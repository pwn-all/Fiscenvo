-- Excise ER Art. 16(4): a receipt's supplier declaration must survive the 30-day trash.
-- NULL retains existing files until a member can index the sealed movements, including after a restore.
ALTER TABLE files ADD COLUMN excise_evidence boolean;
ALTER TABLE files ALTER COLUMN excise_evidence SET DEFAULT false;
UPDATE files f SET excise_evidence=false
WHERE NOT EXISTS (SELECT 1 FROM stock_movements m WHERE m.company_id=f.company_id);
CREATE INDEX files_excise_pending ON files(company_id) WHERE excise_evidence IS NULL;
