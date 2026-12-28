# Exchange rates

Every amount in another currency is converted to AED at a rate. The app fetches the day's rates from public
providers and fills in the rate wherever one is typed: invoices, quotes, recurring templates, expenses,
purchase orders, won deals, bank accounts, project billing and the point of sale's currencies. The user can
still type another rate. A filled-in rate goes when the currency or date changes (the field stays empty if the
new one cannot be had); a typed one stays. Tax documents record where their rate came from.

## Which rate VAT law requires

- **Federal Decree-Law 8/2017 on VAT, Art. 69**: when a supply is in a currency other than the dirham, the
  amount on the tax invoice is converted to AED "according to the exchange rate approved by the Central Bank
  at the date of supply" ([FTA text](https://tax.gov.ae/-/media/Files/FTA/links/Legislation/VAT/01-VAT-Decree-Law-No-8-of-2017.pdf)).
- **Executive Regulation (Cabinet Decision 52/2017), Art. 59(1)(k)**: the tax invoice shows the tax payable
  in AED "together with the rate of exchange applied".
- **FTA public clarification VATP004, Use of exchange rates for VAT purposes**: use the rates published by the
  Central Bank of the UAE (CBUAE), exactly as published, with the same decimals. The CBUAE publishes each
  business day's rates on or after 18:00; an invoice issued before then may use the rate on the CBUAE
  website at that time, which is the previous day's. For imported services under the reverse charge, use the
  CBUAE rate of the date of supply. For imported goods, the rate Customs applied may be used for the import
  VAT.

What the app does:

- Tax documents (invoices, debit notes, self-billed invoices, expenses, and quotes and templates that become
  invoices) **always default to the CBUAE rate**, whatever provider the company chose for the rest. The date is
  the date of supply (the supply date on the invoice or purchase, falling back to the document date).
- A day without a publication takes **the latest publication on or before it**, up to a week back: a weekend,
  a public holiday, or today before 18:00. A day ahead takes today's (nothing is published ahead). The form
  says which day the rate is from ("CBUAE, 15 Mar 2019 (latest before 17 Mar 2019)").
- An earlier day is used only when the CBUAE itself answered that nothing was published on the later ones. While its
  page cannot be read, the rate field stays empty and says so (`fx_unavailable`): try again a few minutes later, or type
  the rate the CBUAE published for the date of supply, and the document is issued with it.
- The rate is stored as the CBUAE published it, never rounded or crossed.
- A user can keep another rate (for example the Customs rate for imported goods, or an agreed rate). The
  form then shows the CBUAE rate with a button to use it and a note that VAT needs the CBUAE rate of the date
  of supply. The app cannot tell whether a different rate is justified, so it asks, and does not refuse.
- A credit note keeps its invoice's rate (the issue check refuses another), so it is not pre-filled.

## Digital currency

Digital currencies have no automatic rate or invoice currency here. Enter AED manually. Under FTA Directive
3/2026 (14 July), select three platforms from the FTA list and keep the same three for the calendar year.
Use the simple average of their rates at the applicable date and time of supply or receipt of consideration.
Attach proof of all three quotes. If three quotes are unavailable, seek FTA guidance.

## Providers

Chosen by popularity and by terms that allow this use. Checked on 12 December 2026.

