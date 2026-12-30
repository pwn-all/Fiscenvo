# Excise Tax

UAE Excise Tax for companies that must register: importers, producers, stockpilers and warehouse keepers
of designated zones. Fiscenvo reads the taxable events and deductions from the stock movements, transfers
and invoices of excise goods, prepares the monthly EX200 return with the declarations behind it, posts
excise to the ledger, keeps the digital tax stamp records, and produces the Excise FTA Audit File.

A company that is **not registered** has no excise events. The excise a supplier charged is part of the
price of the goods, booked as an ordinary purchase. Nothing more is needed.

Code: `backend/src/excise.rs`; filing workflow in `backend/src/filings.rs`; Excise FAF in `backend/src/faf.rs`;
migration `0060_excise.sql`. UI: Tax → Excise (registration and stamps), the item form (excise goods),
Inventory → Locations (designated zones), the stock movement form (excise event), Tax → Excise Tax returns,
and the FTA Audit File card.

## Sources

Official texts only, read on 11 December 2026. The English texts are translations published by the FTA
or the Ministry of Finance; the Arabic originals prevail.

| Source | Used for |
| ------ | -------- |
| Federal Decree-Law No. 7 of 2017 on Excise Tax, as amended by Federal Decree-Laws No. 19 of 2022, No. 7 of 2025 and No. 17 of 2025 (FTA consolidated text, 3 December 2025) | Taxable events (Art. 2), who pays (Art. 4), registration with no threshold (Art. 5), warehouse keepers (Art. 8), date of tax (Art. 10), exports (Art. 12), designated zones (Art. 13–14), payable and deductible tax (Art. 15–16), excess carried forward (Art. 20), records (Art. 24) |
| Cabinet Decision No. 37 of 2017 on the Executive Regulation, as amended by No. 108 of 2023 and No. 198 of 2025 | Registration date (Art. 3), stockpiling (Art. 11), release for consumption (Art. 12), designated zones and the warehouse keeper's records (Art. 15), deductions (Art. 16), monthly tax period (Art. 17), return and payment by the 15th (Art. 18–19) |
| Cabinet Decision No. 197 of 2025 on Excise Goods, Tax Rates and the Excise Price (in force 1 January 2026; repeals No. 52 of 2019) | Categories (Art. 2), rates and sugar bands (Art. 10), excise price (Art. 11), designated retail sales price (Art. 12), lab reports (Art. 13) |
| Cabinet Decision No. 52 of 2019 (until 31 December 2025) | 50% on carbonated and sweetened drinks before 2026 |
| Cabinet Decision No. 55 of 2019 on the Excise Price of Tobacco Products (from 1 December 2019; cited in the FTA guides ETGTP1 and ETGTP2, §6.3) and Cabinet Decision No. 137 of 2026, which replaced it (in force 1 September 2026) | Minimum excise price |
| FTA Decision No. 6 of 2025 on shortage due to the natural characteristics of excise goods, as amended by No. 1 of 2026, as FTA Public Clarification EXTP014 states it (read in a published copy, not on tax.gov.ae) | When a natural shortage in a zone is no release |
| FTA Decision No. 10 of 2025 (sugar and other sweeteners) and No. 11 of 2025 (additional deduction cases) | Sugar content; the 2026 transition deduction |
| EmaraTax user manuals EX200, EX201, EX202A, EX202B, EX203, EX204; FTA *Excise Tax Returns User Guide* (2021); FTA *Taxable Person Guide for Excise Tax* (January and February 2026) | Return boxes, declarations, movement types, deadlines |
| Cabinet Decision No. 42 of 2018 on Marking Tobacco and Tobacco Products; FTA Decisions No. 3 of 2018, No. 2 of 2019 and No. 3 of 2021 (as amended by No. 18 of 2026); Cabinet Resolution No. 33 of 2019 | Digital tax stamps |
| FTA *Requirements Document for Tax Accounting Software* (2017), Appendices 2, 4, 6 and 8; *Certification Guidelines*, Appendix 6 test case 7 | Excise FAF ([FAF.md](FAF.md#excise-tax-faf)) |

## Setting up

1. **Registration** (Tax → Excise, owners and admins): registered or not, the excise TRN, the date the
   registration takes effect (the first day of the month of the first excise activity, Executive
   Regulation Art. 3), and the activities: importer, producer, stockpiler, warehouse keeper. Events before
   the registration date are not counted.
2. **Excise goods** (item form): the category, the designated retail sales price, and what the rate needs.
   Excise goods must track stock.
3. **Designated zones** (Inventory → Locations): tick "designated zone" and enter the FTA zone number. Tick
   "releases go through customs" for a fenced free zone. Goods held in a zone are duty suspended.
4. **Movements**: when you receive excise goods, say whether it is an import or production. When you
   write goods off, say why (see [Taxable events](#taxable-events-and-deductions)).

### Judgements the app asks for

The law needs some decisions the software cannot make. Fiscenvo asks for them instead of guessing.

| Question | Where | Why |
| -------- | ----- | --- |
| Do you keep proof of export? | Excise settings | Excise paid on exported goods is deductible only with the evidence the Executive Regulation (Art. 16) asks for. Invoices issued from 14 December 2026 on are decided one by one by their own export evidence (below); the switch decides only for invoices issued before, so filed returns keep their figures. Off: those exports are listed in the return checks, not deducted. |
| Is a shortage excused? | The movement's excise event (`lost` or `destroyed`) | A shortage in a zone is a release unless the FTA was notified within 30 days with a cause, or it is a [natural shortage](#natural-shortage) that meets the FTA's conditions; destruction needs FTA approval (Executive Regulation Art. 12). What a stock count finds short in a zone is recorded as `lost`, less what it finds of the same item under another batch or bin there: record an excused shortage as a `destroyed` adjustment before approving the count. VAT has no such excuse: where no VAT was paid on the goods, any shortage is an import (VAT Executive Regulation Art. 51(9)(b)), so the VAT return names the items of `destroyed` adjustments too (`designated_zone_shortage`); nothing is due there on goods really destroyed. |
| Does the zone release through customs? | The location | EX200 box 4 (with customs clearance) or box 3 (without). |
| How much was stockpiled? | Each return, box 5 | Tax on stockpiling is due only on excess stock: above the average monthly stock of the last 12 months, or above two months of average sales (Executive Regulation Art. 11, form EX203D). |
| Sugar content | The item | From an accepted laboratory report. Left empty (no accepted report), the highest band applies (Cabinet Decision No. 197 of 2025, Art. 13(4)). The ready-to-drink volume is always required for drinks. |

## Rates

Cabinet Decision No. 197 of 2025, Art. 10, from 1 January 2026:

| Category | Rate |
| -------- | ---- |
| Cigarettes, other tobacco products (water-pipe and similar) | 100% of the excise price |
| Liquids used in electronic smoking devices | 100% |
| Electronic smoking devices and tools | 100% |
| Energy drinks | 100% |
| Sweetened drinks, 8 g or more of sugar and other sweeteners per 100 ml | AED 1.09 per litre |
| Sweetened drinks, 5 g to under 8 g | AED 0.79 per litre |
| Sweetened drinks, under 5 g, or artificial sweeteners only | AED 0 per litre |

- Before 2026, carbonated and sweetened drinks paid 50% (Cabinet Decision No. 52 of 2019). Carbonated
  drinks are no longer a category: since 1 January 2026 they are taxed only as sweetened drinks, by their
  sugar. The `carbonated` category stays for earlier periods.
- Drinks taxed at AED 0 are still excise goods and are still declared.
- The volume is the ready-to-drink volume. For concentrates and powders it is the volume once prepared as
  the producer instructs (Art. 10(2)). Without instructions, the FTA counts 20 ml per gram of sugar
  (FTA Decision No. 10 of 2025); the user enters the result.
- **Excise price** (ad valorem goods, Art. 11): the higher of the FTA standard price list price (when the
  item is listed) and the designated retail sales price less the tax included in it. At 100% the tax is
  half the designated retail sales price.
- **Designated retail sales price** (Art. 12): the higher of the recommended retail price and the average
  market retail price, both without VAT and with excise included. The invoice's sale price is not the
  excise price. If you sell above the registered price, the market average may change it: update the item.
- **Minimum excise price**: AED 0.4 per cigarette and AED 0.1 per gram of water-pipe and similar tobacco
  since 1 December 2019 (Cabinet Decision No. 55 of 2019, Art. 2); AED 1 per ml of e-liquid added from
  1 September 2026 by Cabinet Decision No. 137 of 2026 (Art. 2), which replaced it. The item's "content
  per unit" holds the number of cigarettes, grams or ml, and is required for cigarettes, tobacco and e-liquids
  (`422 excise.content`). Example (tested): 10 ml of e-liquid at a designated price of AED 6 is taxed on the AED 10
  minimum from 1 September 2026 and on half of 6 the day before. Goods of these categories saved before the content
  was required are listed by the return's `excise_content_missing` check, and a registered company's movements,
  transfers, counts and invoices of them dated from the start of their minimum price are refused (`422
  excise.content: required`) until the content is entered. Entering it is refused only when it would change the tax
  of a filed return or closed books (`409 excise_filed`); devices and drinks have no minimum.
- **Rounding** (Art. 10(4)): the tax of one unit is rounded to four decimals, then the total to the fils, both
  half away from zero, as VAT rounds ("simple arithmetic rules", RD Appendix 2): 0.355 l × AED 0.79 = 0.28045
  gives 0.2805. Until December 2026 the four decimals rounded a midpoint to even (0.2804): the movements of a
  company through its last Excise return approved, submitted or filed by then, or the end of books already
  closed then, keep that rounding. Migration 0523 supplements 0097 (`companies.excise_half_up_from`).
  Restoring a backup made before 0097 applies the same rule to the restored closures and Excise returns.
  Backups that already carry a rounding date (including an explicit null) keep their recorded setting.
  It uses the close history to exclude later closures and stops before an approval made under the new
  rule. Approved returns also keep their frozen figures whatever changes later.

## Taxable events and deductions

The tax is due when goods are released for consumption (Executive Regulation Art. 12) or imported
(Law Art. 10). Designated zones are treated as outside the State (Law Art. 13). Each event goes to a box
of the EX200 return.

| What happens | In Fiscenvo | Excise | Box |
| ------------ | ----------- | ------ | --- |
| Import into a duty-paid location | Receipt, event `import` (optional customs declaration number) | Due | 1 |
| Import into a designated zone | Receipt, event `import`, at the zone | Suspended | – |
| Production at a duty-paid location (goods ready for retail sale) | Receipt, event `production` | Due | 2 |
| Production in a designated zone | Receipt, event `production`, at the zone | Suspended | – |
| Goods leave a zone for a duty-paid location | Transfer zone → other location, on the sent date | Due | 3 or 4 |
| Sale in the UAE from a zone | Delivery in the UAE from the zone, including to a foreign buyer | Due | 3 or 4 |
| Consumption or an unexcused shortage in a zone (also a stock count shortage there) | Adjustment, event `consumed` or `lost`, at the zone | Due | 3 (nothing crosses customs) |
| Destroyed with approval, a notified shortage, or a [natural shortage](#natural-shortage) within the reported percentage and declared | Adjustment, event `destroyed` | None | – |
| Natural shortage without a valid report or a declaration, or above the reported percentage | Adjustment, event `lost`, at the zone | Due | 3 |
| Transfer between zones | Transfer zone → zone | Suspended (Law Art. 14) | – |
| Export from a zone | Delivery abroad from the zone with evidence under ER Art. 14 | Suspended | – |
| Export of duty-paid goods | Delivery abroad from a duty-paid location, with its own complete export evidence (invoices issued before 14 December 2026: proof of export on) | Deductible (Law Art. 16(1)(a)), on the release date | 7 |
| Duty-paid goods used to make other excise goods | Adjustment, event `input`, at a duty-paid location | Deductible (Law Art. 16(1)(b)) | 7 |
| Duty-paid goods brought into a zone | Transfer duty-paid location → zone, on the received date | Deductible (EX202A "Enter DZ") | 7 |
| Goods received on a purchase order from abroad | The receipt says `import` or `duty_paid` for each line ([PURCHASING.md](PURCHASING.md#purchase-orders)) | As an import or a duty-paid purchase | 1 or – |
| Purchase of duty-paid goods from a registered supplier | Receipt with no excise event | Nothing more; excise is in the price | – |
| Stockpiling | EX203D schedule or manual totals | Due | 5 |
| Other deductible tax: a rate fall (Law Art. 16(1)(c)), tax paid in error, the 2026 sugar transition (FTA Decision No. 11 of 2025) | Entered on the return | Deductible | 7 |

Notes:

- For newly issued invoices, record the day goods leave stock in `stock_release_date` (Law Art. 10).
  Only a sale moving tracked stock or kit components records a dispatch. Services and non-stock items
  keep their ordinary posting dates.
  The default is the delivery date, then supply date, then issue date. The same day governs lots, stock
  cost, Excise, filing locks and Excise FAF supplies. Previously issued documents and credit notes retain
  their issue-day movements. The VAT tax point is independent.
- Use the delivery address for the physical destination. Without a separate address, identify an export to
  the overseas buyer with the export flag or complete evidence on the zero-rated invoice. A foreign billing
  address alone is insufficient. A zone exit counts as a release until the export is evidenced. Customs
  suspension can support an exempt zone export under ER Art. 14. For duty-paid goods, ER Art. 16(6)
  requires customs and commercial evidence or a shipping certificate and official evidence.
- Migration 0521 preserves the previous destination and inventory rules through the last approved,
  submitted or filed period or closed day, whichever is later. Older backups use the same cut-off.
- An export's evidence is the VAT one ([TAX-FILING.md](TAX-FILING.md#exports)), recorded on the invoice after issue.
  It counts for excise when it is complete while the excise period of release and the books on that day are
  open (`export_evidence.excise_deducted`): two identical exports, one with its evidence, deduct only that one.
  Evidence completed after that period was filed deducts nothing there: claim it in box 7 of a later return. Removing
  the evidence of a deduction already in a filed period is refused (`409 period_locked`).
- [Excise Executive Regulation](https://mof.gov.ae/wp-content/uploads/2025/12/Cabinet-Decision-No-37-of-2017-on-the-Executive-Regulation-of-Federal-Decree-Law-No-7-of-2017-on-Excise-Tax-and-its-amendments-en.pdf)
  Art. 16(1)–(4) limits relief to duty paid on the same goods, in the period of entitlement or the next.
  New imports, production and releases into stock keep the unit duty at entry. The company key lets the
  app reconstruct older sealed receipts on demand. Migration 0190 preserves the old calculation through
  the last locked date. Filed returns retain their snapshots.
- Ordinary issues and eligible deductions consume the named batch first, otherwise the earliest
  duty-paid stock of that item in the issuing warehouse. A transfer reserves the same layers while in
  transit. The receiving warehouse can use those layers from receipt. The legs of transfers on one day count in the order
  they were sent and received, as in stock costing, whichever was drafted first (days before a company's
  `ledger_rules2_from`, closed or approved when the rule came, keep the order of drafting). Entry into a zone consumes them,
  and a fresh release starts a new layer at the duty paid then. Remaining quantity and tax in fils limit each claim. Inspect `paid_layers` for the
  receipt, lot, quantity, tax and declaration file. A thousand 330 ml cans taxed at AED 1 each in
  December 2025 still support AED 1,000 on export after the 1 January 2026 sugar change (CD 197/2025).
- For a duty-paid purchase from a registered supplier, record `supplier_excise_declaration` with AED
  `per_unit` and `file` (an existing company file ID) on the receipt. The selected `version_id`, or the
  current version if omitted, is fixed when posting. The file and all its versions are protected
  from deletion and purge. Restore rebuilds these links before committing the company data.
  For older receipts the app checks the version current when they were
  recorded. Missing evidence cannot support a new deduction. Keep the invoice and evidence
  identifying the same goods. Opening stock takes the same declaration for the duty paid on it before the books
  started here. Unsupported units contribute zero and trigger `excise_deduction_evidence_missing`.
  Check the declaration and continued availability of evidence before claiming.
- The tax of an approved EX203D joins the duty paid on the units of its item on hand as that day began, those on their way between
  warehouses included, an even share each (`stockpile_tax` in `paid_layers`). A later export, entry into a zone or use in other
  excise goods gives it back with the duty of the receipt (Executive Regulation Art. 16(2): "the Tax previously paid on the same
  goods"). 500 units imported at AED 3, AED 2,100 of box 5 when the tax rose to AED 10, all exported: 1,500 + 2,100 = AED 3,600 in box 7.
  The return holding the schedule counts it as saved, later returns once it is approved. A schedule corrected by a voluntary
  disclosure keeps its approved figures here: enter the difference in manual box 7. Units bought before the excise registration have no recorded
  duty and give nothing back by themselves. The ledger, the return and the audit file read these deductions the same way.
  The app does not know which units a schedule left out (`excluded`), so they take their share like the others: of 500 units with 100
  left out and AED 1,400 charged, 100 exported give back 280 of it, also when they are the ones left out and paid none. The return
  that deducts such goods says so (`excise_excluded_units_deducted`): correct box 7 by hand. Deductions of days before a company's `ledger_rules2_from` keep the receipts' duty alone.
- Manual box 7 remains available for price or rate falls and the additional sugar transition relief
  (FTA Decision 11/2025 Arts. 2–3, including the laboratory report and January–June 2026 window).
  Check prior claims before entering adjustments. The resulting box cannot be negative.
- Only documents that move goods count: invoices, and credit notes for a cancelled supply or returned
  goods (VAT Law Art. 61(1)(a) and (d)). Debit notes and credit notes that only change the price or the
  tax are no release, deduction, zone movement or stamp need. This is decided once when the document
  is issued and kept on it (`moves_goods`), and stock uses the same answer ([ITEMS.md](ITEMS.md#valuation)).
  An invoice credited and re-issued with the same goods released them once: the copy releases nothing
  ([E-INVOICING.md](E-INVOICING.md#credit-and-re-issue)).
  Documents issued before it was recorded keep their old meaning (every credit note took goods back), so
  filed periods never change.
- A goods return restores the original receipt, batch and remaining paid duty from the invoices named
  in the credit note, in reference order. A partial backup restore reconnects every credited invoice.
  The return gives no immediate deduction. A later documented export
  can use that duty once. Price-only credits, quantities beyond the sale and units already deducted
  cannot create paid duty. Review returns of released goods under `excise_credit_notes`.
- The duty status of a location applies to its whole history. Once an excise return is filed, a location
  cannot be turned into a zone or back, nor change whether it clears customs (box 3 or 4)
  (`409 excise_filed`); add a new location instead.
- The excise data of an item that is in a filed return cannot change (`409 excise_filed`): a new
  designated price is a new item, as on EmaraTax, where each item code carries its price. The stamp flag
  stays editable. Making an item excise goods, or tracking its stock, is refused the same way when its
  earlier movements and sales would land in a filed return.
- The registration settings (registered, its date, export evidence) change only where no event of a
  filed return moves (`409 excise_filed`), registering from an earlier date included.
- An EX203D whose tax the deductions of a later filed month, or of a month whose books are closed (its own too), give back is not
  reopened, and one that would change such a month is not approved (`409 schedule_in_use`, naming the month). If only the
  books are closed, reopen them first. Else correct an approved schedule by a voluntary disclosure or in a later
  return; for a new one enter the tax in box 5 by hand, and what the filed month should have given back in a correction of box 7.
- Closed books ([LEDGER.md](LEDGER.md#closing-the-books)) count as filed for the points on locations, items and settings: excise events
  post to the ledger, so none dated on or before the close date may move.

### Natural shortage

Evaporation, residues that cannot be recovered and the like, in a designated zone, are no release only when all of these hold
(Executive Regulation Art. 12(5)(b); FTA Decision No. 6 of 2025 as amended by No. 1 of 2026, EXTP014):
- a laboratory the FTA approved (an Independent Competent Entity) has issued a report with the percentage for the goods, and
  the report is valid. It lasts one year; apply for the next one within 30 Business Days of its expiry, otherwise the shortage
  between the expiry and the new report is taxed. A change of operations that moves the percentage is notified within 20
  Business Days;
- the shortage is declared to the FTA on EmaraTax, and the evidence is kept;
- it is within the percentage of the report. What is above it is released for consumption.

Transition: reports issued within 12 months from 1 July 2025 and applied for by 31 March 2026 are valid until 30 June 2027.

Record the part that meets the conditions as `destroyed` and the rest as `lost`. The app does not keep the report or check the
percentage: 100 litres lost without a valid report at AED 1.09 a litre are AED 109 as `lost` and nothing as `destroyed`.
Losses from negligence, theft or inefficiency are never natural.

## Return

The tax period is the calendar month (Executive Regulation Art. 17). The return and the payment are due by
the 15th day after the month (Art. 18(2) and 19(2)), moved to the next working day when it falls on a
weekend. Excise returns use the same workflow as VAT and Corporate Tax returns
([TAX-FILING.md](TAX-FILING.md)): checklist, review request, AI review, admin approval (a frozen snapshot),
mark as filed, exports.

The figures follow the EmaraTax EX200 form. Each row has the value of the excise goods (at the designated
retail sales price) and the excise tax:

| Box | Row |
| --- | --- |
| 1 | Excise Tax due on the import of excise goods |
| 2 | Excise Tax due on the production of excise goods |
| 3 | Release from a designated zone, not requiring customs clearance |
| 4 | Release from a designated zone, requiring customs clearance |
| 5 | Stockpiling from EX203D or manual totals |
| 6 | Total due (1 to 5) |
| 7 | Deductible Excise Tax (derived, plus or minus what you enter; never below zero) |
| 8 | Payable (6 − 7). Below zero, the excess is carried forward (Law Art. 20). |

A voluntary disclosure starts from the last submitted correction, or the filed return for the
first correction. It recomputes box 8 and its excess together. A zero or positive balance clears
the carry-forward. Corrected box 7 cannot be negative, including when another correction was
submitted after this draft was approved.

**Stockpiling (EX203D).** When a tax rate rises, or goods become excise goods, the goods a business holds beyond its
usual stock are taxed on the difference (Executive Regulation Art. 11, as amended by Cabinet Decision 108/2023). On
the return of that month, **Stockpiling (EX203D)** lists stock-tracked excise goods. Reopening an
approved return refreshes the list. The schedule takes each affected item (stock-tracked excise goods) with the day
the tax rose, the tax already paid per unit and any units to exclude, and works out from its stock history outside
designated zones (goods on their way between two of the company's warehouses included: they stay its own; a transfer out
of a zone counts from its dispatch, when the goods are released, one into a zone until it arrives):

- the units held on that day and acquired before it (Art. 11(2)(a), (c));
- the average monthly stock: the stock at the end of each of the 12 months before that day, over 12 (Art. 11(2)(b));
- the units sold in those 12 months; when the stock is above two months of average sales (sales over 6), the
  excess is the stock above two months of sales instead (Art. 11(3)); without audited stock records, the whole stock
  (Art. 11(4)-(5));
- the excess units times the designated retail price (value) and times the new unit tax less the tax already paid
  (tax), totalled by category into box 5.

Exclusions (stock whose tax was paid, exempted, returned or deferred, or not for sale in the UAE: Art. 11(1)) need
a reason, and so does a schedule without audited records. Example (test `stockpile_and_accepted_sugar_evidence`):
20 cans of an energy drink (AED 10, tax AED 5 a can) received the day before, 2 excluded, AED 4 paid: 18 units, value
AED 180, tax AED 18; with 20 litres of a sweetened drink without a laboratory report (AED 1.09 a litre, AED 1 paid):
AED 1.80; box 5 AED 240.00 and AED 19.80. A schedule replaces box 5 entered by hand (both: `422 adjustments.5:
duplicate`); delete its rows to enter an outside computation instead.

An approved EX203D protects its items’ Excise classifications even if all the stock was acquired
before registration. Filed EX200 views and exports read the approved declarations directly. A later
catalogue change or end of Excise registration cannot prevent access to that archive.

**Sugar evidence.** A sweetened drink is taxed below the highest band only with a laboratory report the FTA accepted
(Cabinet Decision 197/2025 Art. 13(4); FTA Decision 11/2025 Art. 1: a report of an accredited laboratory): upload it
to Files, pick it on the item, confirm the laboratory is accredited and enter the day the FTA accepted it. From
1 January 2026 a recorded sugar value below 8 g counts from that day; before it, and without a report, the drink is
taxed at AED 1.09 a litre. A report accepted later reclassifies the item's open movements from that day, never a filed
excise return or closed books (`409 excise_filed`); the file cannot be deleted while an item relies on it
(`409 file_in_use`). Periods filed or closed before this rule keep the values they were filed with. The deduction of
Art. 2 of FTA Decision 11/2025 for drinks taxed in the highest band covered tax periods up to 30 June 2026 only, so
no schedule is built for it.

On EmaraTax, boxes 1 to 5 and 7 are filled from the declarations the company submits during the month.
The return page lists them so they can be declared and checked:

| Tab | EmaraTax form |
| --- | ------------- |
| Imports | EX201 import declaration (box 1; releases through customs, box 4) |
| Production | EX202B producer declaration (box 2) |
| Releases | EX202A designated zone reporting (box 3) |
| Deductible | EX203 deductible declaration (box 7) |
| Zone movements | EX202A movement types for each zone: import to the zone, production in the zone, enter the zone, release to free circulation, transfer to another zone, transfer for export, consumption, losses |

Each line has the item code (SKU), the designated price and the quantity, as the declarations ask.

Checklist: `movements_complete`, `zones_reconciled`, `deductions_evidenced`, `stockpiling_reviewed`,
`figures_reconciled`. Checks: `excise_credit_notes`, `excise_drafts`, `excise_exports_not_deducted`,
`excise_stamp_overrides`, `excise_correction_needs_voluntary_disclosure`, `excise_foreign_receipts` (excise goods
received on an order from a supplier abroad without saying who paid their excise: an import is missing from box 1; its
references are the orders), `excise_cut_over_in_period` (the company moved here within the month: record the movements
before that day with their own dates).

**Corrections of earlier months.** A filed month is locked, so an import or release it missed is corrected in a later
return (Executive Regulation of the Tax Procedures Law Art. 10(1)(b)): `corrections` on `PUT /filings/excise/:start`
are rows `{ period, box, amount, vat, note }` with the month's first day (another day is refused, `422
corrections.N.period: out_of_range`), a box (1 to 5, or 7 for deductible tax), the value and the tax. They add to that
box and to the totals. Above AED 10,000 of net tax for one month, more or less tax alike (the in-return route is for
errors of AED 10,000 or less, as for VAT), the check `excise_correction_needs_voluntary_disclosure` blocks approval: a
[voluntary
disclosure](TAX-FILING.md#voluntary-disclosures) corrects it. The Excise FAF lists boxes 1 and 4 with the purchases and
boxes 3 and 7 with the supplies (`T`, `D`), dated on the last day of the reporting return; production (box 2) is in the
Stock File and stockpiling (box 5) has no listing, so theirs are in the return only; a submitted voluntary disclosure
of an excise month is listed the same way, on the day it was submitted. EmaraTax's EX200 has no separate field for
them: they are declared in the boxes themselves.

Exports: JSON (`form: "EX200"`, with the excise TRN), CSV, XLSX and PDF. The table exports have the
boxes followed by every declaration line. Every file is sealed and can be checked in **Tax → Check a return file**
([TAX-FILING.md](TAX-FILING.md#return-files)).

### Period lock

Once an excise return is filed, nothing about excise goods dated in that month can change. Stock
movements, transfers sent, received or cancelled, stock count approvals and invoices are refused with
`409 period_locked` when they touch excise goods. Documents without excise goods are not affected; they
follow the VAT period lock.

### Transfers and the FTA's reference

A transfer in or out of a designated zone takes the FTA's reference for the movement (its declaration or licence
reference, `fta_reference`, up to 50 characters): on the draft, or on the transfer once sent or received, when it
is the only change (the rest of a sent transfer stays as it is, `409 status`). The Excise FAF writes it as
TransferID and keeps our own number (`TR-…`) in MovementDetails; a zone transfer without one keeps our number and
the FAF check warns (`zone_transfer_reference_missing`, `transfers_without_reference`).

## Ledger

| Event | Debit | Credit |
| ----- | ----- | ------ |
| Excise due (boxes 1 to 4) | 5150 Excise tax | 2150 Excise tax payable |
| Excise deductible (box 7, derived) | 2150 Excise tax payable | 5150 Excise tax |
| Excise on goods that stay in stock (import, production, release to an own location) | 1200 Inventory | 5150 Excise tax |
| Duty-paid goods brought into a zone | 5150 Excise tax | 1200 Inventory |
| Goods produced (receipt, event `production`), at the cost entered | 1200 Inventory | 5180 Production costs absorbed |
| Payment to the FTA | 2150 Excise tax payable (reconcile the bank line to it) | Bank |

- IAS 2.10–11 counts non-recoverable taxes paid to acquire or produce inventories in their cost. So excise
  on goods that stay in stock moves from 5150 into Inventory, through the stock valuation. The weighted
  average then carries it into cost of sales when the goods are sold. With no units on hand, it stays in
  5150, and so does the share of an import's or production's units sold before they were recorded (5 of 10 cans sold
  short: half the duty). Excise due on a sale from a zone is a cost of that sale and stays in 5150.
- **Limit:** with one average cost per item for the whole company ([ITEMS.md](ITEMS.md#valuation)), excise
  capitalised on duty-paid units is shared with the units still in a zone. Choose per-location costing
  ([ITEMS.md](ITEMS.md#costing-per-location)) to keep it with the duty-paid units. On a transfer out
  of a zone the duty joins those units in transit when dispatched and arrives with them, even on a
  same-day transfer. On entry into a zone the deduction reduces the transferred cost on arrival.
- Excise goods are never kit components and are never assembled or taken apart by an assembly order
  (`422 components.<i>.item_id`, `item_id: invalid`): their production and use as inputs are excise events, recorded
  as receipts (`production`) and adjustments (`input`). They can be tracked by batch or serial like other goods;
  name the batch on both the sale and the return to keep the chain of evidence.
- **Producers.** Materials used are written off with a negative adjustment (5100 Stock adjustments; event `input` for
  duty-paid excise goods) and the batch is received with event `production` at its full cost, which 5180 absorbs. AED 800
  of materials in a batch worth AED 1,000 leaves AED 800 in 5100 and AED 1,000 credit in 5180: the AED 200 between them is the
  labour and overhead taken out of the period's expenses (IAS 2.10 and 2.12). No supplier is owed the batch, so it
  takes no `expense_id`. Production recorded by earlier versions stays in 2000 Payables: move it with a journal, Dr 2000 /
  Cr 5180, dated after the closed books.
- Stockpiling (box 5) and the extra deductions entered on the return are not posted. Record a journal for
  them. What box 7 gives back of an approved EX203D is posted (Dr 2150 / Cr 5150) and never lowers the cost of stock,
  so debit box 5 to 5150.

## Digital tax stamps

Cabinet Decision No. 42 of 2018 requires marking of the tobacco products the FTA designates. Today these are
normal and heated cigarettes (FTA Decision No. 3 of 2018: no unmarked supply since 1 August 2019) and
water-pipe tobacco (FTA Decision No. 2 of 2019: no unmarked supply, storage or possession since
1 January 2021). Both are in the current definition (FTA Decision No. 3 of 2021, as amended by No. 18 of 2026).
Electronic smoking devices and liquids are not designated. The producer applies the stamps, in the UAE
factory or abroad before import (Cabinet Decision No. 42 of 2018, Art. 3). Handling unmarked goods costs
AED 50,000 plus 50% of the tax (Cabinet Resolution No. 33 of 2019).

What Fiscenvo does:

- **Which goods**: the item's "needs digital tax stamps" flag. It is ticked by default for cigarettes; tick
  it for water-pipe tobacco.
- **Stamp ranges** (Tax → Excise → Digital tax stamps): first and last serial, which must have the same
  prefix and a numeric tail of the same length. Also the stamp order, the date applied, the batch (the
  receipt, production or opening stock they went on) and the cost. Ranges never overlap, and the stamps
  on one batch never exceed its quantity. Ranges are sealed with the company key. Search finds the range
  that holds a serial, or an order or note; the list downloads as CSV, XLSX or PDF. The FAF has no field
  for stamps, so they are not in it.
- **The rule**: goods that need stamps leave a designated zone (transfer sent) or are sold in the UAE
  (invoice issued) only while the stamps recorded for the item cover every unit put on the market so far.
  A unit counts once, whether it was released from a zone or sold from a duty-paid location. Otherwise:
  `409 stamps_missing`, with the item and the number of units short. Issues, releases and new ranges
  of a company are checked one at a time, so two tills selling the last stamped units, or two people
  recording the same range, never both pass.
- **Override**: for an exceptional case, an owner or admin allows one draft invoice or transfer, with a
  reason (5–500 characters). The reason is sealed with the company data. The audit log records
  `excise.stamp_override` with the override and document ids only. The return lists overridden
  documents (`excise_stamp_overrides`). API tokens need the `full` scope. The units an allowed document
  put on the market count against the next sale or release, but a document that puts none (an export,
  a return, a move into a zone) is never held up by that shortfall.
- **Cost**: the FTA fee is AED 0.084 a stamp, falling to AED 0.036 from 1 January 2027 (FTA Decision No. 18
  of 2026). Book the purchase under the expense category **Digital tax stamps** (account 5160). Enter its
  cost on the stamp range: the cost then moves into the stock value of the item (Dr 1200 / Cr 5160).
  Stamps are a cost of bringing the goods to a saleable condition (IAS 2.10). Without units on hand the
  cost stays in 5160.
- **Which units count** (CD 42/2018 Arts. 2–3): a range tied to a receipt covers only units from that
  receipt. Enter the actual date of application. A later date does not cover an earlier release.
  A sale is released on its stock release date when one is entered (goods that left before the invoice),
  as every excise event dates it, not on the invoice date (test `stamps_are_checked_on_the_release_day`).
  Imported designated goods must already be marked before import. A release follows its batches
  or serials and bins from dispatch through arrival. A domestic sale draws on the stock at the
  selling location, so selling units already released needs no further stamps. The same applies
  to a returned batch on any invoice the credit note names. An unrelated receipt, a sale before
  arrival or stock elsewhere cannot use that release.
  When stock shares a bin without distinct lot codes, the check counts separate receipts before
  relying on earlier releases. Use batch or serial tracking to distinguish the packs.

**Out of scope**: ordering stamps, and track-and-trace reporting. Orders go through the FTA's DTS Certify
system and the authorised supplier. Track-and-trace means reporting goods entering, moving and leaving in
the FTA system (Cabinet Decision No. 42 of 2018, Art. 4–6). That needs an accredited integration with the
FTA and the stamp operator, and it scans the codes on the packs. There is no public API for it, so
Fiscenvo keeps the bookkeeping only.

## API

All routes are under `/api/companies/:cid`.

| Method | Path | Role | |
| ------ | ---- | ---- | - |
| GET | `/excise/settings` | viewer | `{ registered, trn, registered_from, activities[], export_evidence }` |
| PUT | `/excise/settings` | admin | the same; `422` with `trn`, `registered_from`, `activities` required when registered |
| GET | `/excise/stamps?q=&item_id=&format=csv\|xlsx\|pdf` | viewer | `{ ranges: StampRange[], overrides: StampOverride[] }` (overrides for admins), newest first |
| POST | `/excise/stamps` | accountant | `{ item_id, movement_id?, first, last, order_ref?, date, cost?, expense_id?, notes? }` → `201 StampRange`; `422 first: overlaps`, `last: exceeds_batch`, `item_id: invalid` (no stamps needed) |
| POST | `/excise/stamps/override` | admin | `{ source_id, reason }` (a draft invoice or transfer) → `201` |
| GET … | `/filings/excise/:start` and the other filing routes | | see [API.md](API.md#filings-vat-corporate-tax-and-excise-tax-returns) |
| GET | `/faf/excise/check?from=&to=`, `/faf/excise?from=&to=` | accountant | the Excise FAF ([FAF.md](FAF.md#excise-tax-faf)) |

```ts
type ExciseItem = { category: 'cigarettes' | 'tobacco' | 'e_liquid' | 'e_device' | 'energy' | 'sweetened' | 'carbonated';
  retail_price: string;        // designated retail sales price per unit, AED, without VAT, excise included
  standard_price?: string;     // FTA standard price list, when listed
  content?: string;            // cigarettes, grams or ml per unit (minimum excise price)
  volume_l?: string;           // ready-to-drink litres per unit (sweetened and carbonated drinks: required)
  sugar_g?: string;            // g of sugar and other sweeteners per 100 ml; empty: the highest band
  lab_report?: { file_id: string; version_id: string; // the FTA-accepted laboratory report, a file and its version
    accepted_on: string; accredited: boolean } | null; //   (422 excise.lab_report: invalid: not in Files, not
                               //   accredited, no date or no sugar value); a lower band applies from accepted_on
  stamps: boolean };           // needs digital tax stamps
// ItemData.excise?: ExciseItem (track_stock required); Location.designated_zone?: string (≤ 20),
// Location.zone_customs: boolean; MovementData.excise?: 'import' | 'production' (receipts) |
// 'input' | 'consumed' | 'lost' | 'destroyed' (negative adjustments); MovementData.permit_no?: string (≤ 20);
// TransferInput.fta_reference?: string (≤ 50). `content` is required for cigarettes, tobacco and e_liquid.
```
