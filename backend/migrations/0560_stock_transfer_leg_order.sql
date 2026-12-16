-- Leave existing transfer legs in their original order. New sends and receipts get a sequence
-- within the company, independent of the draft transfer number.
ALTER TABLE companies ADD COLUMN stock_transfer_leg_seq BIGINT NOT NULL DEFAULT 0;