| Provider | Key | Use in the app | Terms |
| --- | --- | --- | --- |
| **Central Bank of the UAE** (`cbuae`) | none | VAT (always); default for everything else | The official publication "Exchange rates against UAE Dirham for VAT related obligations" ([page](https://centralbank.ae/en/forex-eibor/exchange-rates/)). About 76 currencies, AED per unit, business days. |
| **European Central Bank** (`ecb`) | none | Company provider | Euro reference rates, about 30 currencies, business days around 16:00 CET, through the [ECB Data Portal API](https://data.ecb.europa.eu/help/api/overview). Free reuse, commercial included, with "Source: ECB statistics." credited and the figures unmodified ([usage policy](https://www.ecb.europa.eu/stats/ecb_statistics/governance_and_quality_framework/html/usage_policy.en.html)). The ECB publishes no AED: the app crosses through the dollar at the dirham's peg (3.6725 AED per USD, fixed by the CBUAE), so AED rates from the ECB are **derived**. The ECB calls its rates "for information purposes only". |
| **Open Exchange Rates** (`openexchangerates`) | App ID | Company provider | About 170 currencies, USD base. The free plan is for "personal, small-scale and open source use"; business use needs a paid plan ([FAQ](https://openexchangerates.org/faq), [terms](https://openexchangerates.org/terms)). |
| **ExchangeRate-API** (`exchangerate_api`) | key | Company provider | Commercial use allowed on free and paid plans; caching "for customer end-use only", no redistribution ([terms](https://www.exchangerate-api.com/terms)). The free plan has today's rates only; past dates need a paid plan ([historical data](https://www.exchangerate-api.com/docs/historical-data-requests)). |
| **Fixer** (`fixer`, apilayer) | access key | Company provider | EUR base on the free plan; apilayer's free plans are for testing and evaluation ([docs](https://docs.apilayer.com/fixer/docs/getting-started), [legal](https://www.ideracorp.com/legal/APILayer)). |
| **currencylayer** (`currencylayer`, apilayer) | access key | Company provider | USD source; same apilayer terms ([pricing](https://currencylayer.com/pricing)). |

Left out:

- **XE Currency Data API** and **OANDA Exchange Rates API**: paid licences only (no free tier). XE's terms bar
  embedding its data in accounting and payroll systems without written permission
  ([XE terms](https://www.xe.com/en-us/legal/)); OANDA's data terms are not public.
- **Frankfurter**: a free API over the ECB's data. The ECB's own API is used instead. Frankfurter's v1 has no
  AED, and its v2 blends several sources into one rate.
- **apilayer Exchange Rates Data API**: the same data as Fixer.
- **ExchangeRate-API's keyless endpoint, CurrencyFreaks, currencyapi.com**: attribution and redistribution
  limits, or free plans for private use only.

Keyed services license their data to the key's holder. The company enters its own key, and the rates fetched
with it serve only that company (see "Cache" below). Check that the plan covers business use: most free plans
do not.

## How rates are fetched

- **CBUAE**: `GET https://centralbank.ae/umbraco/Surface/Exchange/GetExchangeRateAllCurrencyDate?dateTime=YYYY-MM-DD`,
  the HTML table the CBUAE's own rates page loads. The app reads the publication date ("Last updated:
  Thursday 10 December 2026 06:05:20 PM") and each row (an English currency name and AED per unit, sometimes
  in scientific notation, e.g. `4.1E-05`). Names are mapped to ISO 4217 codes (`fx.rs` `CBUAE_NAMES`). A
  name the CBUAE adds later is skipped until it is listed there. A day without a publication comes back
  without a date and rows. A page the app cannot read (layout changed, or the website's bot challenge, which
  today guards only the human-facing page) fails as `fx_unavailable` and logs a warning: it is never read as
  "no rates".
- **ECB**: `GET https://data-api.ecb.europa.eu/service/data/EXR/D..EUR.SP00.A?startPeriod=…&endPeriod=…&format=csvdata&detail=dataonly`,
  the ten days up to the asked one in one request.
- **Open Exchange Rates**: `/api/historical/YYYY-MM-DD.json`, the App ID in the `Authorization: Token` header.
- **ExchangeRate-API**: `/v6/KEY/latest/USD` for today, `/v6/KEY/history/USD/Y/M/D` for a past date.
- **Fixer**: `https://data.fixer.io/api/YYYY-MM-DD?access_key=…`. **currencylayer**:
  `https://api.currencylayer.com/historical?access_key=…&date=…`.

Every call has a 10-second timeout and reads at most 1 MB and 2,000 rates. It is https only, follows no
redirects, and is checked against data residency. Provider errors come back as clear codes (below). A key is
never logged: the HTTP error is dropped because its URL can hold the key.

A rate in AED for one unit of a currency is either published as such (CBUAE), the inverse of a rate with AED
as base, or crossed through the provider's base (AED per base ÷ currency per base). Rates that are not
published as such are rounded to the 6 decimals a document's rate takes.

## Cache

`fx_rates (provider, date, base, currency, rate, fetched_at)`: what each provider published, by publication
day. One row says one unit of `base` was worth `rate` units of `currency`. The CBUAE's rows are stored as
published (base = the currency, currency = AED).

- **Keyless providers** (CBUAE, ECB) are public data: one cache for every company, no company data, no
  secrets. The hourly housekeeping fetches today's rates until they are published, and forms fetch any day
  on demand.
- **Keyed services** are fetched only on demand, in a member's request with the company key open (the server
  holds no company key on its own; see [API.md](API.md#feature-modules) "automation"). Their rows are stored
  under `provider:company-id`, so one company's licence never serves another. The key itself is never stored
  there.
- A day a provider answered without rates is not asked again for an hour, and a keyless provider that failed
  is not asked for five minutes; the two are kept apart. These marks are per server instance. After a provider error a
  lookup for a tax document or a payment fails for that day; figures only shown (bank balances, projects) take the
  latest rate in the cache. Each company's members may cause at most 120 provider calls an hour; cache hits
  are free.
- Backups leave the cache out: it is not company data, and it is fetched again when needed
  ([BACKUP.md](BACKUP.md)).

## Settings

**Settings → Services → Exchange rates** (owners and admins, browser sessions only), and the optional
**Exchange rates** step of the onboarding's "Set up services":

- the provider for conversions outside VAT (bank accounts, projects, reports), with a short note on each
  provider's coverage and free plan;
- its API key, write-only, sealed with the company key (`companies.fx_enc`, re-encrypted on key rotation). A
  new key is tried against the provider before it is saved (`422 fx_key_rejected`). Saving again without a
  key keeps it. Another provider needs its own key;
- **Test connection**: today's dollar rate straight from the provider (its error, never an older cached rate);
- the fixed line "Tax documents: Central Bank of the UAE (required by VAT law)".

Changes are audited as `fx.settings_updated` with the provider and whether a new key was given, never the
key. A company that chose nothing uses the server's default: `FX_PROVIDER` (the CBUAE when unset), with
`FX_API_KEY` for a keyed default ([OPERATIONS.md](OPERATIONS.md#set-in-the-panel-vs-set-on-the-server)).

## Where rates are used

VAT Decree-Law Art. 69 requires conversion on the date of supply. Each recurring invoice or bill, bill made
from a purchase order, subscription charge and retention release looks up its own CBUAE rate. A quote or
standalone sales order can carry a rate to an invoice only for the same day. An order converted from a
quote keeps its estimate, so its deposit and final invoices always look up their own rates.

**No rate of its day.** For a currency the CBUAE does not publish, or while its page cannot be read, the document made
keeps the rate typed on what it is made from (the quote, order, schedule, purchase order or invoice) and is marked to be
checked (`rate_unchecked: true` on the invoice or purchase; the page says so). Without any rate the draft invoice is made all
the same and asks for one before it is issued (`422 exchange_rate: required`). Nothing marked so leaves by itself: a
schedule that issues automatically leaves the draft, and one that books bills leaves an expected bill; the schedule says so
(`last_error`) and goes on with its next dates. Saving, issuing or confirming the document is the check and clears the mark.
A bill made from a purchase order by a person is booked with the mark.

Credit notes keep the original rate. **Credit and re-issue** keeps the date of supply and its rate on the
replacement draft; where that date had to be left off, the draft takes the rate of today. A retention release clears the original carrying amount in 1105 even when its own VAT
uses a new rate. The realised differences report includes the release and its correcting credit as `retention_release` at the amounts posted to 7300.

| Where | Rate | Recorded |
| --- | --- | --- |
| Invoice, debit note, self-billed invoice, quote, recurring template, won deal → document | CBUAE, date of supply (supply date, else issue date) | `fx_source` on the invoice |
| Expense (purchase) | CBUAE, supply date or else the expense date | `fx_source` on the expense |
| Purchase order | CBUAE, its date. The bill uses its own date | `fx_source` on the bill |
| Goods received on a purchase order | CBUAE, the day they are received; the order's rate when none can be had | `exchange_rate` on the receipt |
| Project billing (non-AED project) | CBUAE, the invoice date | `fx_source` on the invoice |
| Point of sale currencies | CBUAE, today ("Use today's Central Bank rates" in the till settings); each sale still takes the rate of its own day ([POS.md](POS.md#other-currencies)) | – |
| Bank account in another currency | the company's provider, the opening date | – |
| Bank line of such an account categorised to an account (income, charges, transfers) | CBUAE, the line's date; the account's rate when none was published in the week up to it | – (kept with the line) |
| A payment of an invoice, credit note or bill in another currency | the company's provider, the payment's date (or typed; a matched bank line's rate) | `rate` on the payment |
| Revaluation run | CBUAE, the run's date (or typed) | `rates` and `sources` on the run |
| Project figures (amount used against the budget) | the company's provider, today | `fx` on the project |

- `fx_source` (`{provider, date}`) is set by the server when a draft is saved. It is set only when the
  document's rate is exactly a CBUAE publication of the week up to its date of supply (up to today for a
  date ahead), read from the cache (nothing is fetched while saving). Without it, the rate was typed. The
  invoice shows it next to the rate ("1 USD = 3.6725 AED · CBUAE 14/03/2019"), and a credit or debit note
  made from an invoice copies it.
- **No rate given** (the API, the assistant, imports through the API): an invoice or expense in another
  currency takes the CBUAE rate of its date of supply. When none can be had, validation asks for it
  (`exchange_rate: required`).
- **Project figures**: billable time is valued in the project currency, but costs and
  expenses are AED. The amount used now converts the time at the company provider's rate of the day before
  adding them. Without a rate, `used_amount` and `amount_used_percent` are `null`: never a sum of two
  currencies ([PROJECTS.md](PROJECTS.md)).

## Exchange differences

A document and its VAT keep the document's rate. Money received or paid later is worth that day's rate
(IAS 21.21-22): each payment carries its own `rate`, and the difference from the document's is a realised exchange gain
or loss on 7300 ([LEDGER.md](LEDGER.md#exchange-differences)).

- **Typed payments** (`POST /invoices/:id/payments`, `POST /expenses/:id/payments`): `rate` as given; unsaid, the day's
    rate of the company's provider (the CBUAE unless it chose another); when none was published, the document's rate (no
  difference). An AED document takes no rate (`422 rate: invalid`).
- **Online receipts and refunds** use the same provider as typed payments. The rate is fixed on the payment
  date, or on confirmation of a refund, including a refund of excess money. A manually confirmed refund uses
  the date given. If the accounting entry must move to an open day, the original settlement rate stays with
  the entry. When no quote was published, the document rate applies. Realised differences go to 7300
  ([IAS 21, paragraphs 28–29](https://www.ifrs.org/content/dam/ifrs/publications/pdf-standards/english/2024/issued/part-a/ias-21-the-effects-of-changes-in-foreign-exchange-rates.pdf?bypass=on#page=10)).
  The VAT conversion remains at the date of supply (VAT Decree-Law, Article 69).
- **The provider did not answer**: the payment is recorded all the same, at the document's rate for the time being, and
  keeps the day it lacks a rate for (`rate_missing`; the invoice shows it, and the
  [period close](LEDGER.md#closing-a-period) counts such payments). The automation run asks again, at most every ten
  minutes, and gives the payment its own day's rate with the exchange difference, as if it had been there at once, also in the
  [AML records](COMPLIANCE.md). A day
  the provider refuses does not hold up the others: after three days without an answer a run goes on with the rates at
  hand, and the next run starts from another day.
  Not in a closed period, whose books stay as they were closed, and never over a rate given meanwhile.
- **Bank matches**: a line of a foreign-currency account pays a document in that currency at the account's rate; a
  line in another currency than the document's (a USD invoice paid in dirhams) gives the document's amount and the
  line's AED makes the rate ([BANK.md](BANK.md#reconciliation)).
- **A refund the provider sent back** is taken out at the rate it was booked at, also when that was the document's for want of
  a rate of its day: both entries then keep that rate, so the bank account ends where it was.
- **Credit applied** between documents at different rates: accepted, the difference booked on the invoice or the bill
  (an advance applied to a bill leaves its account at the advance's rate).
  The final settlement takes the last fils, even when it is an application of credit. Any
  difference on application is recognised on that day in 7300. Earlier bank movements stay as
  recorded. An imported invoice clears against the AED balance actually brought forward.
- Payments recorded before this keep the document's rate.

The exchange differences report (`GET /ledger/reports/fx?from&to&basis`) includes realised transfer spreads
on arrival, under the outgoing currency or the incoming currency when sending AED. Employee card differences
are grouped by receipt currency on approval (accrual) or reimbursement (cash). `receipt` is what the rate moved between
goods received on an order and their bill. The default basis is the company setting.

## Revaluation

At a period end, accountants revalue what the books hold in other currencies (Accounting → Settings → Exchange
revaluation; `POST /ledger/fx-revaluations { date, rates? }`): open invoices, credit notes, bills and supplier credit
notes (what is written off as a bad debt is no longer open), and purchases paid on a later day than bought (a credit card
settled since), and goods received on an order in another currency whose bill has not come: they are owed at the rate of the
day they came in, and their bill takes over what it charges on its own day. Customer retention withheld upfront is restated
in 1105 and amounts held back from suppliers in 2010 until release. The run also covers
foreign-currency bank, card and payment-provider accounts, also in a company's first run (their opening balance and the
lines matched or posted, each carried at the rate it was posted at, including signed immediate supplier
credits, customer receipts and supplier payments or refunds recorded explicitly on a bank account in the document currency before statement matching,
and cheques of the register marked cleared by hand, from that day until a bank line takes the marking over.
Each payment counts once. A purchase paid at once counts from its own day, as in the books, also when a later bank line is
matched to it: from that line on the line counts instead, so no match or undo changes an earlier run. Saved runs keep their calculation method. For unrecorded receipts, a line still to reconcile is not in the books, and
the invoice it may pay is revalued instead; an account with nothing left in its currency but dirhams still carried, as
when USD 1,000 came in at 3.60 and went out at 3.70, is restated to nil). Each currency's closing rate is the one typed, else the Central Bank of
the UAE's for that day. The difference is unrealised (7310) and reversed the next day; the run keeps its rates and their
source (sealed with the company key, `fx_revaluations`; its date in plaintext for the period lock). One run a day; a run
in a closed period cannot be made or undone, and the bank accounts it restated keep their currency, opening balance and
opening date (`409 period_locked`; no account is opened back into it either). The report `GET /ledger/reports/fx` shows the realised and unrealised
differences of a period per currency. Corporate Tax treats them as any accounting income; the realisation election for
unrealised amounts (Ministerial Decision 134/2023 Art. 20(3)) is not offered yet.

## API and assistant

- `GET /api/companies/:cid/fx?currency=USD&date=2026-12-12&purpose=vat|books`: every member (viewer and up),
  in any area (public data; [API.md](API.md#exchange-rates)).
- `GET|PUT /api/companies/:cid/fx-settings`, `POST /api/companies/:cid/fx-settings/test`: owners and admins,
  the settings area, browser sessions only.
- Assistant and MCP tool `get_exchange_rate` (`currency`, `date`, `purpose`): read-only, viewers and up.

Errors: `422 fx_currency_unsupported` (the provider publishes no rate for that currency), `404
fx_not_published` (nothing in the week up to the date), `502 fx_unavailable` (no answer, a timeout, an
unreadable page), `409 fx_key_missing`, `422 fx_key_rejected`, `422 fx_provider_refused` (plan, quota or
request refused, with the provider's reason), `429 rate_limited`, `403 residency_blocked`.

## Data residency

A rate request carries only a date and a currency, and for a keyed service the company's key. With
`DATA_RESIDENCY=ae`, the providers' hosts must still be in `RESIDENCY_ALLOWED_HOSTS` (`centralbank.ae`,
`data-api.ecb.europa.eu`, `openexchangerates.org`, `v6.exchangerate-api.com`, `data.fixer.io`,
`api.currencylayer.com`). Otherwise their lookups fail with `403 residency_blocked`, and the settings refuse
or grey out providers that are not allowed. Forms then show the error and the user types the rate.

## Checking the live providers

`DATABASE_URL_TEST=… cargo test --test fx -- --ignored` fetches the last week from the CBUAE and the ECB
through the app's own code, and prints the latest USD rate of each. The other tests use recorded answers
(`backend/tests/fixtures/fx/`) and make no live calls.

## Limits

- The CBUAE publishes no machine-readable feed, so the app reads the HTML table that its rates page loads. A
  change of layout or currency names shows as `fx_unavailable` (logged) until `fx.rs` is updated. Users can
  still type the rate meanwhile.
- Keyed services' rates for today are cached for the day once fetched; there is no intraday refresh.
- The point of sale's rates are filled in by a button, not refreshed automatically: an admin still saves the
  day's rates (the till refuses a rate older than the day before the sale).
- Employee expense claims keep the card statement's rate and the receipt's tax rate as typed.
- Under IAS 21.23(a), a new revaluation restates the foreign bank balance at the closing rate. It compares
  that value with the AED actually posted, including each matched payment or purchase and any separate
  difference. A manual receipt retains its own settlement rate. Earlier runs retain the previous account-rate
  calculation. To correct one in an open period, undo it and run it again.
- Payments in a third currency are matched by hand.
- Goods received count in runs made since runs include them. Services accrued before their bill in another currency are not
  restated: they are booked at the bill's rate.
