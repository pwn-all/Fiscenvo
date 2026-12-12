-- Access per function (FTA checklist 2.12; access.rs, docs/SECURITY-MODEL.md "Access per area"): the areas an
-- owner or admin lowered for one member below their role, as {"area": "view" | "none"}. Plaintext like the role,
-- because the server enforces it before it opens the company key. Every existing member keeps their role's
-- access ('{}'); adding a column with a constant default rewrites no row.
ALTER TABLE memberships ADD COLUMN access jsonb NOT NULL DEFAULT '{}'::jsonb
    CONSTRAINT memberships_access_object CHECK (jsonb_typeof(access) = 'object');
