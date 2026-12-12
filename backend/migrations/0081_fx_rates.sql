-- Exchange rates (docs/FX-RATES.md).

-- Public rates as each provider published them, shared by every company: no company data and no secrets.
-- One row says that on `date` (the provider's publication day) one unit of `base` was worth `rate` units of
-- `currency`. The Central Bank of the UAE publishes AED per unit of each currency (base = that currency,
-- currency = AED); the ECB and the keyed services publish per unit of their base (EUR, USD).
CREATE TABLE fx_rates (
    provider   TEXT NOT NULL,
    date       DATE NOT NULL,
    base       TEXT NOT NULL,
    currency   TEXT NOT NULL,
    rate       NUMERIC NOT NULL CHECK (rate > 0),
    fetched_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (provider, date, base, currency)
);

-- The company's provider for conversions outside VAT and its API key, sealed with the company key and rotated
-- with it (Settings → Services → Exchange rates). Tax documents always default to the Central Bank's rate.
ALTER TABLE companies ADD COLUMN fx_enc BYTEA;
