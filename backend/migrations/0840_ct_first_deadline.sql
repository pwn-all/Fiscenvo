-- FTA Decision 7/2024 Art. 2. First-period dates alone do not establish UAE formation.
ALTER TABLE companies ADD COLUMN ct_uae_formation BOOLEAN NOT NULL DEFAULT FALSE;
