-- Tamper-evident chains (B159; FTA Requirements Document 3.2.4, minimum requirements 4 and 7; docs/SECURITY-MODEL.md
-- "Integrity chain"). Each company's audit log, and the posting events of its documents, are linked by SHA-256: an
-- entry's hash covers the hash before it, so an entry deleted, edited or put back from an older copy breaks the chain
-- from there on, and GET /integrity names the first break. Entries are linked when their transaction commits (a
-- deferred trigger under one advisory lock per company for both chains): the lock is the last one a transaction
-- takes, so it cannot deadlock with the row locks taken before it (nor the two chains with each other), and
-- concurrent writers still make one chain, in commit order. Rows from before this migration stay unlinked (seq NULL):
-- the chains start here. A later migration that rewrites audit rows (as 0035 did) must relink their chains.

ALTER TABLE audit_log ADD COLUMN seq BIGINT, ADD COLUMN prev_hash BYTEA, ADD COLUMN hash BYTEA;
CREATE UNIQUE INDEX audit_log_chain_idx ON audit_log (company_id, seq) WHERE seq IS NOT NULL;

-- One entry per write of a posted document (written by the application, never by a trigger, so an edit made directly in
-- the database has none): `kind` its table (`invoices`, `journals`, `expenses`, `filings`), `record` its id (a UUID, or
-- `<kind>:<period start>` for a return) and `content_sha256` the SHA-256 of the plaintext sealed then (key rotation
-- re-encrypts the same plaintext, so it keeps matching). NULL content: the record was removed lawfully (a purchase that
-- never reached the books, purged from the trash).
CREATE TABLE posting_chain (
    id             BIGSERIAL PRIMARY KEY,
    company_id     UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    kind           TEXT NOT NULL,
    record         TEXT NOT NULL,
    content_sha256 BYTEA,
    created_at     TIMESTAMPTZ NOT NULL DEFAULT now(),
    seq            BIGINT,
    prev_hash      BYTEA,
    hash           BYTEA
);
CREATE UNIQUE INDEX posting_chain_seq_idx ON posting_chain (company_id, seq);
CREATE INDEX posting_chain_record_idx ON posting_chain (company_id, kind, record, seq);

-- What an entry's hash covers besides the hash before it: every column but the link itself, as text (NULL as empty).
CREATE FUNCTION audit_chain_payload(a audit_log) RETURNS bytea LANGUAGE sql STABLE AS $$
    SELECT convert_to(concat_ws(E'\x1f', a.seq, a.id, a.company_id, coalesce(a.user_id::text, ''), a.action,
        a.details::text, coalesce(a.ip, ''), to_char(a.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US')), 'UTF8')
$$;

CREATE FUNCTION posting_chain_payload(p posting_chain) RETURNS bytea LANGUAGE sql STABLE AS $$
    SELECT convert_to(concat_ws(E'\x1f', p.seq, p.id, p.company_id, p.kind, p.record,
        coalesce(encode(p.content_sha256, 'hex'), ''), to_char(p.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US')), 'UTF8')
$$;

CREATE FUNCTION audit_chain_link() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    last audit_log;
    linked audit_log;
BEGIN
    IF NEW.company_id IS NULL THEN
        RETURN NULL; -- sign-ins and other events of no company: in no company's chain
    END IF;
    PERFORM pg_advisory_xact_lock(hashtextextended('chain:' || NEW.company_id::text, 0));
    SELECT * INTO last FROM audit_log WHERE company_id = NEW.company_id AND seq IS NOT NULL ORDER BY seq DESC LIMIT 1;
    linked := NEW;
    linked.seq := coalesce(last.seq, 0) + 1;
    linked.prev_hash := coalesce(last.hash, decode(repeat('00', 32), 'hex'));
    linked.hash := sha256(linked.prev_hash || audit_chain_payload(linked));
    UPDATE audit_log SET seq = linked.seq, prev_hash = linked.prev_hash, hash = linked.hash WHERE id = NEW.id;
    RETURN NULL;
END
$$;

CREATE FUNCTION posting_chain_link() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    last posting_chain;
    linked posting_chain;
BEGIN
    PERFORM pg_advisory_xact_lock(hashtextextended('chain:' || NEW.company_id::text, 0));
    SELECT * INTO last FROM posting_chain WHERE company_id = NEW.company_id AND seq IS NOT NULL ORDER BY seq DESC LIMIT 1;
    linked := NEW;
    linked.seq := coalesce(last.seq, 0) + 1;
    linked.prev_hash := coalesce(last.hash, decode(repeat('00', 32), 'hex'));
    linked.hash := sha256(linked.prev_hash || posting_chain_payload(linked));
    UPDATE posting_chain SET seq = linked.seq, prev_hash = linked.prev_hash, hash = linked.hash WHERE id = NEW.id;
    RETURN NULL;
END
$$;

CREATE CONSTRAINT TRIGGER audit_chain AFTER INSERT ON audit_log DEFERRABLE INITIALLY DEFERRED
    FOR EACH ROW EXECUTE FUNCTION audit_chain_link();
CREATE CONSTRAINT TRIGGER posting_chain AFTER INSERT ON posting_chain DEFERRABLE INITIALLY DEFERRED
    FOR EACH ROW EXECUTE FUNCTION posting_chain_link();
