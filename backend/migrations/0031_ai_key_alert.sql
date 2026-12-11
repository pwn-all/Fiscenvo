-- The latest event about a company's AI key (refused, checked or replaced): Settings → AI shows a
-- refusal until the key is checked or replaced, and a refusal alerts owners and admins once.
CREATE INDEX audit_ai_key_idx ON audit_log (company_id, id DESC)
    WHERE action IN ('ai.key_rejected', 'ai.no_credit', 'ai.key_ok', 'ai.key_replaced');
