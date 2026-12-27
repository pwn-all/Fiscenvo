-- Each company screens against the list it loaded itself: two companies may name their lists alike, and the same list
-- can be loaded again after an interrupted screening.
ALTER TABLE screening_settings ADD COLUMN list_id UUID REFERENCES sanctions_lists (id) ON DELETE SET NULL;
UPDATE screening_settings s SET list_id = l.id FROM sanctions_lists l WHERE l.version = s.list_version;
ALTER TABLE sanctions_lists DROP CONSTRAINT sanctions_lists_version_key;
