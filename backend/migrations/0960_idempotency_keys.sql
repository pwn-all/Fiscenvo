-- Writes sent with an `Idempotency-Key` (src/idempotency.rs): the claim of the key and, once done, the answer, kept for
-- 24 hours. `id` and `request` are keyed hashes and `answer` is encrypted; all three take the key of the header, which
-- is stored nowhere. Not UNLOGGED: a claim lost in a database crash would let the same payment be recorded twice.
CREATE TABLE idempotency_keys (
    id          BYTEA PRIMARY KEY,
    request     BYTEA NOT NULL,
    done        BOOLEAN NOT NULL DEFAULT false,
    answer      BYTEA,
    beat_at     TIMESTAMPTZ NOT NULL DEFAULT now(),
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX idempotency_keys_created_idx ON idempotency_keys (created_at);
