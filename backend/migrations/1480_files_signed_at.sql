-- When a file was last signed: its retention runs from there. The signature links that said so are not in a backup.
ALTER TABLE files ADD COLUMN signed_at TIMESTAMPTZ;
UPDATE files f SET signed_at = l.at
    FROM (SELECT file_id, max(done_at) AS at FROM file_links WHERE kind = 'signature' AND status = 'signed' GROUP BY file_id) l
    WHERE l.file_id = f.id;
