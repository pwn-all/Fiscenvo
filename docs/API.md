# HTTP API

All endpoints live under `/api` and exchange JSON (`Content-Type: application/json`).
Money, quantities and rates are **decimal strings** (`"1050.00"`), never floats.
Dates are `YYYY-MM-DD` in the years 1900–2199 (anything else is `invalid_date`), timestamps are RFC 3339 strings.

## Feature modules

Each module documents its own endpoints and behaviour:

| Module | Document |
| ------ | -------- |
| Ledger, reports, fixed assets and leases | [LEDGER.md](LEDGER.md) including `capital_scheme.first_use_year` on fixed assets (true for the Art. 58 first-use exceptions, default false for new schemes), [`GET /ledger/journals`](LEDGER.md#journals) (`reversal_pending` while a reversal awaits approval, `reversed` once posted), `GET /ledger/reports/statement?kind&from&to&columns\|compare&count&format` (profit and loss, classified balance sheet, cash flows, changes in equity, trial balance; [Financial statements](LEDGER.md#financial-statements)), `PUT /ledger/accounts/:code` (`{ subtype }`, [Account sub-types](LEDGER.md#account-sub-types)), `GET /ledger/reports/general-ledger?…&format=csv\|xlsx\|pdf`, `GET/POST /ledger/asset-classes`, `GET /ledger/fixed-assets/roll-forward`, `GET/POST /ledger/leases`, `POST /ledger/leases/:id/modify`, `DELETE /ledger/leases/:id` |
| Stock valuation and replenishment | [ITEMS.md](ITEMS.md) covers `POST /items/:id/movements` (value, supplier declaration) and `GET /stock/reorder` (demand and dates) |
| Budgets against actuals | [BUDGETS.md](BUDGETS.md) (a budget can be for one dimension value: `value_id`) |
| Tracking dimensions (branch, cost centre, department) and income accounts per invoice line | [DIMENSIONS.md](DIMENSIONS.md#api) (`GET/POST /dimensions`, `PUT /dimensions/:id`, `GET /ledger/reports/by-dimension`; `dims` on invoice, purchase, journal and bank lines and on items, customers, suppliers, employees, stock locations, fixed assets and leases; `account` on invoice lines, `sales_account` and `purchase_account` on items; `dimension` and `value` on the ledger reports) |
| Custom reports and scheduled management packs | [REPORTS.md](REPORTS.md) (`/custom-reports`, `/custom-reports/:id/run`, `/custom-reports/:id/export?format=csv\|xlsx\|pdf`, `/report-packs`, `/report-packs/:id/email`) |
| Group consolidation (account-level `/api/groups`), intercompany reconciliation and purchase drafts | [CONSOLIDATION.md](CONSOLIDATION.md) (`GET /api/groups/:id/intercompany?as_of=`, `POST /api/groups/:id/intercompany/:invoice_id/mirror`); VAT groups: [below](#vat-groups) |
| Corporate Tax computation | [CORPORATE-TAX.md](CORPORATE-TAX.md) (`PUT /filings/ct/:start` requires `ct.foreign_tax` by source for foreign credits, signed UAE dividends in `ct.exempt_income` on line 8, `ct.participations.exempt` on line 9 only, `GET/PUT /api/companies/:cid/ct-profile` with `exemption`, `bank_or_insurer`, `listed` (shares on a Recognised Stock Exchange: no continuity test, Art. 39(3), and no Market Value limit for Connected Persons, Art. 36(6)), `regulated` (under the regulatory oversight of a competent authority in the UAE: no Market Value limit, Art. 36(6)(b)), `interest_accounts`, `qfzp_activities`, `mne_group_revenue`, `realisation` (first-period choice, later changes including `withdrawn` require `approved_ref` and an open period, 409 `election_irrevocable`); `PUT /ct-profile/participations` (optional `exchange_on` for Art. 23(9), on or before acquisition); CT returns under `/filings/ct/:start` accept `ct: { basis, cash_basis_approved, basis_change_approved, loss_continuity, turnover, qfzp_conditions, foreign_tax, participation_income (optional issuer_deduction in AED per foreign dividend), ip_assets, audited, audit_opinion, auditor, qfzp_opex, qfzp_capex, rd }` and the adjustments `interest_specific` and `exempt_income_costs`, and show `ct.basis_change` (opening adjustment, 409 `ct_basis_approval_required` on approval without confirmation), `ct.interest`, `ct.interest_cap` (Schedule 19), `ct.foreign_credits` (applied `credit` and `unused` tax by source), `ct.participations`, `ct.realisation`, `ct.loss_transfers`, `ct.qfzp_schedule`, `ct.registration_waiver_by` on an explicit first period, `ct.tp_documentation`, `ct.transfer_pricing.applied` (`{ upward, downward }`: what taxable income holds of the market value differences, as the period deducts the costs and earns the income), `ct.tp_revenue_adjustment` (included in threshold revenue from 2026, excluded from the P&L), `ct.rd` (the R&D tax credit on projects marked `rd: { council_ref, approved_on }`; `ct.rd.accepted_late`: the FTA accepted a claim made after the due date, [CORPORATE-TAX.md](CORPORATE-TAX.md#rd-tax-credit)) and `ct.loss_continuity: {holds, register, listed}`: what Art. 39 continuity (for R&D credits, MD 24/2026 Art. 5) was taken as, and whether the shareholder register decided it while `loss_continuity` is unanswered; `ct.ct_result.continuity_cut`: the end of the latest earlier Tax Period the register fails from, the losses and R&D credits that arose then or before are lost). A loss transfer and a Small Business Relief election are mutually exclusive (409 `loss_transfer_under_sbr`). Approval rechecks both returns (409 `loss_transfer_changed`) |
| Tax Groups, transfer pricing disclosure, Qualifying Free Zone Persons | [CORPORATE-TAX.md](CORPORATE-TAX.md#api) (`PUT /ct-profile/related-parties` (`same_rate_uae_pe` on a foreign party excludes that establishment from the local file), `PUT /ct-profile/qfzp-rules`, `PUT /filings/ct/:start` with optional [Free Zone adjustments](CORPORATE-TAX.md#qualifying-free-zone-persons) (signed `qfzp_non_qualifying_income` before interest limitation and losses, `qfzp_interest_expense`, `qfzp_interest_income`, `qfzp_depreciation`), `GET/PUT /filings/ct/:start/classification` (with `tp_values`, `downward_approved` confirms evidence, unconfirmed decreases warn and remain deductible, `seller_taxed` confirms that the seller of an asset bought below market value taxed the difference, else nothing is taken off for it), `GET /filings/ct/:start/transfer-pricing`, `GET /filings/ct/:start/local-file` (both exports use `ct.transfer_pricing.parties`, 409 if an archived schedule cannot identify a party), `GET /filings/ct/:start/qfzp-evidence`, `PUT/DELETE /api/groups/:id/tax-group` (to admit another subsidiary, include the new company's ID in both `joined_on` with its FTA-approved first day and `ownership` with its percentage in the same PUT; one admitted again also in `pre_grouping_losses`, 0 too), `GET /api/groups/:id/tax-group/pre-grouping`, `GET /api/groups/:id/corporate-tax`, `POST/DELETE /api/groups/:id/corporate-tax/filed`, `POST /api/groups/:id/corporate-tax/disclosures`, `GET/PUT /api/groups/:id/loss-transfers` (nonzero transfers require `owner` and `held_since`, YYYY-MM-DD, 422 for a loss before the holding); a group with a Tax Group is kept by its companies, listed by `GET /api/groups` to every owner of all its members: [CONSOLIDATION.md](CONSOLIDATION.md#encryption)) Opening losses outside the taxable date range return 422 `opening_losses.N.origin_end`. Multinational members supply `ct.mne_prior_revenue` for the preceding fiscal year to assess Small Business Relief. Member lines show `attributable_income` after allocating the interest limitation, `net_interest` before carry and `interest_excluded` for banks and insurers. |
| Items and inventory: locations and bins, transfers, stock counts, reorder points, stock valuation, batches and serials, expiry, kits and assembly, landed costs, per-location costing | [ITEMS.md](ITEMS.md) (`/items`, `/items/:id/movements/:movement` (take back), `/items/:id/movements/:movement/bill`, `/stock`, `/stock/locations`, `/stock/settings`, `/stock/options`, `/stock/transfers`, `/stock/counts`, `/stock/reorder`, `/stock/reorder/orders`, `/stock/valuation?date=&location=&format=csv\|xlsx\|pdf`, `/items/:id/movements?location=&format=`, `/stock/lots`, `/stock/lots/trace`, `/stock/fefo`, `/stock/lookup`, `/stock/expiry`, `/stock/assemblies`, `/stock/assemblies/:id/cancel`, `/stock/landed-costs`, `/stock/landed-costs/expenses`, `/stock/landed-costs/:id/cancel`, `/stock/receipts`) |
| Point of sale: register sessions, sales (`session_id`, `client_id`, price preview, other currencies, offline VAT details), refunds (split cards, loyalty points for AED sales), card terminals, loyalty points (tender and `payment_means_text`), price lists, X/Z reports | [POS.md](POS.md#api) (`/pos`, `/pos/settings`, `/pos/loyalty?customer=`, `/pos/items`, `/pos/scan`, `/pos/customers`, `/pos/sessions`, `/pos/sessions/:id/{cash,close,void,report}`, `/pos/sales`, `/pos/sales/:id`, `/pos/sales/:id/refund`, `/pos/terminals`, `/pos/terminal/{sale,status,cancel,refund}`) |
| Projects, time tracking and timesheets (entry `updated_at`, explicit `reprice`, invoice `entry_versions`, purchase allocations and `409 project_work_changed` on restore or issue) | [PROJECTS.md](PROJECTS.md#api) |
| Time and attendance: schedules, calendar exceptions, clocking, corrections (`request_at` required on shift decisions), removed shift history (`deleted_shifts`), leave and balances, monthly timesheets, payroll suggestions, reports | [ATTENDANCE.md](ATTENDANCE.md#api) (`/attendance/me`, `/attendance/me/{punch,requests,leave}`, `/attendance/{settings,people/:id,holidays,team,shifts,leave,timesheets,timesheets/approved,report}`, `POST /payroll/runs/:id/attendance`) |
| Files: folders with access and retention, versions, links to records, search, shares, signature requests with the reviewed `version_id`, document requests (`/files`, `/files/folders`, `/files/links`, `/files/requests`, `/files/attachments`; public `/api/file-links/:id`) | [FILES.md](FILES.md#api) |
| Exchange rates: the Central Bank of the UAE's rate for VAT, the company's provider for the rest | [FX-RATES.md](FX-RATES.md) ([endpoints](#exchange-rates): `GET /fx`, `GET/PUT /fx-settings`, `POST /fx-settings/test`) |
| CRM (deals, pipeline, tasks due on a day or at a time, customer timeline), contracts, bank payment justification | [CRM.md](CRM.md) (`/crm/*`, `/customers/:id/timeline`, `/contracts`, `/justification`) |
| Notification bell: the member's tasks due today or earlier, dashboard notices, deliveries to invoice (`to_invoice: { count, overdue }`), e-invoices refused or queued (`einvoices: { refused, queued }`), what the last fetch of received e-invoices could not bring in (`einvoices_in`: [INBOUND.md](INBOUND.md#api)), attendance reminders and requests, employee documents expiring or to approve (`hr_documents`), cheques to deposit or fund within a week, stale and bounced (`cheques: { to_deposit, to_fund, stale, bounced }`) | [CRM.md](CRM.md#notification-bell) (`GET /notifications?notices=true`; [ATTENDANCE.md](ATTENDANCE.md#notification-bell)) |
| Importing a CRM from Salesforce, HubSpot, Zoho CRM, Pipedrive, Dynamics 365, Freshsales, Bitrix24, Kommo or CSV | [CRM-IMPORT.md](CRM-IMPORT.md#api) (`/crm/import`, `/crm/import/connect`, `/crm/import/jobs/:id`, `/crm/import/jobs/:id/callback`) |
| Quotes, recurring invoices, subscriptions (proration by VAT category on the scheduled invoice or separate drafts, `updated_at` on schedule edits, cancellation, MRR and ARR through the final service period), email, share links, reminders, proforma invoices, the Dirham sign | [SALES.md](SALES.md) (`POST /recurring/:id/change`, `POST /recurring/:id/cancel`, `GET /reports/mrr?from=&to=&format=`, `GET /quotes/:id/pdf?proforma=1`, `POST /quotes/:id/share?proforma=1`, `CompanyProfile.dirham_sign`) |
| Price lists: percent off or on the catalogue, item prices by quantity, validity, per customer and register | [ITEMS.md](ITEMS.md#price-lists) (`/price-lists`, `/price-lists/:id`, `GET /items/:id/price?customer=&quantity=&date=`; `Customer.price_list_id`) |
| Cash-flow forecast (13 weeks or 6 months), what-if items and scenarios, low-balance alert | [REPORTS.md](REPORTS.md#cash-flow-forecast) (`GET /ledger/reports/cash-forecast?weeks=&months=&delay=&scenario=&format=`, `/ledger/forecast-items`, `/ledger/forecast-items/:id`, `GET/PUT /ledger/forecast-settings`; pack statement `cash_forecast`) |
| Retention and progress billing (payment certificates, variations, retention released or written off, subcontractors' retention) | [SALES-ORDERS.md](SALES-ORDERS.md#progress-billing-certificates) (`POST /sales-orders/:id/invoice` with `percent` or `lines`, `POST /sales-orders/:id/variation`, `POST /invoices/:id/retention/{release,write-off}`, `DELETE /invoices/:id/retention/:event`, `GET /reports/retention`, `GET /sales-orders/report?view=progress`; bills: `POST /expenses/:id/retention`, `POST /expenses/:id/retention/release`, [PURCHASING.md](PURCHASING.md#retention)) |
| Sales orders, delivery notes (one invoice per delivery day, proof of delivery, 14-day VAT invoice deadline), deposits (tax invoices for advances) | [SALES-ORDERS.md](SALES-ORDERS.md#api) (`/sales-orders`, `/sales-orders/:id/{status,deliver,invoice,deposit,pdf,share,email,sales}`, `/sales-orders/report?view=open\|backlog\|uninvoiced&format=`, `/quotes/:id/order`, `/delivery-notes`, `/delivery-notes/:id/{deliver,cancel,proof,invoice,pdf,share,email,sales}`) |
| Customer portal (`/customers/:id/portal`, `/customers/:id/portal/email`; public `/api/portal/:id`, `/api/portal/:id/files/:doc`, `/api/portal/:id/quotes/:quote`) | [PORTAL.md](PORTAL.md#api) |
| Getting paid: statements of customers and suppliers, ageing tied to 1100 and 2000, credit limits and holds, WhatsApp sends, reminder pauses (levels: [SALES.md](SALES.md#payment-reminders)) | [STATEMENTS.md](STATEMENTS.md#api) (`/customers/:id/statement?format=`, `/customers/:id/statement/email`, `/suppliers/:id/statement`, `/statements/email`, `/ledger/reports/aged-receivables`, `/ledger/reports/aged-payables`, `/invoices/:id/whatsapp`, `/quotes/:id/whatsapp`, `/sales-orders/:id/whatsapp`, `/delivery-notes/:id/whatsapp`, `/customers/:id/portal/whatsapp`, `PUT /invoices/:id/reminders`; sales settings `statements` and `credit`) |
| Open invoices and bills at a cut-over from a spreadsheet (owner or admin, session only) | [MIGRATION.md](MIGRATION.md#open-items-from-a-spreadsheet) (`POST /opening-items/preview`, `POST /opening-items/import`, `POST /opening-items/:id/delete`, `POST /opening-items/cutover`) |
| Cheques received and issued (post-dated cheques, repeated collections with `prior` clearings and `residual`, totals in each direction’s `currencies` array), cheque books and printing | [BANK.md](BANK.md#api) (<a id="cheques"></a>`/cheques`, `/cheques/schedule`, `/cheques/:id`, `/cheques/:id/{deposit,clear,bounce,partial,undo_partial,return,cancel,allocate,replace}`, `POST /cheques/print` (API tokens: `full`), `/bank/cheque-books`, `/bank/cheque-books/:id`, `/bank/cheque-books/:id/{void,calibration}`; bank matches `{ links: [{ kind: "cheque", id }] }`; supplier payment batches `method: "cheque"`) |
| Receipt and payment vouchers for actual payments, the amount in words | [SALES.md](SALES.md#vouchers) (`GET /invoices/:id/payments/:pid/voucher[?format=json]`, `GET /expenses/:id/voucher[?payment_id=&format=json]`: the PDF, numbered `RV-`/`PV-` once when first printed, by a member who records payments: `409 voucher_not_numbered` for a viewer, an auditor or a read token; `totals.words: { en, ar }` on invoices, quotes and orders, printed when `CompanyProfile.amount_in_words`) |
| Bank accounts (and credit cards) and reconciliation | [BANK.md](BANK.md) (`kind: "card"` accounts, `kind: "clearing"` payment-provider accounts, OFX and QIF imports, `{ links: [{ kind: "batch", id }] }` for supplier payment batches, `payment` (with `payment_id`) for payments already recorded on invoices, `transfer` for the other leg of a transfer between own accounts (`transfer_peer` on each matched line until reset), `payroll_run` and `payroll_return` (with `employee_id`) for WPS transfers and returned salaries, which API tokens need the `full` scope for) |
| Suppliers: profiles with bank details, supplier portal (bill `original_amount` and `outstanding`), supplier payment batches (ISO 20022 pain.001 with towns where known and CSV files, maker-checker, remittance advice, the suppliers' open credit notes set against their bills: negative `items`, `credit_notes`, a net `total`; transfers they cover are settled when sent) | [SUPPLIERS.md](SUPPLIERS.md#api) (`/suppliers`, `/suppliers/:id`, checks before input tax under FTA Decision 13/2026: `/suppliers/:id/checks`, `/suppliers/:id/checks/:check`, `/suppliers/checks/export`, `/expenses/:id/verification`, `/tax-settings/verification`, the supplier's IBAN checked with the bank `/suppliers/:id/iban-check` (POST: API tokens `full`; owners and admins turn the checks off with `PUT /tax-settings/iban-checks { off }`); `/suppliers/:id/portal`, `/suppliers/:id/portal/email`, `/payment-batches`, `/payment-batches/bills`, `/payment-batches/settings`, `/payment-batches/:id`, `/payment-batches/:id/{approve,file,mark-sent,email,cancel}`; through the bank connection ([BANK-PAYMENTS.md](BANK-PAYMENTS.md#api)): `/payment-batches/bank`, `/payment-batches/bill-inquiry`, `/payment-batches/:id/{bank-send,bank-status}` (`bank-send` takes `ibans_confirmed`; `409 batch_file_downloaded` once the batch's file was downloaded), `method: "biller"`; public `/api/supplier-portal/:id`, `/api/supplier-portal/:id/orders/:po`, `/api/supplier-portal/:id/invoices`) |
| Payroll and WPS | [PAYROLL.md](PAYROLL.md) (salary IBANs checked with the bank: `GET`, `POST /employees/:id/iban-check` (API tokens: `full`), a run's `iban_warnings`; employees' `off_payroll` and `payroll_ready`, `409 payroll_details_missing` on `POST /payroll/runs` naming who has no pay, the bell's `pay_missing` notice ([pay terms](PAYROLL.md#pay-terms)); register import `POST /api/companies/:cid/payroll/import` (send the preview’s `expected_run` to replace a draft), `PUT /api/companies/:cid/payroll/import-presets`; pensions on employees and runs, `GET /payroll/runs/:id/pension`; loans and advances: `/payroll/loans`, `/payroll/loans/:id`; approval requires the reviewed draft’s `updated_at` at `POST /payroll/runs/:id/approve`, final settlement with salary overlap checks at `POST /payroll/settlements`, `GET /payroll/runs/:id/statement`; corrected bank details in an approved run: `POST /payroll/runs/:id/bank-details` (API tokens: `full`), runs' `details_changed`; a draft made again: `POST /payroll/runs/:id/redraft`, runs' `outdated`, `409 draft_outdated` on approval; an approval or a payment taken back: `POST /payroll/runs/:id/reopen`, `DELETE /payroll/runs/:id/paid` (API tokens: `full`), runs' `taken_back`, `later_run`; a change of pay with its first day: employees' `pay_from`; provisions of the opening entry: runs' `taken_over`, `left_over`; `409 employee_settled` for dates after an approved settlement; `GET /payroll/wps-compliance?year=`; salary slips: `GET /payroll/runs/:id/payslips/:employee_id`, `POST /payroll/runs/:id/payslips/send` (API tokens: `full`); savings-scheme contributions: `GET /payroll/runs/:id/scheme-contributions`; leave salary and air-ticket provisions in `GET /payroll/gratuity`; experience and salary certificates: `GET`, `POST /people/:id/certificates`, `POST /people/:id/certificates/:cert/reject`; bank matches `payroll_run` and `payroll_return`: [BANK.md](BANK.md#payroll-runs-and-returned-salaries); through the bank: `GET /payroll/bank`, `PUT /payroll/bank/settings`, `POST /payroll/bank/wps-status`, `POST /payroll/bank/employees`, `POST /payroll/runs/:id/bank/submit`, `POST /payroll/runs/:id/bank/status` (API tokens: `full`), runs' `bank_file`, the WPS calendar's `ministry`; the WPS file or the bank, never both: runs' `sif_at`, `409 sif_downloaded` on submit, `409 bank_file_sent` on `GET /payroll/runs/:id/sif`, `409 bank_file_busy` on `POST /payroll/runs/:id/paid` or a `payroll_run` match while a bank call holds the run) |
| People (HR): employee profiles, org chart, UAE documents with expiry reminders, self-service, checklists, assets; recruitment: positions, careers page, applicant pipeline, hiring, retention | [PEOPLE.md](PEOPLE.md#api) (`/people`, `POST /people` and `POST /recruitment/applicants/:id/hire` with optional `pay: {basic, housing?, transport?, other_allowances?, routing_code?, iban?, hours_per_week?}` or `off_payroll: true` from members with full `payroll` access, `403 area_restricted` otherwise ([adding an employee](PEOPLE.md#adding-an-employee)); `/people/:id`, `/people/org-chart`, `/people/settings`, `/people/documents`, `/people/emiratisation`, `/people/me`, `/people/me/payslips/:run_id`, `/people/me/certificates`, `/people/me/certificates/:id`, `/recruitment/jobs`, `/recruitment/careers`, `/recruitment/applicants`; public `GET /api/careers/:id`, `POST /api/careers/:id/apply`) |
| Full backup and restore: encrypted zip parts, restore into a new company | [BACKUP.md](BACKUP.md) ([endpoints](#full-backup): `/backup`, `/backup/export`, `/backup/restore`, `/backup/jobs/:id`, `/backup/jobs/:id/parts/:n`, `/backup/jobs/:id/parts/:n/received`, `/backup/jobs/:id/chunks`, `/backup/jobs/:id/run`) |
| FTA Audit File (FAF) | [FAF.md](FAF.md) (`GET /api/companies/:cid/faf/check`, `GET /api/companies/:cid/faf`, the companion master files and cross-reference `GET /api/companies/:cid/faf/master-files`; Excise: `GET …/faf/excise/check`, `GET …/faf/excise`) |
| Excise Tax: registration, excise goods, designated zones, EX200 return, digital tax stamps | [EXCISE.md](EXCISE.md) (`GET/PUT /excise/settings`, `GET/POST /excise/stamps?q=&item_id=&format=csv\|xlsx\|pdf`, `POST /excise/stamps/override`; returns under `/filings/excise/:start`) |
| Incoming e-invoices | [INBOUND.md](INBOUND.md) covers `parsed.order_reference`, `parsed.additional_references`, conflicting orders (`422 purchase_order_id: invalid`), `order_choices`, earlier receipt evidence (`checks: earlier_receipt`), inconsistent AED totals (`409 totals_differ` on buyer-issued sales), preview overrides and applying an existing supplier advance with `advance_id` on conversion. |
| Purchase orders (partial receipts and bills matched by line, matching on changes), approval rules (`updated_at` to change existing rules), approvals of expenses, invoices, credit notes, orders, journals and held bills, recurring bills, bills by email | [PURCHASING.md](PURCHASING.md) (`/purchase-orders/:id/{supplier,receive,receipts/take-back,bill,close,approve,reject}`, `/purchase-orders/:id/bills/:bill/{approve,reject}`, `/approvals`, `/approvals/settings`, `/invoices/:id/{approve,reject}`, `/ledger/journals/:id/{approve,reject}`, `/recurring-bills`, `/expenses/:id/confirm`, `/smtp/bills-mailbox`, `/inbound/mailbox/fetch`; recurring journals `/ledger/recurring-journals` in [LEDGER.md](LEDGER.md#recurring-journals)) |
| Employee expense claims (`/claims`, receipts with optional `reverse_charge` or `import_goods`, approval (`allow_duplicates` for confirmed repeated documents) or rejection with the submitted claim’s `updated_at`, `reopen` of an approval, reimbursement by bank match or payroll) | [EXPENSE-CLAIMS.md](EXPENSE-CLAIMS.md#api) |
| Bank reconciliation and exchange differences (`GET /ledger/reports/fx?from&to&basis`, including `transfer` and `claim`, with confirmed same-currency transfer fees on 7100 excluded): find and match with a difference written off, split lines, rules with conditions, priority and splits (`/rules/test`), cash floats with entries by hand and counts, reconciliation statements signed against a `preview_hash` and reopened, zero-rated income after the e-invoicing go-live | [BANK.md](BANK.md#api) (`GET /bank/transactions?account_id&status&q&line&limit&offset` with filtered `total`, limit 1,000 by default and 5,000 maximum, `/bank/transactions/:id/candidates`, `/bank/transactions/:id/invoice/issue`, `/bank/accounts/:id/entries`, `/bank/accounts/:id/count`, `/bank/accounts/:id/reconciliation`, `/bank/accounts/:id/reconciliations`, `/bank/reconciliations[/:id[/reopen]]`) |
| Bank facilities: loans with schedules and interest accrued, letters of credit and trust receipts, guarantees issued and received, credit lines, the dated commitments report | [FACILITIES.md](FACILITIES.md#api) (`/bank/facilities`, `/bank/facilities/:id`, `/bank/facilities/:id/events`, `/bank/facilities/:id/events/last`, `/bank/facilities/report?date=YYYY-MM-DD`) |
| Marketplace settlements: noon, Amazon.ae and other settlement reports booked as summary sales, fees, fee credits (`fee_expense_id`) and payouts | [MARKETPLACES.md](MARKETPLACES.md#api) (`GET /marketplaces`, `POST /marketplaces/preview`, `POST /marketplaces/import`; the import needs the `full` scope; payouts match bank lines with `{ links: [{ kind: "payout", id }] }`) |
| Passkeys and email verification | [PASSKEYS.md](PASSKEYS.md) |
| API tokens, OAuth 2.1, MCP | [INTEGRATIONS.md](INTEGRATIONS.md) |
| Zapier and Make apps, REST hooks (`POST /hooks`, `DELETE /hooks/:id`) | [ZAPIER-MAKE.md](ZAPIER-MAKE.md) |
| Voice | [VOICE.md](VOICE.md) |
| Assistant in Telegram and WhatsApp (webhooks under `/api/messengers`) | [MESSENGERS.md](MESSENGERS.md) |
| AI phone calls (Twilio media streams and callbacks under `/api/calls`) | [CALLS.md](CALLS.md) |
| AI outreach campaigns (email, calls, replies) | [OUTREACH.md](OUTREACH.md) (endpoints below) |
| Plugins: packages, consent, actions, widgets, providers, webhooks in (`/plugins`, `/api/plugin-hooks`; session only) | [PLUGINS.md](PLUGINS.md#api) |
| Moving from Zoho Books, QuickBooks Online, Xero or Tally | [MIGRATION.md](MIGRATION.md) (endpoints below under "Import and export") |
| Registers of shareholders and beneficial owners (personal particulars, dated exports, Corporate Tax loss continuity and retention after `dissolved_on`), review queue, AML for dealers and brokers (case retention dates and legal holds), sanctions screening, UAE PASS settings | [COMPLIANCE.md](COMPLIANCE.md#api) (`/registers/{settings,shareholders,shareholders/:id,beneficial,export,related-parties}`, `/review`, `/review/count`, `/review/:kind/:id`, `/aml/settings`, `/aml/cases`, `/aml/cases/:id`, `/aml/cases/:id/{goaml.xml,pack}`, `/screening/lists`, `/screening/hits`, `/screening/hits/:id`, `/uaepass/settings`; token writes need the `full` scope) |
| Custom fields and automation rules (custom fields on sales documents and orders, delivery notes, purchases, supplier profiles, employees in Payroll and People, files…; rule events of every module) | [CUSTOMIZATION.md](CUSTOMIZATION.md#api) (`GET/PUT /custom-fields`, `PUT /custom-fields/values/:object/:id`, `/automation-rules`, `/automation-rules/:id`, `POST /automation-rules/test`, `DELETE /notifications/:id`) |

`POST /api/companies/:cid/automation/resume` (owner or admin with the settings area, `204`) starts the automatic work of a
company restored from a backup, which begins paused (`automation_paused: true` on `GET /api/companies/:cid`; the run below
then answers `{skipped: "restored"}`, and no visit asks a provider about payments, refunds or a filing,
[BACKUP.md](BACKUP.md#restoring)).

`POST /api/companies/:cid/automation/run` runs due work that needs the company key. First it puts right what a server
that stopped in the middle left (`repaired: {bank: {undone, completed, batches}, credit_notes, projects, purchase_orders}`,
[BANK.md](BANK.md), [E-INVOICING.md](E-INVOICING.md), [PROJECTS.md](PROJECTS.md), [PURCHASING.md](PURCHASING.md#several-bills-and-matching); `marketplaces: {resumed}`, [MARKETPLACES.md](MARKETPLACES.md)), and
for an owner or admin it archives a filed return or closed books that lack their files (`tax_archive: {archived}`,
[TAX-FILING.md](TAX-FILING.md#tax-archive)). Then recurring invoices, bills and
journals (`sales.recurring`), reminders, monthly statements (`sales: {recurring, reminders, statements}`,
[STATEMENTS.md](STATEMENTS.md)) and bank rules, the mailbox for bills (`bills_mailbox: {messages, documents,
einvoices, ignored, refused}`, [PURCHASING.md](PURCHASING.md#bills-by-email)), e-invoices queued while the provider did not answer and those it has not finished with
(`einvoices: {submitted, checked, failed}`, [E-INVOICING.md](E-INVOICING.md#transmission)), e-invoices the provider
received for the company when Settings → E-invoicing asks for them (`einvoices_in: {fetched}`, or `{fetched: 0,
error}` when the provider did not answer, [INBOUND.md](INBOUND.md#from-the-provider)), customer portal refreshes (`portal: {answers, refreshed}`, [PORTAL.md](PORTAL.md)), supplier
portals (`supplier_portal: {answers, invoices, refreshed}`: answers written into orders, invoices moved into the
purchases inbox, [SUPPLIERS.md](SUPPLIERS.md)), supplier checks ending within 30 days (`supplier_check_reminders`:
checks emailed, once each, to owners and admins with Purchases; the bell's notice `supplier_check_expiring`,
[SUPPLIERS.md](SUPPLIERS.md#verification-before-input-tax-is-deducted)), uploads and signatures that arrived through file links and reminders
of requested documents (`files: {absorbed, reminded}`, [FILES.md](FILES.md)), automation rules (`rules: {ran, failed,
skipped}`, [CUSTOMIZATION.md](CUSTOMIZATION.md#when-rules-run)), plus the company's due plugin jobs (each with its
plugin's own background grant;
the answer's `plugins` counts those run, not those deferred behind a busy plugin) and management packs (`packs: {sent, failed}`, [REPORTS.md](REPORTS.md)). The app calls it when a member opens it; an API token with the full scope can
call it from a scheduler (it issues and emails due invoices). The server never holds a company key on its own, except for companies with linked messenger
chats ([MESSENGERS.md](MESSENGERS.md)), the autonomous assistant on ([OUTREACH.md](OUTREACH.md)) or a
plugin granted background work ([PLUGINS.md](PLUGINS.md)).
When an owner or admin opens a company whose messenger links or assistant or plugin grants were revoked
because `MESSENGER_KEY`, `AGENT_KEY` or `PLUGIN_KEY` was replaced, this call rotates the company key once instead and answers
`{ "rotated": true }`; automation runs on the next call.

### Bank feeds (session only; no API token reaches these)

Through the operator's bank bridge ([BANK-CONNECTORS.md](BANK-CONNECTORS.md)); `configured: false` and
no other route works when `BANK_BRIDGE_URL` is unset.

```ts
type Feed = {
  id: string; provider: string; status: "pending" | "connected" | "needs_reconnect" | "error";
  last_sync_at: string | null; last_error: string | null; // a bridge error code
  accounts: { id: string; name: string; iban: string | null; currency: string; type: string | null;
              mapped_to: string | null; mapped_name: string | null }[];
  last: { at: string; accounts: { account: string; bank_account_id: string; imported: number; duplicates: number;
          skipped: number; invalid: number;
          balance: { bank: string; book: string; currency: string; as_of: string; difference: string | null } | null }[] } | null;
  // The bank's notifications (BANK-CONNECTORS.md "Bank notifications"): switched on, refused by the bank, newest one.
  events: { enabled: boolean; refused: boolean; last_at: string | null };
};
```

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| GET | `/api/companies/:cid/bank-feeds` | – | `{configured, connections: Feed[], bank_accounts: {id, name, currency}[]}` |
| GET | `/api/companies/:cid/bank-feeds/providers` | – | `{providers}` from the bridge (cached 5 minutes). Owner/admin |
| POST | `/api/companies/:cid/bank-feeds` | `{provider, credentials?}` | `Feed`, or `{id, status: "redirect", redirect_url}` for a consent page. Owner/admin. `422` field errors `credentials.<name>`; `bank_*` errors from the bridge; `409 bridge_changed` (the bridge was changed while connecting: nothing stored, the new connection is revoked at the old bridge where possible; connect again) |
| POST | `/api/companies/:cid/bank-feeds/:id/complete` | `{state, callback}` | `Feed`. Owner/admin who started it, within 15 minutes; `422 state: invalid \| expired` |
| POST | `/api/companies/:cid/bank-feeds/:id/accounts` | – | `Feed` with the bank's accounts. Owner/admin |
| PUT | `/api/companies/:cid/bank-feeds/:id/mapping` | `{mapping: {<bank account id>: <app bank account id> \| null}}` | `Feed`. Owner/admin; `422 mapping.<id>: invalid \| other_currency`; `409 sync_running` |
| PUT | `/api/companies/:cid/bank-feeds/:id/events` | `{enabled}` | `Feed`. Owner/admin: the bank's notifications on or off for this connection (audited `bankfeed.events_changed`); `409 sync_running` |
| POST | `/api/companies/:cid/bank-feeds/:id/sync` | – | `{imported, accounts, notifications: {received, imported, error} \| null, automation}` (`accounts[].issues` lists `{line, booking_date, code}` for date differences and skipped changes, also in `last`. `accounts[].incomplete`: the page cap or the 8-minute limit was hit, the next sync resumes). Accountant+; `409 not_connected \| bank_consent_expired` |
| DELETE | `/api/companies/:cid/bank-feeds/:id` | – | `204`; revoked at the bridge when possible, removed in any case. Owner/admin |
| GET | `/api/companies/:cid/bank-feeds/bridge` | – | `{own, url, has_token, instance, allowed}`: the company's own bridge (never the token). Owner/admin |
| PUT | `/api/companies/:cid/bank-feeds/bridge` | `{url, token?}` | Same. `token` write-only: empty keeps it for the same URL. `422 url: required \| public_https \| residency_blocked \| invalid`, `token: required \| invalid`; `409 bank_feeds_connected` (the bridge would change under existing connections). Owner/admin |
| DELETE | `/api/companies/:cid/bank-feeds/bridge` | – | `204`; back to the operator's bridge. `409 bank_feeds_connected`. Owner/admin |
| POST | `/api/companies/:cid/bank-feeds/bridge/test` | – | `{ok, providers}` (the bridge's providers with the company's token); `409 bridge_not_configured`, `bank_*` errors. Owner/admin |

Automation (`POST /automation/run`) also syncs connections not synced for six hours, and asks the bank about
payroll files it has not finished with (`payroll_bank: { checked }`; never sends one).

A connection's further capabilities (salary files, the ministry's WPS status and worker list) are used from
Payroll: [PAYROLL.md → Through the bank](PAYROLL.md#through-the-bank) and [API](PAYROLL.md#api). Loading a
connection's accounts again also asks the bank again about capabilities it refused (`not_supported`).

Capabilities of a connection beyond statements are used by other modules through their own routes, which API tokens
may reach: IBAN verification as `/suppliers/:id/iban-check` and `/employees/:id/iban-check`
([BANK-CONNECTORS.md](BANK-CONNECTORS.md#iban-verification-verify_iban)). A bank that turns a capability off answers
`409 bank_not_supported` and the capability is hidden for that connection for a day, or until its accounts are loaded
again (`POST /bank-feeds/:id/accounts`).

For `POST /payment-batches` with `method: "cheque"`, each payee can have up to 50 bills
(`422 expense_ids: too_many`). If a payment changes the balance during batch creation, refresh after
`409 batch_changed`. A competing manual payment on a reserved bill receives `409 in_payment_batch`.
An issued cheque must clear on its drawing account (`422 wrong_account`).

**Payments through a connection** ([BANK-PAYMENTS.md](BANK-PAYMENTS.md)) live under `/payment-batches` and are not
session-only: `POST /payment-batches/:id/bank-send` (owner/admin, the owner's `bank_payments` switch, `{live,
purpose?}`; API tokens need the `full` scope), `POST /payment-batches/:id/bank-status` and `POST
/payment-batches/bill-inquiry` (accountant+), `GET /payment-batches/bank?account_id=` (accountant+). Automation
also asks the bank about sent payments not asked for 15 minutes (statuses only). A retry rechecks the
outstanding instructions against the locked purchases and supplier details (`409 batch_changed`).

### Direct debits

Mandates registered with customers' banks and collections of issued invoices under them, through the bank connection
of the collection account ([DIRECT-DEBITS.md](DIRECT-DEBITS.md)). Every write needs an API token with the `full` scope.

```ts
type Overview = { settings: { enabled: boolean; account_id: string | null };
  accounts: { id: string; name: string; currency: string; provider_name: string; sandbox: boolean }[]; // offering direct debits
  route: Overview["accounts"][number] | null }; // the collection account's
type Mandate = { id: string; customer_id: string; status: "unknown" | "pending" | "active" | "rejected" | "cancelled" | "expired";
  provider_name: string; sandbox: boolean; payer: { name: string; iban: string /* masked */; type: string; id_type: string; reference: string };
  currency: string; start_date: string; expiry_date: string | null; amount_type: "fixed" | "variable"; max_amount: string;
  min_amount: string | null; frequency: string; purpose: string | null; form_file_id: string | null; reference: string | null;
  mandate_reference: string | null; reason: string | null; sent_at: string | null; checked_at: string | null; by_name: string; created_at: string;
  collectable?: boolean /* in the list: active at the collection account's bank, in its mode */ };
type Collection = { id: string; invoice_id: string; mandate_id: string; status: "pending_approval" | "approved" | "rejected" | "cancelled" | "done";
  label: string; currency: string; account_id: string; total: string; sandbox: boolean | null;
  instalments: { date: string; amount: string; due: boolean /* the one a send takes now */; reference: string | null; reason: string | null; sent_at: string | null;
    status: "scheduled" | "unknown" | "not_sent" | "pending" | "paid" | "bounced" | "rejected" | "cancelled";
    processed_on: string | null; payment_id: string | null; not_recorded: string | null }[];
  sent_by_name: string | null; checked_at: string | null; can_send: boolean; send_blocked: string | null; can_cancel: boolean; approval: ApprovalSummary | null; created_at: string };
```

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| GET | `/api/companies/:cid/direct-debits` | – | `Overview`. Viewer+ |
| PUT | `/api/companies/:cid/direct-debits/settings` | `{enabled, account_id}` | `Overview`. Owner/admin; `422 account_id: required \| invalid` (no connection of it offers direct debits) |
| GET | `/api/companies/:cid/direct-debits/mandates?customer_id=` | – | `Mandate[]` (newest first). Viewer+ |
| POST | `/api/companies/:cid/direct-debits/mandates` | `{customer_id, payer: {name, iban, type, id_type, id_number, reference, mobile?, email?}, currency, start_date, expiry_date?, amount_type, max_amount, min_amount?, frequency, purpose?, form_file_id?}` | `Mandate`, registered with the bank. Owner/admin; `422` field errors (`currency: other_currency`: not the collection account's; `payer.iban: invalid` also for a non-UAE IBAN in AED; `payer.id_number: invalid` for an Emirates ID other than 15 digits from 784, dashes ignored); `409 direct_debits_off \| direct_debits_unavailable \| sanctions_hold`; `bank_*` errors (a refusal keeps nothing; `502 bank_unavailable` keeps it `unknown`) |
| POST | `/api/companies/:cid/direct-debits/mandates/:id/status` | – | `Mandate` as the bank says now (a mandate cancelled meanwhile stays `cancelled`). Accountant+; `409 mandate_status` (nothing to ask), `409 key_rotated` (the company key was rotated while the bank answered: nothing kept, ask again) |
| POST | `/api/companies/:cid/direct-debits/mandates/:id/send` | – | `Mandate`: an `unknown` registration sent again with the same key. Owner/admin |
| POST | `/api/companies/:cid/direct-debits/mandates/:id/cancel` | – | `Mandate` (`cancelled`): an unconfirmed, pending or active one. Owner/admin. `409 mandate_status` or `409 sync_running` while a debit is being sent |
| GET | `/api/companies/:cid/direct-debits/collections?invoice_id=` | – | `Collection[]`. Viewer+ |
| POST | `/api/companies/:cid/direct-debits/collections` | `{invoice_id, mandate_id, instalments: [{date, amount}]}` | `Collection` (`pending_approval` when the approval rule asks for it). Accountant+; `422 instalments: out_of_range \| above_due`, `instalments.<n>.date \| amount: out_of_range`, `instalments.<n>.date: too_frequent` (sooner after the one before than the mandate's frequency allows); `409 not_issued \| mandate_not_active \| collection_open \| other_currency \| direct_debits_off \| direct_debits_unavailable` (`mandate_not_active` also for a mandate of another bank or mode than the collection account's connection) |
| POST | `/api/companies/:cid/direct-debits/collections/:id/approve` | `{comment?, updated_at?}` | `Collection`. Admin or owner other than the requester (`409 own_document \| not_pending \| changed`) |
| POST | `/api/companies/:cid/direct-debits/collections/:id/reject` | `{comment, updated_at?}` | Same |
| POST | `/api/companies/:cid/direct-debits/collections/:id/send` | `{live, instalment, amount}` (the confirmed mode, one-based position in this collection and decimal amount) | `Collection`: the due instalment sent, the earliest one, once a full cycle of the mandate's frequency has passed since the mandate's last debit (of any collection) was sent (the rest stay `due: false`). Owner/admin; `409 sync_running` while another send of the connection or the mandate runs; `422 live: required` or `422 instalment: required` or `422 amount: required`. `409 instalment_changed` when a different instalment or amount is due. `409 bank_mode_changed \| collection_status \| mandate_not_active \| no_instalment_due \| invoice_owes_less \| direct_debits_unavailable`; `bank_*` errors (`502 bank_unavailable`: kept `unknown`, never due again until the bank has nothing under its key for 15 minutes). The instalment is stored `unknown` just before it leaves; none starts after 8 minutes (it stays due) |
| POST | `/api/companies/:cid/direct-debits/collections/:id/status` | – | `Collection` as the bank says now; paid instalments recorded on the invoice. Accountant+; `409 key_rotated` (as for mandates) |
| POST | `/api/companies/:cid/direct-debits/collections/:id/cancel` | – | `Collection` (`cancelled`). Accountant+; `409 collection_at_bank \| collection_status` |

Automation (`POST /automation/run`) asks the bank about open collections and pending mandates, at most every 15
minutes each (`direct_debits: {checked, mandates}`); it never sends.

### Messengers (session only; no API token reaches these)

```ts
type Messengers = {
  enabled: boolean; enabled_by: string | null; enabled_at: string | null; ai_enabled: boolean;
  can_manage: boolean; // owner or admin
  platforms: { id: "telegram" | "whatsapp"; configured: boolean; own: boolean /* the company's own bot */;
               allowed: boolean /* data residency */ }[];
  links: { id: string; platform: "telegram" | "whatsapp"; user_name: string; mine: boolean; linked_at: string | null }[];
};
```

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| GET | `/api/companies/:cid/messengers` | – | `Messengers` (links: own; owners and admins see all) |
| PUT | `/api/companies/:cid/messengers/enabled` | `{enabled, consent}` | `Messengers`. Owner/admin. On: AI must be on (`409 ai_disabled`), `consent: true` required. Off: deletes every link and rotates the company key |
| POST | `/api/companies/:cid/messengers/links` | `{platform}` | `{id, platform, url, code, qr_svg, expires_in_minutes}`: a pending link, valid 10 minutes (`409 messenger_disabled`, `403 residency_blocked`) |
| DELETE | `/api/companies/:cid/messengers/links/:id` | – | `204` (own link, or any link for owners and admins) |
| GET | `/api/companies/:cid/messengers/bots` | – | `{server_key, instance: {telegram, whatsapp}, telegram: {id, usable, username, webhook_url} \| null, whatsapp: {id, usable, phone_number_id, number, templates, verify_token, webhook_url} \| null}`: the company's own bots, never a token or secret (`usable: false`: wrapped under another `MESSENGER_KEY`). Owner/admin |
| PUT | `/api/companies/:cid/messengers/bots/telegram` | `{token}` | Same: checked with `getMe`, webhook registered at `webhook_url`. `422 token: required \| invalid \| rejected`; `409 messenger_key_missing`; `403 residency_blocked`. Owner/admin |
| PUT | `/api/companies/:cid/messengers/bots/whatsapp` | `{phone_number_id, access_token?, app_secret?, templates?: {reminder_en?, reminder_ar?, statement_en?, statement_ar?}}` | Same: the number read from Meta. Secrets write-only, kept for the same phone number ID. `422 phone_number_id \| access_token \| app_secret: required \| invalid`, `access_token: rejected`; `409 messenger_key_missing`. Owner/admin |
| DELETE | `/api/companies/:cid/messengers/bots/:platform` | – | `204`; the chats linked through it are disconnected. Owner/admin |
| POST | `/api/companies/:cid/messengers/bots/:platform/test` | – | `{ok}`; Telegram's webhook is registered again. `409 bot_not_configured \| messenger_key_missing`, `502 messenger_rejected`. Owner/admin |

### Calls (session only; no API token reaches these)

AI phone calls and browser test calls ([CALLS.md](CALLS.md)). Placing and reading calls needs accountant
or higher; removing a number from the do-not-call list needs owner or admin.

```ts
type CallInfo = { ai: boolean; phone: boolean /* a Twilio account: the company's or the server's */; realtime: boolean /* OpenAI, Google or xAI */;
                  languages: string[] /* ISO 639 codes the company's realtime model can hold a call in */;
                  hours: { start: number; end: number } /* UAE time */; max_minutes: number };
type CallRow = { id: string; customer_id: string | null; provider: "twilio" | "browser";
                 status: "queued" | "ringing" | "in_progress" | "completed" | "busy" | "no_answer" | "failed" | "canceled";
                 outcome: string | null; created_at: string; started_at: string | null; ended_at: string | null;
                 duration: number | null /* seconds */ };
type CallDetail = CallRow & { phone: string; goal: string; language: string /* the call started in */;
                              ui_language: string /* app language of the caller: summary and translation */;
                              customer_name: string;
                              transcript: { who: "customer" | "assistant"; text: string }[];
                              translation: string[] | null /* one line per transcript line, in ui_language,
                                                              when the call was held in another language */;
                              summary: string; next_step: string | null;
                              promised_date: string | null /* a promise to pay the assistant recorded */ };
```

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| GET | `/api/companies/:cid/calls/info` | – | `CallInfo` |
| GET | `/api/companies/:cid/calls/settings` | – | `{own, account_sid, has_token, from_numbers, hours: {start, end} \| null, max_minutes \| null, instance: {phone, hours, max_minutes}, allowed}`: the company's own Twilio account and rules (`null`: the server's default), never the auth token. Owner/admin |
| PUT | `/api/companies/:cid/calls/settings` | `{account_sid?, auth_token?, from_numbers?, hours?: {start, end} \| null, max_minutes? \| null}` | Same. Empty `account_sid`: the server's account. `auth_token` write-only, kept for the same SID. `422 account_sid: invalid`, `auth_token: required \| invalid`, `from_numbers: required \| invalid_phone \| too_many`, `hours: invalid`, `max_minutes: invalid`; `403 residency_blocked`. Owner/admin |
| DELETE | `/api/companies/:cid/calls/settings` | – | `204`; back to the server's account and rules. Owner/admin |
| POST | `/api/companies/:cid/calls/settings/test` | – | `{ok, status}` (Twilio's account status); `409 calls_not_configured` (no own account), `502 telephony_failed \| telephony_unavailable`. Owner/admin |
| GET | `/api/companies/:cid/calls?customer_id=` | – | `CallRow[]`, newest first (200) |
| POST | `/api/companies/:cid/calls` | `{customer_id, goal, phone?, language?, ui_language?, voicemail?, record?}` | `201 {id}`: dialling. `language`: one of `CallInfo.languages` (default `en`); `ui_language`: `en`, `ar`, `ru`, `zh`, `hi` or `es` (default `en`). `phone` defaults to the customer's. `422 phone: invalid_phone \| required`, `goal: required`, `language: unsupported`; `409 calls_not_configured \| realtime_unsupported \| ai_not_configured \| quiet_hours \| do_not_contact \| dncr \| call_rejected \| opted_out \| do_not_call \| attempt_limit`; `502 telephony_failed \| telephony_unavailable` |
| POST | `/api/companies/:cid/calls/test` | `{customer_id, goal, language?, ui_language?}` | `201 {id, stream, token}`: a browser test call. Open a WebSocket to `stream` and speak the Media Streams protocol below |
| GET | `/api/companies/:cid/calls/:id` | – | `CallDetail` |
| POST | `/api/companies/:cid/calls/:id/hangup` | – | `204` (Twilio ended the call); `502 telephony_failed \| telephony_unavailable` when it did not |
| GET | `/api/companies/:cid/do-not-call` | – | `{id, phone, reason: "manual" \| "customer_request"}[]` |
| POST | `/api/companies/:cid/do-not-call` | `{phone}` | `204`. `422 phone: invalid_phone` |
| DELETE | `/api/companies/:cid/do-not-call/:id` | – | `204`. Owner/admin |

Provider endpoints (no session; see [CALLS.md](CALLS.md#call-token-security)):

| Method | Path | Notes |
| ------ | ---- | ----- |
| GET (WebSocket) | `/api/calls/stream/:call` | Twilio Media Streams JSON: `connected`, `start` (with `customParameters.t` = the call token), `media` (base64 8 kHz µ-law, 20 ms), `stop`. The server sends `media`, `clear`, and to browser test calls also `{event: "transcript", who, text}` and `{event: "tool", name}`. One stream per call |
| POST | `/api/calls/status/:call` | Twilio status callback, form-encoded, `X-Twilio-Signature` required (`403` otherwise), keyed with the auth token of the call's account over the URL without credentials (and without a port over https). The call's own key comes as HTTP Basic credentials (`calls:<key>`), which open the copy of a company's own account: without them, a call that has something sealed under its key answers `401` with `WWW-Authenticate: Basic realm="fiscenvo-calls"`, and Twilio repeats the request with them ([CALLS.md](CALLS.md#operator-account-or-per-company)). Calls placed before carry `?k=` instead (accepted until they end) |
| POST | `/api/calls/amd/:call` | Twilio asynchronous answering machine detection callback (the key also opens the waiting voicemail), checked the same way |

Audit actions: `call.placed`, `call.ended` (ids, provider, status and outcome only),
`call.do_not_call_added`, `call.do_not_call_removed`. Webhook event: `call.ended`
(`{object: "call", id, status, outcome}`).

## Errors

Every non-2xx response has the same shape:

```json
{ "error": "validation_failed", "message": "Human readable text", "fields": { "profile.trn": "invalid_trn" } }
```

`fields` is present only for validation errors (HTTP 422). Field paths use dots and array
indexes (`lines.0.quantity`). Error codes are stable and can be translated by the client.

| Status | `error` codes |
| ------ | ------------- |
| 400 | `bad_request` (also a JSON body with a NUL character, `\u0000`, in any text), `bad_idempotency_key` |
| 401 | `unauthenticated`, `invalid_credentials`, `totp_required`, `invalid_totp`, `totp_reused` (a right authenticator code whose 30 seconds were used already: wait for the next), `passkey_required`, `email_code_required`, `local_code_required` (local mode without email: the code is shown in the Fiscenvo window on that computer), `invalid_email_code`, `session_expired`, `session_binding_mismatch`, `bad_signature`, `dbsc_refresh_required` (a device-bound session without its fresh bound cookie: the browser renews it) |
| 403 | `forbidden`, `area_restricted` (an owner or admin restricted this member's access to the area of this route or tool; see [Roles](#roles)), `no_key_access` (membership exists but the company key has not been (re)granted yet), `mfa_setup_required` (the session has no second factor yet), `mfa_reauth_required`, `password_change_required` (an owner or admin asked this user for a new password: only `GET /api/me`, `POST /api/auth/logout` and `POST /api/auth/password` answer, before and instead of the second-factor setup, until it is changed), `email_code_unavailable`, `residency_blocked` (data residency forbids sending data to that host), `auditor_read_only` (an auditor's write), `membership_expired` (the membership's end date passed: it is gone now) |
| 404 | `not_found` |
| 409 | `conflict`, `email_taken`, `key_rotated` (retry the request), `request_repeated` ([a signature used before](#session-security-client-obligations): sign the request again), `busy` (another request is changing the same records, or a job of this kind is running: try again in a moment), `request_running`, `request_done`, `request_interrupted` ([Repeating a request safely](#repeating-a-request-safely)), `account_changed` (a password reset or recovery of the account came in while a password change, TOTP enrolment or new passkey was being saved; nothing was saved, sign in again), `invoice_changed` (the invoice or credit note changed since the request read it; nothing was saved, reload and retry), `expense_changed`, `customer_changed`, `item_changed`, `employee_changed` (the record changed since the `updated_at` the edit sent; nothing was saved, reload and retry), `purchase_order_changed` (the order was received, billed or edited at the same moment; nothing was saved), `open_drafts` and `order_cancelled` (sales orders: [SALES-ORDERS.md](SALES-ORDERS.md)), `order_billed` (a bill restored or approved whose quantities another bill of its purchase order took), `has_bills` (a purchase order with bills recorded against it is not deleted), `edited_while_sending` (the document was edited while its letter was on the way: it is not marked as sent, send it again), `stock_history` (stock tracking cannot be turned off for an item with stock history), `created_document` (undoing a bank line that created a purchase or an invoice needs to know whether that goes too, `document` says what it is: [BANK.md](BANK.md#what-a-line-created)), `already_reversed` (a reversed journal, purchase or fixed asset is kept as it is), `adjusting_entries_only` (corrections by adjusting entries only is on: a posted purchase or fixed asset is reversed and entered again instead of edited or deleted; [Expenses](#expenses-purchases-input-vat)), `duplicate` (a purchase, payment, customer or cheque like it is already recorded; send `allow_duplicate: true` to record it anyway: [Repeated records](#repeated-records)), `bill_has_payments` / `payment_linked` / `settlement_payment` / `not_a_bill` / `in_payment_batch` / `retention_released` (bill payments, [Expenses](#expenses-purchases-input-vat)), `period_locked` (the date is in closed books, or in a filed VAT period for what its return reads), `late_tax_invoice` (the tax invoice of a purchase recorded without recovery arrived once the return of its period was filed: enter the VAT in box 9's adjustment column of the return for the day it was received), `asset_disposed` (an invoice line sells a fixed asset already sold or disposed of), `sold_on_invoice` (an asset an invoice sold is not reversed, deleted or un-capitalised; credit the sale first), `exchange_rate_mismatch`, `online_payment` (a payment or refund recorded from the payment provider cannot be removed), `opening_settlement` (settled before a migration cut-over: part of the opening balance) |
| 422 | `validation_failed`, `idempotency_key_reused` |
| 429 | `rate_limited` |
| 503 | `busy` (the server or its database had no room for the request in time: try again in a moment), `request_interrupted` (a write that took longer than its limit was stopped: look whether it was saved; [limits](OPERATIONS.md#limits-of-waiting)), `scanner_unavailable` (the operator's malware scanner did not answer; the file was not taken, try again) |
| 424 | `asp_error`, `ai_error`, `ai_key_rejected`, `ai_no_credit`, `payment_error`, `payment_not_found`, `integrator_error`, `lookup_failed`: an external service failed or refused (`message` has its reason); `payment_not_found`: Stripe does not know the invoice's payment link (another Stripe account or mode since). `ai_key_rejected`: the AI provider refused the company key (wrong, expired or revoked); `ai_no_credit`: no credit or quota left on it. Not 502, because proxies such as Cloudflare replace 502 bodies with their own page. |

### Repeated records

A record that looks like one already there is questioned with `409 duplicate`: show the user the message and send the same
request again with `allow_duplicate: true` once they confirm it is another one (it is not stored).

| Request | Questioned when |
| ------- | --------------- |
| `POST /invoices/:id/payments`, `POST /expenses/:id/payments` | a payment of the same document has the same date, amount and non-empty reference |
| `POST /customers`, `PUT /customers/:id` (a changed TRN), restoring a customer from Trash | another customer has the TRN and not a TIN of its own (members of a VAT group share a TRN) |
| `POST /cheques`, `POST /cheques/schedule` | an open cheque has the same number, bank (or account of ours), party, currency and amount |
| `POST /expenses` and the other ways to record a purchase | its supplier document is recorded ([Duplicates](#expenses-purchases-input-vat)) |

The assistant's and MCP's `record_payment`, `create_customer`, `update_customer`, `record_cheque` and `restore_from_trash`,
and the same operations of plugins, answer the error `duplicate` and take `allow_duplicate`. Nothing the app records by itself
is questioned: bank matches, direct debits, marketplace settlements, payment batches, online payments and the point of
sale recognise their own records. Customer imports skip a customer that exists.

### Concurrent edits

A `PUT` that replaces a whole record takes `updated_at` as it was read with the record. When somebody saved the record
since, nothing is written and the answer is a `409` whose code ends in `_changed`: read the record again, make the change on
it and send it with the new `updated_at`. The web app always sends it. Without `updated_at` the last write wins. A client
that sends back everything it read must therefore read again before each save.

| Record | Code |
| ------ | ---- |
| customers, items, suppliers, invoices, quotes, purchases, deals, time entries | `customer_changed`, `item_changed`, `supplier_changed`, `invoice_changed`, `quote_changed`, `expense_changed`, `deal_changed`, `time_changed` |
| employees (`PUT /employees/:id`, `PUT /people/:id`, `PUT /people/me` and another login in `PUT /attendance/people/:id`: one record). The person's hours and leave in Time have a `revision` of their own, sent back the same way | `employee_changed` |
| a recurring invoice that is a [subscription](SALES.md) (`updated_at` is required) | `recurring_changed` |
| sales orders, delivery notes, purchase orders, recurring invoices, bills and journals, price lists, projects, contracts, tasks, bank accounts and rules, facilities, cheques, fixed assets, new terms of a lease (`POST /ledger/leases/:id/modify`), forecast items, budgets, tracking dimensions, custom reports, report packs, automation rules, stock locations and transfers, salary advances and loans, supplier checks, files and folders, positions and applicants, outreach campaigns, the till's settings (`settings.updated_at` of `GET /pos`) | `record_changed` |

**Buttons act on what was shown.** These take the `updated_at` of the record too, in the body, or in the query of a share
link and of a deletion (`?updated_at=`), and are refused the same way when the record changed since, before anything is
sent, posted, moved or made. Without it they act on the record as it is.

| Record | Actions |
| ------ | ------- |
| quotes (`quote_changed`; sending and sharing `record_changed`) | `status`, `convert`, `order`, `email`, `share`, `whatsapp` |
| sales orders | `status`, `deliver`, `invoice`, `deposit`, `variation`, `email`, `share`, `whatsapp` |
| delivery notes | `deliver`, `cancel`, `invoice`, `email`, `share`, `whatsapp` |
| purchase orders | `email`, `mark-sent`, `receive`, `receipts/take-back`, `bill`, `close`, `cancel`, `PUT …/supplier` |
| stock transfers | `send`, `receive`, `cancel` |
| recurring invoices, bills and journals | `pause`; of invoices and bills also their deletion; of a subscription also `change`, `cancel` |
| budgets | their deletion |
| cheques | every action, `replace` |
| fixed assets, outreach campaigns, report packs | `reverse`; `status`; `email` |
| invoices, purchases, approvals, claims, pay runs, stock counts | as their own sections say |
| a timesheet's cell, a time entry's deletion (`time_changed`) | [PROJECTS.md](PROJECTS.md#api) |
| a record's review | `revision` ([COMPLIANCE.md](COMPLIANCE.md#review)) |

An asset made from a purchase has one version for both: a change of the purchase counts as a change of the asset. Tax
returns, groups and disclosures name what was shown with `revision` ([Revisions](#revisions)).

### Repeating a request safely

A connection that breaks after the server did the work loses only the answer. Send every write (`POST`, `PUT`, `PATCH`,
`DELETE`) with the header `Idempotency-Key`: 1 to 255 visible ASCII characters that name this one action, best a random UUID
(your own reference such as `order-1001` works too). Sent again with the same key, method, path and body, the request does nothing again and gets the first answer, from any instance, for 24 hours. The web app does this
for every write. API tokens and `POST /mcp` may do it too (over MCP the JSON-RPC body, its `id` included, must be the same).
Without the header each request is an action of its own.

| Answer to the repeated request | Meaning |
| ------------------------------ | ------- |
| the first answer | it was done, once |
| it runs | the first one ended without a success (4xx, 5xx, a tool's error over MCP) and had saved nothing: the key is free again, for a corrected body too |
| the first refusal again | the first one was refused (4xx, a tool's error over MCP) after it had saved a part of its work, for example a plugin's action that asks for a confirmation after its first steps. For what comes next, use a new key |
| `409 request_running` | the first one still runs after a wait of 30 seconds: send it again later, with the same key |
| `409 request_done` | done, but the answer is not kept: one above 1 MiB (a large PDF or ZIP) or sent as a stream. Or done at least in part, and it then ended with an answer that says "try again" (5xx, 401, 408, 429, `409 busy`): look at what was saved |
| `409 request_interrupted` | the server stopped while it worked on it, or it took longer than its limit: look whether it was saved, then use a new key |
| `422 idempotency_key_reused` | the key was used with another method, path or body |
| `400 bad_idempotency_key` | the key is empty, longer than 255 characters or has a space or another invisible or non-ASCII character |

Keep the key as long as you do not know what became of the request: after a lost answer, a 5xx, 401, 408, 429, `409 busy` or
`409 request_running`. A success or any other refusal ends it.

`GET /api/idempotency/:key` (a browser session; a key with special characters percent-encoded) answers `{ "state" }`: what
became of the write **you** sent under that key, and nothing else. API tokens repeat the request instead (`403
token_not_allowed`).

| `state` | Meaning |
| ------- | ------- |
| `done` | it was done, or a part of it |
| `running` | the server still works on it |
| `interrupted` | the server stopped while it worked on it: look whether it was saved |
| `unknown` | it never arrived, was refused and saved nothing, is older than 24 hours, or is another user's |

The web app asks before it sends another body to the same method and path while the answer to the first is missing: `done`
means the first version was saved, and the changed one is not sent until the person has read that and saves again. It also
asks when the dialog or page of an unanswered write closes: the same action later goes out under a new key. Another chat
message or file goes out all the same. Previews, and the point of sale's sales, card payments and closing (which have their
own ids), are not asked about.

A key belongs to the user: another user's equal key is another action. Uploads (JSON with the file inside) work like any
write. Reads and the routes used without a session (signing in, registration, recovery, share links, webhooks received) ignore
the header. What is kept and how: [SECURITY-MODEL.md](SECURITY-MODEL.md#answers-kept-for-repeated-requests).

## Session security (client obligations)

Authentication uses an `HttpOnly; Secure; SameSite=Strict` cookie (`__Host-einv_sid`, or `einv_sid`
when `COOKIE_SECURE=false` in development). A stolen cookie alone is useless because every request
is also bound to the device:

1. **Device key.** On register, login or recover, the browser generates a non-extractable
   ECDSA P-256 key pair with WebCrypto, stores the `CryptoKeyPair` in IndexedDB and sends the
   public key as `device_key`: base64url (no padding) of the 65-byte raw uncompressed point
   (`crypto.subtle.exportKey("raw", publicKey)`). Store the pair only once the server took it: a request signed with
   another key ends the session.
2. **Fingerprint.** `fingerprint` is a lowercase hex SHA-256 of stable browser traits
   (user agent, languages, time zone, hardware concurrency, platform, colour depth).
3. **Every authenticated request** carries:
   - `X-Einv-Ts`: current Unix time in milliseconds.
   - `X-Einv-Fp`: the same fingerprint hex.
   - `X-Einv-Sig`: base64url (no padding) of the ECDSA-SHA256 signature in raw `r||s` form
     (64 bytes, which is what WebCrypto produces) over the UTF-8 string
     `"{ts}\n{METHOD}\n{path_and_query}\n{hex_sha256(body)}"`.
     `path_and_query` is exactly what is sent, for example `/api/companies/…/invoices?kind=invoice`.
     `body` is the exact request body bytes (empty string when there is no body).

A signature works once. The same signed request again (a browser sends one by itself when its connection closed without an
answer) does nothing and answers `409 request_repeated`; the session goes on. Sign the request anew, with the same
`Idempotency-Key`, to get the first answer.

The server rejects requests whose timestamp is more than 5 minutes away from server time, a different fingerprint or `User-Agent`, or a client IP outside the
bound network (`SESSION_IP_BINDING=strict|subnet|off`). A binding mismatch revokes the session.

## Auth

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| POST | `/api/auth/register` | `{name, email, password, device_key, fingerprint}` | `201 {user}` + cookie |
| POST | `/api/auth/login` | `{email, password, totp?, email_code?, device_key, fingerprint}` | `200 {user}` + cookie (with a second factor, over https: also `Secure-Session-Registration`, docs/SECURITY-MODEL.md "Session protection"), or `401 totp_required` / `passkey_required` / `email_code_required` |
| POST | `/api/auth/recover` | `{email, recovery_key, new_password, email_code?, device_key, fingerprint}` | `200 {user}` + cookie, or `401 email_code_required` |
| POST | `/api/auth/logout` | – | `204` |
| GET | `/api/me` | – | `{user, companies: [CompanyRef]}` (`companies` is empty while `user.mfa` is false) |
| POST | `/api/auth/password` | `{current_password, new_password}` | `204` (other sessions revoked; clears `password_change_required`) |
| GET | `/api/auth/sessions` | – | `[Session]`, the 100 most recently used |
| DELETE | `/api/auth/sessions/:id` | – | `204` |
| POST | `/api/auth/totp/setup` | – | `{secret, otpauth_url, qr_svg}` (nothing stored yet) |
| POST | `/api/auth/totp/enable` | `{secret, code, password}` | `204`; a session without a second factor becomes a full one |
| POST | `/api/auth/totp/disable` | `{code, password}` | `204`, or `422 last_factor` when no passkey is left |
| POST | `/api/auth/dbsc/register` | header `Secure-Session-Response: <dbsc+jwt>` | Device Bound Session Credentials (no cookie or device signature needed, the browser calls it): `200 {session_identifier, refresh_url, scope, credentials: [{type: "cookie", name: "__Host-einv_bound", attributes}]}` + the bound cookie; `401 bad_proof` (wrong, used or expired challenge or authorization token, bad signature), `401 session_binding_mismatch`, `409 already_registered` |
| POST | `/api/auth/dbsc/refresh` | header `Sec-Secure-Session-Id`, then also `Secure-Session-Response` | Without a proof `403` with `Secure-Session-Challenge: "<challenge>";id="<session>"`; with the proof of it `200` (instructions as above) + a new bound cookie; `401 stale_challenge`; a proof from another key (or a `jwk` in it) ends the session: `403 {session_identifier, continue: false}`; a signed-out session `200 {session_identifier, continue: false}` |

Passwords must be 12–256 characters and not easy to guess (`422 too_common`: repeated or sequential
characters, a password of the breach corpus, a common or breached word with only digits or symbols around it, or
the name part of the account's email).
A change, reset or recovery may not reuse the current password or one of the four before it
(`422 new_password: password_reused`). A reset link is spent only when the new password is accepted.
Design: docs/SECURITY-MODEL.md, "Passwords".

**Mandatory second factor.** Every account needs TOTP or a passkey (docs/SECURITY-MODEL.md,
"Multi-factor authentication"). A session is *restricted* until one is proven or enrolled: only
`GET /api/me`, `POST /api/auth/logout`, the TOTP setup/enable endpoints, the passkey options/register
endpoints and `POST /api/auth/verify-email/resend` answer; everything else returns
`403 mfa_setup_required`. Registration, recovery and password reset open restricted sessions; a
password sign-in opens one only for an account without any factor. A restricted session of a user who
already has a factor cannot enrol another (`403 mfa_reauth_required`): sign in again with it.

- **Login:** TOTP accounts send `totp`. Passkey-only accounts get `401 passkey_required` and must use
  the passkey sign-in. An account without a factor that already holds company keys gets
  `401 email_code_required` and a 6-digit code by email; it repeats the request with `email_code`.
- **Recover:** the first valid request (correct recovery key) emails a code and returns
  `401 email_code_required`; repeat it with `email_code`.
- Codes are valid for 10 minutes and 5 attempts; asking again sends a new one (5 per hour). Without
  SMTP these steps return `403 email_code_unavailable`: there is no single-factor fallback. In local mode
  without SMTP, a request from that computer itself gets `401 local_code_required` instead: the code is shown
  in the Fiscenvo window and in `sign-in-code.txt` in its data folder, never in a response, and is sent back
  as `email_code` (docs/OPERATIONS.md "Who can open it").

```ts
type User = { id: string; name: string; email: string; totp_enabled: boolean; email_verified: boolean; passkeys: number; mfa: boolean;
              password_change_required: boolean }; // true: change the password before anything else (403 password_change_required)
type CompanyRef = { id: string; name: string; role: Role; has_logo: boolean; has_key: boolean; ai_enabled: boolean };
type Role = "owner" | "admin" | "accountant" | "viewer" | "cashier";
type Session = { id: string; created_at: string; last_seen_at: string; ip: string; user_agent: string; current: boolean };
```

`has_key: false` means the member's access is waiting to be re-granted by an owner or admin, for
example after a password recovery. Company endpoints then return `403 no_key_access`.

**Recovery.** `recovery_key` is the key shown once when a company is created. It restores the
owner's access to that company after a forgotten password. Memberships in other companies need a
re-grant by one of their admins.

## Roles

| Capability | owner | admin | accountant | viewer | cashier | employee |
| ---------- | :---: | :---: | :--------: | :----: | :-----: | :------: |
| Read everything in the company | ✓ | ✓ | ✓ | ✓ | | |
| Point of sale: sessions, sales (discounts up to the POS limit), refunds when allowed ([POS.md](POS.md)) | ✓ | ✓ | ✓ | | ✓ | |
| Customers, draft/issue invoices, payments, e-invoice submission | ✓ | ✓ | ✓ | | | |
| Edit company profile and e-invoicing settings, invite and revoke accountant/viewer/cashier/employee, audit log | ✓ | ✓ | | | | |
| Invite and revoke admins, rotate keys, new recovery key | ✓ | | | | | |
| Submit own expense claims (seeing only their own); approve others' claims: admin and owner ([EXPENSE-CLAIMS.md](EXPENSE-CLAIMS.md)) | ✓ | ✓ | ✓ | ✓ | | ✓ |
| Clock in and out, ask for corrections and leave, own timesheet, when linked to an employee record ([ATTENDANCE.md](ATTENDANCE.md)) | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ |
| Everyone's attendance: schedules, corrections, leave and timesheet approval, reports | ✓ | ✓ | | | | |

Roles are ordered `employee < cashier < viewer < accountant < admin < owner`. The two below viewer see no
books, and `CompanyCtx` checks the path for them before any handler runs, so every other company route
answers `403`, whatever role check its handler makes:

- A **cashier** reaches only `GET /api/companies/:cid` (the app shell), its logo and
  `/api/companies/:cid/pos/*`; there it sees only its own sessions and receipts (any POS sale too when it
  may refund), a till catalogue without cost and a customer search by name or TRN. Linked to an employee
  record, it also reaches its own time (`/attendance/me/**`) and `GET /notifications`.
- An **employee** reaches only `GET /api/companies/:cid` (the company's name; the rest of the profile is
  left out), `GET /logo`, `/claims/**` (except `/claims/extract`, which uses cloud AI), its own time
  (`/attendance/me/**`, [ATTENDANCE.md](ATTENDANCE.md)) and `GET /notifications` (its own clock-out
  reminder only). `GET /api/companies/:cid` says whether the member clocks (`clocks: true`).

The same applies everywhere else, for both:

- No API tokens or MCP access: a token never opens a company where its owner is a cashier or an employee.
- No messenger links, assistant, AI chat or plugin grants.
- Left out of consolidation and the practice view's figures.
- No management packs, and no CRM tasks or project time assigned to them.
- Their own account (password, two-factor, passkeys, sessions) is under `/api/auth`, as for everyone.

### Access per area

An owner or admin can lower a viewer's, accountant's or admin's access to each functional area below
what their role allows (FTA checklist 2.12; [SECURITY-MODEL.md → Access per area](SECURITY-MODEL.md#access-per-area)).
Areas: `sales`, `purchases`, `inventory`, `pos`, `crm`, `projects`, `files`, `bank`, `accounting`, `tax`,
`people`, `payroll`, `attendance`, `reports`, `settings`, `team`. Levels: `full` (the role's own access), `view`,
`none`, and for an accountant's or a viewer's `payroll` also `totals`.

- Restrict-only: a stored level is always below the role's own; `full` and `default` store nothing.
  Owners are never restricted; only an owner restricts an admin; an admin restricts accountants and
  viewers; nobody restricts themselves; cashiers and employees cannot be restricted.
- The one grant: `payroll: "totals"` puts the payroll postings (monthly totals) into an accountant's or a
  viewer's books: ledger reports, statements, Corporate Tax, the FAF (no `payroll_not_included`
  warning), budget actuals, consolidation and management packs, as an owner's. It opens no payroll route
  (those stay owner and admin, `403 forbidden`), is not a restriction (no `skipped: "access"`, packs
  still sent) and is refused for an admin's payroll or any other area (`422 access.<area>: invalid`). An
  admin keeps the payroll postings with `payroll: "none"` (only the payroll routes close).
- Every company route belongs to an area (`backend/src/access.rs`, `route_scope`). `GET`/`HEAD` need
  `view`, other methods `full`; routes that show records of other areas also need `view` there. Refusals
  answer `403 area_restricted`, before the role checks of the handler. A route the map does not know is
  refused to a restricted member.
- Areas of note: sales orders are `sales`; delivery notes `sales` with a view of `inventory` (they move stock
  at a location); the dashboard needs `reports`, `sales` and `purchases`; `/faf` needs `tax`, `sales`,
  `purchases`, `accounting`; `/export`, `/import`, `/archive`, `/migrate`, `/custom-reports` and
  `/report-packs` need every area; `GET /custom-fields` is open to every member (the forms of every area
  read it), its `PUT` and `/automation-rules` are the `settings` area; likewise `GET /dimensions` is open to every
  member and its writes are the `settings` area, `/custom-fields/values/:object/:id`
  the object's areas (a delivery note's also `inventory`, a payment batch's `bank`); `/customers/:id/timeline`
  needs `crm` and `sales`; `/history/:kind/:id`
  the kind's area; `/files` needs `files` (each folder can narrow it to an area or to named members,
  [FILES.md](FILES.md#access); `/files/:id/expense` also `purchases`; a file's links show only to members who see
  the linked record's areas, and a file linked to an employee or applicant only to members with `people`,
  [FILES.md](FILES.md#links-to-records)); `/projects` needs `projects`, `sales` and
  `purchases` (`/projects/:id/invoice` `sales`, `projects`, `purchases`), time entries, the timer and the timesheet
  `projects` only; `/people` and `/recruitment` need `people` (owner and admin roles only, like payroll), except
  `/people/me` (self-service, the caller's own record only: profile, salary slips, certificate requests), which needs
  no area, and `/people/:id/certificates` and `/people/emiratisation`, which need `payroll` and `people` (certificates
  show the wage, Emiratisation counts nationals by theirs). Matching a
  bank line to a payroll run needs `bank` and payroll totals in the books; to a returned salary, an owner or
  admin with `payroll`. `GET /members` (the
  names for pickers) stays readable, as `{user_id, name}` only without the `team` area; invitations,
  revocations, the audit log and the access editor are the `team` area. Plugin buttons and widgets
  (`/plugins/actions`, `/plugins/widgets`, `/plugins/:id/actions/:action`) stay open: the plugin runs with
  the member's access. `GET /trash` and `GET /notifications` leave out the restricted areas' records;
  `POST /automation/run` answers `{skipped: "access"}` for a restricted member (not for an admin restricted
  in payroll or attendance only). `/attendance/me/**` (a member's own clock) belongs to no area; the rest of
  `/attendance` is the `attendance` area, which, like `payroll`, only owners and admins reach. Writes that change another area's records need `full` there too: self-billed invoices
  need `purchases` (`view` to read them or `?kind=self_billed`); bank matches and resets need `sales` for
  invoice links and `purchases` for expense and claim links, `POST /bank/transactions/:id/expense`
  `purchases`; `POST /tokens` with `company_ids` and `POST /api/oauth/authorize` need `settings` in every
  company granted.
- API tokens, OAuth/MCP connections, messenger links, the assistant and plugin grants act with their
  member's restrictions. Agent and MCP tools have areas too: the assistant is not offered a restricted
  tool, and an MCP or plugin call to one fails ("Your access in this company does not include …").
- `GET /api/companies/:cid` returns `access: {area: level}`, what the member reaches in each area (the
  role's own level, lowered by the restrictions).

## Companies

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| POST | `/api/companies` | `{profile, logo?}` | `201 {company, recovery_key}` |
| GET | `/api/companies/:cid` | – | `Company` |
| PUT | `/api/companies/:cid` | `{profile, profile_version?}` | `Company`. Send the version read with the profile. A stale save returns `409 profile_changed`, including after a restore or key rotation. |
| GET | `/api/companies/:cid/logo` | – | image bytes (`image/png`, `image/jpeg` or `image/webp`), 404 if none |
| PUT | `/api/companies/:cid/logo` | `{logo: dataUrl \| null}` | `204` |
| GET | `/api/lookup/lei/:lei` | – | `{lei, legal_name, status, country, registration_status}` (GLEIF) |

`logo` is a `data:image/png|jpeg|webp;base64,…` URL of at most 512 KiB decoded. SVG is rejected.

```ts
type Emirate = "AUH" | "DXB" | "SHJ" | "AJM" | "UAQ" | "RAK" | "FUJ";
type Address = {
  street: string;          // required
  building?: string; additional?: string;
  city: string;            // required
  emirate?: Emirate;       // required when country == "AE"
  region?: string;         // state/province, required when country != "AE" (PINT AE needs a subdivision)
  po_box?: string; postal_code?: string;
  country: string;         // ISO 3166-1 alpha-2, default "AE"
};
type LegalIdType = "TL" | "EID" | "PAS" | "CD"; // trade licence, Emirates ID, passport, Cabinet decision

type CompanyProfile = {
  legal_name: string;              // 2..200, required
  legal_name_ar?: string;
  trade_name?: string;
  legal_form: "llc" | "sole_establishment" | "civil_company" | "free_zone_company" |
              "free_zone_establishment" | "branch" | "pjsc" | "private_jsc" | "partnership" | "other";
  legal_id_type: LegalIdType;      // default "TL"
  legal_id: string;                // trade licence number etc., required
  legal_id_authority?: string;     // required when legal_id_type == "TL" (e.g. "Dubai DET", "DMCC")
  passport_country?: string;       // ISO alpha-2, required when legal_id_type == "PAS"
  licence_expiry?: string;         // date
  vat_registered: boolean;
  vat_expected_on?: string;       // first grounds for anticipating taxable supplies above AED 375,000 in 30 days, up to UAE today
  trn?: string;                    // 15 digits, ^1\d{12}03$ — required when vat_registered
  tin?: string;                    // 10 digits ^1\d{9}$ — defaults to the first 10 digits of ct_trn, else of trn
                                   // (not for a VAT group member: 422 tin: required without one of its own)
  ct_trn?: string;                 // corporate tax TRN, 15 digits
  vat_group?: boolean;             // a member of a VAT Tax Group: trn is the group's (E-INVOICING.md "Excluded
                                   // transactions and VAT groups"). Changes of registered data are recorded on save
                                   // (E-INVOICING.md "Changes of registered data")
  lei?: string;                    // ISO 17442, 20 chars, MOD 97-10 check
  duns?: string;                   // 9 digits (format only, no checksum since 2006)
  address: Address;
  phone?: string;                  // E.164, e.g. +97143001234
  email?: string;
  website?: string;                // https URL
  // Neither prefix may be SB- or SBCN-, including either followed only by digits.
  invoice_prefix: string;          // default "INV-"
  credit_note_prefix: string;      // default "CN-"
  payment_terms_days: number;      // 0..365, default 30
  bank?: { bank_name?: string; account_name?: string; iban?: string; swift?: string }; // iban: ISO 13616 mod-97
  invoice_footer?: string;
  brand_color?: string;            // #rrggbb
  dirham_sign?: boolean;           // AED amounts with the Dirham sign (U+20C3) instead of "AED" in the app and on PDFs
                                   // (SALES.md "The Dirham sign"); frozen with the seller on issue
  einvoice_batch_lines?: boolean;  // e-invoices write a line of several batches once per batch (BTAE-24; frozen
                                   // with the seller on issue; E-INVOICING.md "Batch numbers")
  tax_agency_name?: string;        // the tax agency filing for the company, with its TAN (letters/digits, ≤ 20)
  tan?: string;                    // each name requires its number and the other way round (422 …: required)
  tax_agent_name?: string;         // the tax agent, with the TAAN; both pairs head the FAF (FAF.md)
  taan?: string;
};

type Company = { id: string; role: Role; key_version: number; created_at: string; profile: CompanyProfile; profile_version: string;
                 access: Record<Area, Level> }; // what this member reaches per area (see Roles → Access per area)
```

## Validation codes

Field errors use these codes: `required`, `too_short`, `too_long`, `invalid`, `invalid_email`,
`invalid_phone`, `invalid_url`, `invalid_trn`, `invalid_tin`, `invalid_lei`, `invalid_duns`,
`invalid_iban`, `invalid_date`, `invalid_decimal`, `out_of_range`, `invalid_image`, `image_too_large`.

## Customers

`whatsapp_consent` is optional on a customer. Supply `{phone, date, language}` with the customer's normalized
phone, consent day through today and `en` or `ar`. Clear it with null. Customer timeline entries can carry
`delivery` (accepted, held, sent, delivered, read or failed). See [MESSENGERS.md](MESSENGERS.md#customer-templates).

`GET|POST /api/companies/:cid/customers`, `GET|PUT|DELETE /api/companies/:cid/customers/:id` (`DELETE` answers
`409 virtual_account_open` while its [virtual account](#virtual-accounts) is being opened, open or being closed). `POST`
and `PUT` answer `409 duplicate` when another customer has the TRN ([Repeated records](#repeated-records)). `GET
/customers/:id` also gives `open_documents`: how many drafts, open quotes and orders and running recurring invoices name
it. While a customer is in Trash, issuing, converting or invoicing them answers `422 customer_id: in_trash`.

`POST /api/companies/:cid/customers/:id/peppol-check` (accountant; API tokens need `full`) asks the company's
e-invoicing provider whether the customer is on Peppol (its `peppol_endpoint`, else `0235:` and its TIN) and saves
the answer as its `einvoicing_status` (`on_peppol`, else `not_onboarded`; `not_subject` stays): `200 Customer &
{ registered: boolean }`. `422 tin: required` without a TIN or participant id, `409 no_lookup` when the provider has none (the sandbox, A-Cube), `424 asp_error` when it does
not answer. The optional body `{updated_at}` binds the lookup to the editing form’s original version.
A negative lookup clears an elapsed expected start date. Reporting endpoints 9900000097–99 are derived on issue,
omitted on contact save and ignored for lookup. The lookup returns `409 customer_changed` if another edit landed before the lookup or while the provider answered ([E-INVOICING.md](E-INVOICING.md#buyers-not-on-peppol-and-buyers-abroad)).

Every record people edit (customers, items, invoices, credit notes, quotes, expenses, purchase orders,
projects, deals, employees) carries `custom_fields`, its values of the company's custom fields
([CUSTOMIZATION.md](CUSTOMIZATION.md)); an issued invoice changes them through
`PUT /custom-fields/values/invoice/:id`.

`PUT` takes the customer as read, with its `updated_at`: if the customer changed since, nothing is saved
and the answer is `409 customer_changed` (reload and retry). Without `updated_at` the last write wins (both
versions are kept in the history). Every other record with a form works the same way
([Concurrent edits](#concurrent-edits)).

A customer's `payment_terms: { days: 0..365, end_of_month }` (optional) sets the due date of its invoices when
they are issued, also on recurring runs without days of their own. The invoice editor previews this date and
leaves it for issue to resolve unless you enter a date yourself. Without customer terms it uses the company's `payment_terms_days`
([SUPPLIERS.md](SUPPLIERS.md#payment-terms)).

```ts
type Customer = {
  id: string; created_at: string; updated_at: string;
  kind: "business" | "government" | "individual";
  name: string;                    // display / trade name, required
  legal_name?: string;             // required for business and government
  legal_name_ar?: string;
  trn?: string;                    // ^1\d{12}03$
  tin?: string;                    // ^1\d{9}$, defaults from trn
  legal_id_type?: LegalIdType; legal_id?: string; legal_id_authority?: string; passport_country?: string;
  peppol_endpoint?: string;        // its Peppol participant id when not its TIN: 10 digits under 0235, or
                                   // "scheme:value" with an EAS scheme ("9930:DE123456789", a GLN "0088:…" with its
                                   // check digit); 422 peppol_endpoint: invalid. A predefined endpoint is never
                                   // kept: 9900000098 without einvoicing_status becomes not_onboarded. Only an
                                   // individual without TRN and TIN keeps it: it makes it a business buyer
  einvoicing_status?: "on_peppol" | "not_onboarded" | "not_subject"; // unset: on Peppol with its TIN. Not onboarded
                                   // (until einvoicing_from) or not subject: e-invoices go to 0235:9900000098
                                   // (9900000099 on an export) and the buyer gets the PDF too
  einvoicing_from?: string;        // YYYY-MM-DD: when a not_onboarded buyer goes live (dropped for other statuses)
  foreign_tax_id?: string;         // its VAT or tax number abroad (up to 50, spaces and dashes dropped): the buyer
                                   // identifier (IBT-046) of a buyer without a UAE TIN
  ship_to?: Delivery[];            // up to 20 delivery addresses (each with an address), offered as "Deliver to"
  email?: string; phone?: string;
  address: Address;
  notes?: string;
  self_billing_agreed?: string;    // YYYY-MM-DD: the written self-billing agreement with this supplier (needs trn,
                                   // 422 trn: required); self-billed invoices need it (E-INVOICING.md "Self-billing")
  self_billing_until?: string;     // its last day (422 self_billing_until: out_of_range before the agreement); none:
                                   // open-ended. Self-billed documents after it: 422 customer.self_billing_until
  self_billing_invoices_only?: boolean; // tax invoices only: a self-billed credit note is refused
                                   // (422 customer.self_billing_invoices_only: not_covered)
  self_billed_by?: { agreed_on: string; valid_until?: string; invoices_only?: boolean }; // this customer raises our
                                   // tax invoices (and credit notes) under self-billing: its 389/261 e-invoices are
                                   // booked as our sales (needs trn; E-INVOICING.md "Self-billed by your customers")
  same_vat_group?: boolean;        // a member of our VAT group: its invoices until 31 Dec 2028 are excluded from
                                   // e-invoicing on issue (tax_group)
  custom_fields?: Record<string, string | boolean | string[]>; // the company's custom fields (CUSTOMIZATION.md),
                                   // checked on save: 422 custom_fields.<key>: invalid | required | invalid_choice | …
  rc_declarations?: {              // its written declarations for the domestic reverse charge (TAX-FILING.md
    goods_types: string[];         // "Domestic reverse charge"): RC_GOODS but metal scrap (422 …goods_types:
    received_on: string;           // per_supply: declared on each invoice), up to 50; needs trn (422 trn: required)
    valid_until?: string; file_id?: string;
  }[];
  trn_verified_on?: string;        // YYYY-MM-DD: its TRN last checked with the FTA's TRN verification tool
  trn_verification_file_id?: string;
  designated_zone?: string;        // the VAT designated zone it is established in, as the FTA's list names it (up to 100)
  price_list_id?: string;          // its price list (ITEMS.md "Price lists"); 422 price_list_id: invalid
  credit_limit?: string;           // AED, two decimals: what it may owe (STATEMENTS.md "Credit control"); 422 out_of_range
  credit_hold?: boolean;           // no new invoice or confirmed order without an owner's or admin's reason
  dunning_pause?: { until?: string; reason?: string }; // payment reminders stopped (until the day, included)
  credit?: { limit; hold; owed; orders; exposure; mode; include_orders }; // GET only: its credit in AED
};
```

Suppliers carry the declarations the company gave them (`rc_declarations_given`, the same shape, metal scrap allowed).

### Virtual accounts

A customer's own IBAN at the company's bank, through a bank connection whose bank offers virtual accounts
([VIRTUAL-ACCOUNTS.md](VIRTUAL-ACCOUNTS.md)). Sales and a view of the bank area; writes need an API token with the
`full` scope.

```ts
type VirtualAccount = {
  id: string; customer_id: string; status: "pending" | "active" | "closing" | "rejected" | "closed";
  number: string | null; iban: string | null;   // iban only with valid check digits
  currency: string | null; bank_account_id: string | null; bank_account: string | null; // the account it pays into
  provider: string; sandbox: boolean;            // a bank's test environment: no real money
  sandbox_disconnected?: boolean;                // GET warns when the test mapping is no longer available
  reason: string | null;                         // the bank's reason code, or `bank_unavailable` while its answer is unknown
  created_at: string; updated_at: string;
};
```

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| GET | `/api/companies/:cid/customers/:id/virtual-account` | – | `{virtual_account: VirtualAccount \| null, offers: {bank_account_id, name, currency, provider, sandbox}[]}`: its live one, else its latest; `offers` (for owners and admins without a live one) are the mapped accounts of connections that offer virtual accounts |
| POST | `/api/companies/:cid/customers/:id/virtual-account` | `{bank_account_id}` | `VirtualAccount` (`active`, `rejected`, or `pending`: the bank is opening it, or its answer was lost, `reason: bank_unavailable`). Owner/admin. `422 bank_account_id: invalid` (no offer for it); `409 virtual_account_exists`; `bank_*` errors (nothing is kept); `409 sync_running` |
| POST | `/api/companies/:cid/customers/:id/virtual-account/refresh` | – | `VirtualAccount`: asks the bank about a pending opening (sent again with the same key when the bank never received it) or a closing. Owner/admin; `404` without a live one; `409 bank_not_supported` when no connection reaches it now (a sandbox one is never reached through a live connection); `409 virtual_account_changed` when another request changed it meanwhile |
| DELETE | `/api/companies/:cid/customers/:id/virtual-account` | – | `VirtualAccount` (`closing` before dispatch and until confirmed `closed`, retry with `/refresh` after interruption). Owner/admin; `409 virtual_account_pending`; `409 virtual_account_changed`; `bank_*` errors |
| POST | `/api/companies/:cid/customers/:id/virtual-account/statement` | `{from, to, save?}` | `{lines: {id, date, amount, currency, description, reference}[], file_id, sandbox}`: the bank's statement of it (`save`: a PDF in Files linked to the customer). Accountant+; `422 from \| to: invalid_date \| out_of_range` (from ≤ to ≤ today, at most 366 days); `409 virtual_account_pending`; `409 virtual_account_changed` (closed meanwhile: nothing remembered), `502 virtual_statement_incomplete` (over 5,000 rows, another page, missing or invalid lines) |

Customer statements (`GET /customers/:id/statement`) carry `party.pay_to: {iban, currency} | null`, and bank line
suggestions the reason `virtual_account`.

## Invoices and credit notes

```ts
type Delivery = {                  // deliver-to (IBG-13)
  party_name?: string;             // IBT-070, required with party_id
  party_id?: string;               // the recipient's TRN or TIN ("Delivery to Party ID")
  emirate?: Emirate;               // destination for online consumer orders without a full address (VATP033)
  address?: Address;               // validated like any address (422 delivery.address.<field>)
  date?: string;                   // actual delivery date (IBT-072)
};

type TaxCategory = "S" | "Z" | "E" | "O" | "AE" | "N"; // standard 5%, zero, exempt, out of scope, reverse charge,
                                                       // N: every line of a profit margin scheme invoice (set by the server)
type ItemType = "G" | "S" | "B";                 // goods, services, both

type Line = {
  description: string;             // required
  name?: string;                   // defaults to description
  item_type: ItemType;
  hs_code?: string;                // required for G and B when issued as an e-invoice (not to a consumer)
  service_code?: string;           // service accounting code (BTAE-17, up to 50), from the item: required for S and B
                                   // on issue only under the legacy PINT AE release (E-INVOICING.md "PINT AE versions")
  quantity: string;                // > 0, max 4 decimals
  unit_code: string;               // UN/ECE Rec 20 or Rec 21 (PINT AE list, ibr-cl-23; 422 lines.N.unit_code: invalid):
                                   // H87 piece, C62 unit, HUR hour, DAY, MON, KGM, MTR, LTR, E48 service, XBX box, …
  unit_price: string;              // >= 0, max 4 decimals, retained on printed documents. Totals use 2.
  discount_percent?: string;       // 0..100
  tax_category: TaxCategory;       // rate is implied: S and AE → 5, Z → 0, E and O → none
  exemption_code?: "DL8.46.1" | "DL8.46.2" | "DL8.46.3" | "DL8.46.4"; // required for E
  rc_goods_type?: string;          // required for AE: DL8.48.3.1|DL8.48.3.2|DL8.48.3.3|DL8.48.8.1|DL8.48.8.2|DL8.48.8.3
  gtin?: string;                   // required for AE (Peppol scheme 0160)
  purchase_price?: string;         // N lines (margin scheme): what one unit cost to buy, required on issue; set on issue
                                   // from margin_sources when they are given
  margin_sources?: string[];       // N lines: the margin_goods purchase of the goods and costs of buying them with no input
                                   // tax recovered (up to 20); on issue 422 lines.N.margin_sources: invalid |
                                   // input_tax_recovered | no_purchase | already_sold (TAX-FILING.md "Profit margin
                                   // scheme records")
  origin_country?: string;         // country of origin of the goods (IBT-159, ISO 3166; 422 …origin_country: invalid)
  project_id?: string;             // the project it bills (PROJECTS.md)
  project_work?: boolean;          // time or a cost billed from that project: no part of its fixed fee
  order_line?: { id: string; line: number }; // the sales order line (or standalone delivery note line) it bills:
                                   // goods billed so left stock on their delivery note; checked on issue (the same
                                   // item_id), when the line takes the batches, serials and kit components that left
                                   // (SALES-ORDERS.md)
  components?: { item_id: string; quantity: string }[]; // frozen per unit on issue for a uniform kit
  kit_deliveries?: { quantity: string; components: { item_id: string; quantity: string }[] }[];
                                   // read-only, instead of components for mixed compositions in delivery order
  deposit_id?: string;             // deducts the advance of this issued deposit invoice: quantity −1 (the only negative
                                   // quantity), the advance as unit_price, in the deposit's tax category, no discount
  deposit_rate?: string;           // read-only: that deposit's exchange rate, set on issue (2400 leaves at it)
  deposit_aed?: string;            // read-only, set on issue: the AED left of a foreign deposit in 2400, taken by
                                   // the line that leaves nothing of it (a credit note's: of what its invoice deducted)
  asset_id?: string;               // sells this fixed asset (the register's id): S, Z or E (O from a seller outside VAT), once per document, not with
                                   // item_id, deposits, agent or margin invoices; on issue the asset is disposed of at the
                                   // tax date with the line's net as proceeds (other income on that date), a credit note
                                   // for cancellation or return covering the sale including debit notes takes it back. Needs full
                                   // accounting access to save, issue or draft a note of it (403 area_restricted).
                                   // 409 asset_disposed, period_locked (an entry of the asset in closed books, or of the
                                   // capital assets scheme in a filed VAT period or closed books);
                                   // 422 lines.N.asset_id
  retention?: boolean;             // read-only: on-release retention left off this tax invoice (quantity −1, set from
                                   // `retention`, SALES-ORDERS.md "Retention")
  retention_of?: string;           // releases the on-release retention of this issued invoice of the same customer and
                                   // currency (at most what it still holds, checked on issue: 422 lines.N.retention_of)
  retention_rate?: string;         // read-only, set on issue: that invoice's exchange rate (1105 leaves at it)
  retention_aed?: string;          // read-only, set on issue: the AED left of a foreign retention in 1105, taken by the
                                   // release that leaves nothing of it
  rounding?: string;               // a progress certificate's line (and a credit note of it): the fils, at most 0.02 either
                                   // way, its net differs by from quantity × price; set by the server on certificates
  summary?: boolean;               // the total of many sales or refunds kept elsewhere (no item_id): its quantity counts
                                   // no goods, so credit notes are limited by value only (marketplace summaries)
  would_be_taxable?: boolean;      // an out-of-scope (O) line for a supply made outside the UAE that would be taxable
                                   // here (Decree-Law Art. 54(1)(b)): a taxable supply in the supplies-based recovery
                                   // percentage (TAX-FILING.md "Partial exemption"); dropped on other lines
};

type Payment = { id: string; date: string; amount: string; method: string; reference?: string;
                 online?: boolean;          // recorded from a Stripe payment link
                 rate?: string;             // AED per unit on its day, when it differs from the document's rate
                 rate_missing?: string;     // the day whose rate could not be had yet; filled in later (FX-RATES.md)
                 applied_with?: string };   // credit applied between an invoice and a credit note: the other document's id
// On an invoice, entries are money received, or credit applied from a credit note.
// On a credit note, entries are refunds paid back to the customer, or credit applied to an invoice;
// `totals.due` is the credit left and `payment_status` is `unpaid` (open credit), `partial` or `paid` (used).

type Totals = {
  line_total: string; tax_exclusive: string; tax_total: string; tax_inclusive: string;
  paid: string; due: string;
  breakdown: { category: TaxCategory; rate: string | null; taxable: string; tax: string }[];
  tax_total_aed: string; tax_inclusive_aed: string;     // equal to the above when currency == AED
  margin_vat: string; margin_vat_aed: string;           // VAT owed on the margins of N lines, never on the document
  lines: { net: string; tax: string; net_aed: string; tax_aed: string; margin_vat: string; margin_vat_aed: string }[];
};

type Invoice = {
  id: string;
  kind: "invoice" | "credit_note" | "self_billed";       // self_billed: we raise the supplier's tax invoice, or with
                                                        // credit_note its tax credit note (below)
  status: "draft" | "issued";
  payment_status: "unpaid" | "partial" | "paid" | "written_off"; // credit notes are always "paid"; written_off:
                                  // nothing more is due because the rest is written off as a bad debt
  number: string | null;          // assigned on issue (self-billed: their own series, SB-00001; their credit
                                  // notes another, SBCN-00001)
  uuid: string | null;            // BTAE-07, assigned on issue
  type_code: string | null;       // 380, 480, 381, 81 or (self-billed) 389 and 261 — assigned on issue
  customer_id: string;
  customer: Customer | null;      // snapshot frozen on issue; live record for drafts
  issue_date: string; due_date?: string; supply_date?: string; // supply_date must be on or before issue_date; dropped
                                  // on credit and debit notes. Use debit_note.event_date for discovery.
  stock_release_date?: string;    // warehouse dispatch day, frozen on issue for stock and Excise.
                                  // Defaults to delivery.date, supply_date, then issue_date.
  currency: string;               // ISO 4217, default "AED"
  exchange_rate?: string;         // to AED, max 6 decimals; when currency != AED and left out, the Central
                                  // Bank of the UAE's rate for the date of supply (FX-RATES.md), else required
  transaction_flags: string;      // BTAE-02, 8 chars of 0/1, default "00000000"
  purchase_order?: string; buyer_reference?: string;
  period_start?: string; period_end?: string;            // required for summary invoices (flag 4), within one calendar
                                  // month (422 period_end: not_same_month). Summary invoices need supply_date in this period.
  billing_frequency?: "DLY" | "WKY" | "Q15" | "MTH" | "Q45" | "Q60" | "QTR" | "YRL" | "HYR" | "OTH"; // IBT-008 of a
                                  // continuous supply: needs the period; OTH needs notes (422 notes: required)
  contract?: { reference: string; value?: string }; // IBT-012 and BTAE-05 (up to 100 characters; the value in the
                                  // document's currency); on issue taken from a CRM contract linking the invoice
  retention?: { percent: string; cap?: string; vat: "upfront" | "on_release";
                schedule?: { date: string; percent: string }[] }; // retention held back (SALES-ORDERS.md "Retention");
                                  // invoices only, not on advances, debit notes, margin, agent or deemed sales
  retention_totals?: { withheld: string; held: string; being_invoiced?: string; releasable?: boolean };
                                  // read-only: withheld and still held; on release, the part of it on release drafts
  due_later?: { [day: string]: string }; // read-only: what it asks for on each later day a release falls due
  retention_events?: { id: string; date: string; amount: string; kind: "release" | "write_off"; reason?: string }[];
                                  // read-only: upfront retention released or written off
  certificate?: { number: number; order_number: string; contract: string; to_date: string; previous: string };
                                  // read-only: the progress certificate of a sales order's invoice
  payment_means: "1" | "10" | "20" | "21" | "30" | "49" | "54" | "55" | "68"; // the UAE list: not defined (deemed
                                  // supplies), cash, cheque, banker's draft, credit transfer, direct debit, credit
                                  // card, debit card, online payment service; "42" and "48" of drafts saved before
                                  // become "30" and "54", other codes 422 payment_means: invalid
  delivery?: Delivery;            // deliver-to: full address required on e-invoices for e-commerce (flag 7) and for an export (flag 8)
                                  // to a buyer with a UAE address (422 delivery.address.street: required); kept by
                                  // its credit notes
  beneficiary?: { name?: string; id: string }; // free-zone beneficiary (BTAE-01) when not the buyer; dropped without
                                  // flag 1; flag 1 without any identifier: 422 beneficiary.id: required
  // For a linked credit or debit note the server takes the original number and issue date
  // from the issued document identified by original_invoice_id, including on issue.
  credit_note?: { original_invoice_id?: string; original_number?: string; original_issue_date?: string;
                  reason_code: "DL8.61.1.A" | "DL8.61.1.B" | "DL8.61.1.C" | "DL8.61.1.D" | "DL8.61.1.E" | "VD";
                  reason?: string;
                  previous_aed?: string; // external originals only, supply value after earlier credits, excluding VAT
                  values?: {before_aed: string; corrected_aed: string; vat_aed: string}[]; // read-only, original first
                  event_date?: string };  // credit notes: the day of the event it records (Art. 61(1)), not after
                                  // issue_date (422 credit_note.event_date: out_of_range); it is due 14 days later
  einvoice_excluded?: "sovereign" | "airline_ticket" | "airline_ancillary" | "airway_bill" | "financial_services"
                  | "tax_group" | "board_duties" | "non_taxable_individual" | "import_agent";
                                  // MD 243/2025 Art. 4(1)(a)–(j) as replaced by MD 269/2026. Checked and, when not given,
                                  // found on issue (E-INVOICING.md "Excluded transactions"): 422
                                  // einvoice_excluded: invalid | expired
  exclusion_evidence?: string;   // up to 500 characters, required for explicit (g), (h) and (i)
  customs_value_aed?: string;    // import_agent only, 0 to 1000 inclusive, two decimals
  customs_cleared_on?: string;   // import_agent only, through 2027-06-30
  debit_note?: { original_invoice_id?: string; original_number: string; original_issue_date: string;
                 reason_code: "DL8.61.1.B" | "DL8.61.1.C" | "DL8.61.1.E"; reason?: string; event_date?: string };
                                  // only on kind "invoice": a debit note (see below); supply_date is dropped
  lines: Line[];
  notes?: string; terms?: string;
  location_id?: string;           // stock location goods leave from (credit notes: return to); when a line has
                                  // an item_id it is set on issue: this one if active, else the issuer's default
  principal_id?: string;          // disclosed agent billing: the customer we sell for; sets flag 6
  emirate?: Emirate;              // the emirate of the establishment making the supply (Executive Regulation
                                  // Art. 72(2)): its VAT 201 box 1a–1g; `422 emirate: invalid`. Set on issue when
                                  // empty: the emirate of `location_id`'s location, else the company's; a credit or
                                  // debit note copies its invoice's; none on documents issued before 13 Dec 2026
                                  // (they count in the company's emirate)
  principal?: Customer | null;    // that principal: frozen on issue, live on a draft
  margin_confirmed: boolean;      // margin scheme (flag 3): the user confirms Executive Regulation Art. 29(1)-(3)
  sales_order_id?: string;        // the sales order it bills or takes an advance for
  deposit: boolean;               // a tax invoice for an advance payment (Decree-Law Art. 25(7)): accrual net to 2400
                                  // until deducted; a credit note of it takes this from the deposit (SALES-ORDERS.md)
  expense_id?: string;            // self-billed: the expense (a supplier credit note for 261) it was booked as on issue
  payments: Payment[];
  totals: Totals;
  einvoice: EInvoice;             // its transmission (E-INVOICING.md "Transmission"), below
  replaces?: string;              // credit and re-issue: the invoice this draft replaces,
  reissued_as?: string;           // and on that invoice its replacement
  supply_dropped?: string;        // date of supply on a late sale or a copy counting on its issue date. Each further copy
                                  // keeps that day for the PDF, XML, customer page and VAT group membership
  moves_goods?: boolean;          // set on issue: it moves stock and excise goods (EXCISE.md)
  dispatched_by?: string;         // on a copy issued with the same goods, and on the credit note between: the invoice whose
                                  // dispatch stands for all three (E-INVOICING.md "Credit and re-issue")
  before_einvoicing?: true;       // issued before the company's go-live: may lack what only an e-invoice needs
  reissue_blocked?: boolean;      // delivery or asset disposal linked to this invoice
  b2c: boolean;                   // sold to a consumer (an individual without TRN, TIN, or Peppol endpoint,
                                  // excluding deemed supplies, regardless of personal foreign tax ID): a simplified tax invoice, never an e-invoice
                                  // (E-INVOICING.md "Sales to consumers"); frozen on issue, on a draft what issuing
                                  // would make it
  buyer_endpoint?: string;        // where its e-invoice goes, "scheme:value"; "0235:99000000xx": reported to the FTA
                                  // only (97 deemed supply, 98 buyer not on Peppol, 99 export), send the PDF
  deemed?: boolean;               // a deemed supply (flag 2) booked as VAT only: totals.due is 0, nothing to collect
  einvoice_due?: string;          // last day to issue and transmit, set on issue or voluntary election from go-live
                                  // it (E-INVOICING.md "Deadlines and penalties")
  issued_late_days?: number;      // set on issue: days a tax invoice or credit note came after the VAT law's period
  pint_version?: string;          // set on issue (and on correcting a refused e-invoice): the PINT AE release its XML
                                  // follows, "1.0.5" or "1.0.4" (E-INVOICING.md "PINT AE versions"); absent: 1.0.5
  einvoice_voluntary?: boolean;   // an excluded transaction sent all the same (…/submit?voluntary=true)
  imported_cutover: string | null; // set only by a move from another app (MIGRATION.md): not e-invoiced, not in VAT
  rate_unchecked?: boolean;       // a draft made on a day without a Central Bank rate (FX-RATES.md): the rate typed on its
                                  // source, or none; never issued automatically, cleared by saving or issuing it
  retention_outside_registration?: boolean; // bills retention without VAT, outside the VAT registration
  rc_declared_on?: string;        // metal scrap (DL8.48.8.3) under the reverse charge: when the buyer's declarations for
                                  // this supply were received (dropped without such a line)
  customs_declaration?: string;   // an export's customs declaration (BTAE-21, up to 50), printed in the e-invoice
  incoterms?: string;             // its Incoterms 2020 rule (BTAE-22): EXW|FCA|CPT|CIP|DAP|DPU|DDP|FAS|FOB|CFR|CIF
                                  // (422 incoterms: invalid)
  tax_free_tag?: string;          // a tourist's tax-free tag (up to 50): on issue 422 tax_free_tag: not_in_scheme |
                                  // below_minimum (under AED 250 of standard-rated goods excluding VAT)
  write_offs?: WriteOff[];        // bad debts written off (below)
  bad_debts?: { id: string; date: string; written_off: boolean; aed: string; vat: string }[]; // read-only: the
                                  // write-offs and the payments recovering them, with the VAT relieved or due again
  relief_from?: string | null;    // read-only, issued invoices: the day after which bad-debt relief is possible
  relief_ended?: true;            // read-only, issued invoices: the VAT registration ended, a write-off relieves no VAT
  vat_outside_registration?: true; // read-only, issued documents: their VAT is dated outside the VAT registration, in no
                                  // return (TAX-FILING.md "Tax calendar")
  export_evidence?: ExportEvidence; // a goods export's evidence (below)
  export_deadline?: string;       // read-only, goods exports only: the day the goods must have left by
  created_at: string; updated_at: string; issued_at?: string;
};

type WriteOff = { id: string; date: string; amount: string; reason?: string; notified_on: string;
                  notice_file_id?: string; account: string }; // account: the bad-debts account (6950 or its own code)

type ExportEvidence = {
  kind: "direct" | "indirect";
  exported_on?: string;           // the goods left the UAE (or entered a customs suspension); not before the supply
  customs_declaration?: string; transport_document?: string; official_evidence?: string; // up to 100 each
  suspension: boolean;            // put into a customs suspension: its customs declaration proves it
  extension_until?: string;       // the FTA's extension of the 90 days (Executive Regulation Art. 30(7))
  files: string[];                // up to 20 files of this company (422 files: invalid)
  note?: string;
  excise_deducted: boolean;       // read-only: its excise is deducted as an export (EXCISE.md)
};

type InvoiceSummary = Pick<Invoice, "id" | "kind" | "status" | "payment_status" | "number" |
  "issue_date" | "due_date" | "currency" | "customer_id" | "b2c" | "imported_cutover"> & { customer_name: string;
  total: string; due: string; total_aed: string; einvoice_status: string; einvoice_env: "live" | "test" | "sandbox";
  overdue: boolean; debit_note: boolean;
  credit_note: boolean;          // a credit note, sales or (kind self_billed) self-billed
  einvoice_due: string | null; einvoice_late: boolean; // its deadline, and whether it passed with no live transmission
  einvoice_excluded: string | null }; // why it is excluded from e-invoicing (null once sent voluntarily)

type EInvoice = {
  status: "not_sent" | "queued" | "submitted" | "accepted" | "rejected" | "failed"; // queued: the provider did not
                                  // answer; the automation run sends it again
  asp_ref?: string; message?: string; updated_at?: string; // the provider's reference and words, the last change
  provider?: string; env: "live" | "test" | "sandbox"; // where it went: only "live" counts as transmitted
  exchange?: { status: "pending" | "delivered" | "accepted" | "rejected" | "not_required"; at?: string }; // to the buyer
  reporting?: { status: "pending" | "reported" | "failed" | "not_required"; reference?: string; at?: string }; // to the FTA
                                  // (absent: the provider has not said)
  sent_at?: string; accepted_at?: string; // provider hand-over and buyer acceptance of the current transmission
  attempts?: { at: string; outcome: string; message?: string }[]; // the latest 20 hand-overs; outcome "error": no answer
  next_at?: string | null;        // when the automation run sends it again (queued) or checks on it
};
```

Linked credit and debit notes inherit an omitted establishment emirate from the invoice (company emirate if absent). They and all referenced invoices must agree on establishment emirate and online classification (`422 credit_location` for a mismatch). Online sales must also share a delivery emirate.

Credit-note reasons (Art. 61(1) of the VAT Decree-Law): `A` supply cancelled, `B` tax treatment
changed, `C` consideration altered, `D` goods or services returned, `E` tax charged in error,
`VD` volume discount (no original invoice needed). A credit note has no date of supply (`supply_date` is
dropped when it is saved and when it is issued): its tax reduces output tax in the period of its own date
(Federal Decree-Law 8/2017 Art. 63; TAX-FILING.md "Credit and debit notes: their own period").

A **debit note** raises an issued invoice. PINT AE has no debit-note document (its code list allows
only 380 and 480 for invoices), and the VAT Decree-Law asks for an additional tax invoice when the tax
goes up (Art. 62(1)), so a debit note is an invoice (`kind: "invoice"`, invoice numbering, 380/480)
with `debit_note` naming the original (`BillingReference`). Its reasons are the Art. 61(1) cases that
raise the tax: `B`, `C` or `E`. Set `debit_note.event_date` to the day the increase was identified
(defaults to the note's issue date). It must fall between the original and additional invoices' issue dates,
inclusive. VAT falls in that period (Art. 62(1)). The original `supply_date` is ignored.
See [E-INVOICING.md](E-INVOICING.md#debit-notes).

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| GET | `/api/companies/:cid/invoices?kind=invoice\|credit_note\|self_billed` | – | `[InvoiceSummary]` newest first; self-billed invoices and credit notes only with `kind=self_billed` |
| POST | `/api/companies/:cid/invoices` | `InvoiceInput` | `201 Invoice` (draft) |
| GET | `/api/companies/:cid/invoices/:id` | – | `Invoice` |
| PUT | `/api/companies/:cid/invoices/:id` | `InvoiceInput & { updated_at? }` | `Invoice` (drafts only); `409 invoice_changed` when it changed since the `updated_at` the editor read (the app's editor and the assistant always send it; without it the last write wins) |
| DELETE | `/api/companies/:cid/invoices/:id?updated_at=` | – | `204` (drafts only; `409 invoice_changed` when it changed since that version; left out: not checked; `409 charge_not_issued` for a debit note whose sale was credited to be charged again by `charge-vat`) |
| POST | `/api/companies/:cid/invoices/:id/issue` | `{updated_at?, credit_override_reason?}` (optional body) | Send the reviewed draft’s `updated_at` on confirmation. A changed draft returns `409 invoice_changed` before approval or issue. Without a revision, the request uses the current draft. Returns `Invoice` (422 lists PINT AE problems, and `issue_date` or `supply_date: before_vat` for a document with VAT and a tax point before 1 January 2018); `202` with the draft and its `approval` when the company's rules make it wait for approval ([PURCHASING.md](PURCHASING.md#approvals)): no number is used until an admin approves it (`POST …/approve`, which issues it; an owner's or admin's `credit_override_reason` is kept with the request and used if approving needs it). Past the customer's credit limit or on hold with credit control on: `409 credit_limit_exceeded` / `409 credit_hold`, or issued with `credit_check` (warn mode, or an owner's or admin's `credit_override_reason`, 3–500 characters; others `403`): [STATEMENTS.md](STATEMENTS.md#credit-control). A credit note with `original_invoice_id` is applied at once to what is still due on that invoice, which must be an issued invoice of the same customer (`422 credit_note.original_invoice_id: invalid`; ignored on an invoice). A debit note's `original_invoice_id` must be an issued invoice of the same customer too (`422 debit_note.original_invoice_id: invalid`); nothing is applied. A note correcting a sale the customer raised under self-billing while its agreement covers such notes: `409 self_billed_by_buyer` (the customer issues them) |
| POST | `/api/companies/:cid/invoices/:id/credit-note` | – | `201 Invoice` (draft credit note copied from an issued invoice, without its service period unless it is a summary invoice, which must state one: the note's revenue is of its own date, [LEDGER.md](LEDGER.md#service-periods-advance-payments); the assistant and plugins use `create_credit_note_draft`, which can also take lines and a reason and only sales invoices; `…/debit-note` the same). From an issued self-billed invoice: a self-billed credit note draft (`kind: "self_billed"` with `credit_note`, below; purchases access). `409 conflict` from a draft or a credit note |
| POST | `/api/companies/:cid/invoices/:id/debit-note` | – | `201 Invoice` (draft debit note from an issued invoice: its customer, currency, rate and lines, reason `DL8.61.1.C`; cut the lines down to the increase, then issue it). `409 conflict` unless the source is an issued invoice |
| POST | `/api/companies/:cid/invoices/:id/payments` | `{date, amount, method, reference?, account?, rate?, allow_duplicate?}` | `Invoice` (a payment on an invoice, `422 date: advance_required` for a receipt before the date of supply (also on a sale billed late), except a payment of the invoice it replaces (E-INVOICING.md "Credit and re-issue"). An invoice issued before the day it is dated takes money from the day it was issued, within one VAT period (`422 date: dated_later` when its date is in a later one: its VAT is due in the period of the payment, Decree-Law Art. 25(7)); a refund on a credit note; up to what is due on its date, `due` or `due_later`, else `422 amount: amount_exceeds_due`; `409 duplicate` for a [repeated one](#repeated-records)). `account`: where the money went, one of `GET /invoices/deposit-accounts` (`422 account: invalid`; docs/BANK.md "Recorded receipts"). `rate`: AED per unit of a foreign-currency document's currency when paid (default: the day's rate of the company's provider, else the document's; `422 rate: invalid` on an AED document, `rate: out_of_range \| invalid_decimal` above 100,000 or with more than six decimals); the difference from the document's rate is a realised exchange difference (docs/LEDGER.md "Exchange differences") |
| GET | `/api/companies/:cid/invoices/deposit-accounts` | – | `[{ code, name }]`: the accounts a payment can be recorded into: bank and payment-provider accounts (not cards, not archived), 1000 Cash, the undeposited funds account (1170, or the company's code of that role) |
| POST | `/api/companies/:cid/invoices/:id/apply-credit` | `{invoice_id?, amount?, date?}` | `Invoice` (the credit note): applies credit left to an issued invoice of the same customer and currency. No money moves. With no customer link on either document, the frozen buyer IDs must be present, nonzero and equal and the frozen TRNs must match. At another exchange rate the invoice books the difference on `date` (docs/LEDGER.md "Exchange differences"). The defaults are the corrected invoice, the most both allow and today. A date before either document's issue date returns `422 date: out_of_range`. `422 date: before_cutover` when either document was brought over at a migration cut-over on or after `date` |
| DELETE | `/api/companies/:cid/invoices/:id/payments/:pid` | – | `Invoice` (applied credit is removed from both documents). `409 payment_linked` when a bank line recorded, moved or deposited the payment. [Undo the bank match](BANK.md#recorded-receipts) first. `409 online_payment` for a payment or refund the payment provider reported (`online: true`): that money moved, and a sync would record it again; refund it instead. `409 opening_settlement` when it is dated on or before the cut-over of either document. `409 overpayment_refunded` when what would be left paid beyond the invoice's total no longer covers its overpayment refunds (refunded or pending, [Online payments](#online-payments-stripe)): that money was given back, so the invoice would show paid while the customer owes it; the same refuses undoing (as a whole: nothing of the match is undone) or replacing a bank match's payment. `409 settlement_payment` for one a marketplace settlement recorded ([MARKETPLACES.md](MARKETPLACES.md)). `409 pos_payment` for a payment taken at the till (a POS sale or refund): the register's records hold it too, so it is corrected with a POS refund |
| GET | `/api/companies/:cid/invoices/:id/xml` | `?record=<uuid>` optional | `application/xml` PINT AE UBL 2.1 (issued only). A record ID selects the exact `sent` or `attempt` XML on this invoice (otherwise `404`). The default is its current live submission, else XML generated now ([E-INVOICING.md](E-INVOICING.md#records)); `409 not_einvoice` for a B2C document |
| GET | `/api/companies/:cid/invoices/:id/pdf` | – | `application/pdf` copy (drafts marked DRAFT); quotes: `/quotes/:id/pdf` ([SALES.md](SALES.md#pdf-copies)) |
| POST | `/api/companies/:cid/invoices/:id/submit[?voluntary=true]` | – | `Invoice` (sends the XML to the configured ASP); `409 excluded` for an excluded transaction unless `voluntary=true` (then sent, `einvoice_voluntary`, audited `einvoice.voluntary`; `409 reissue_required` when it lacks what an issued invoice cannot get), `409 imported` for documents brought over from another app, `409 not_einvoice` for a B2C document (`b2c`), `409 conflict` "Already submitted" once a live provider took it ("Already validated…" while the sandbox or test service that took it is still the one set up), and for a live refusal the buyer or the FTA has or the provider is still working on (as `…/einvoice/correct` refuses it), `409 einvoice_busy` while another hand-over or check of it runs, `409 self_billed_by_buyer` for a sale a customer raised for us (it transmits it). `424 asp_error` when the provider did not answer: the document is then `queued`, with the attempt, and the automation run sends it again |
| POST | `/api/companies/:cid/invoices/:id/refresh` | – | `Invoice` (asks the ASP about it; an answer that says nothing new changes nothing). `409 provider_changed` when it went through another provider, account or environment than the one set up now; `409 einvoice_busy` while a hand-over, correction or another check of it runs; `424 asp_error` when the answer says nothing about it (the stored state stays), also when a bridge at a new address does not name the document's `uuid` |
| POST | `/api/companies/:cid/einvoices/submit` | `{ids: string[]}` (1–100) | `{results: [{id, status} \| {id, error, message?}]}`: each as `…/submit` (an excluded one: `excluded`); after the first `asp_error` the rest are `skipped`. `409 conflict` without a provider |
| GET | `/api/companies/:cid/einvoices/worklist` | – | `{phase, live_from, mandatory_from, counts: {to_send, late, refused, unconfirmed}, documents: [{id, kind, number, issue_date, einvoice_due, einvoice_status, state}], exposure: {total_aed, months: [{month, invoices, invoices_aed, credit_notes, credit_notes_aed}]}}`: issued e-invoices dated from the go-live (self-billed ones with purchases access), each with its deadline (set on issue, else computed now: issued while the go-live was thought later); penalties (Cabinet Decision 173/2026: AED 100 each, AED 5,000 a month for each kind) only from the mandatory date and never for an excluded transaction sent voluntarily or its notes. E-INVOICING.md "Deadlines and penalties" |
| GET | `/api/companies/:cid/invoices/:id/einvoice` | – | `[{id, kind: "sent" \| "attempt" \| "status" \| "tdd", created_at, uuid, sha256?, spec?, generator?, bytes?, status?, asp_ref?, message?, exchange?, reporting?}]`: its e-invoice record, oldest first, without the XML. `attempt` means no confirmed hand-over for this version. Use `…/xml?record=<id>` to download it |
| POST | `/api/companies/:cid/invoices/:id/einvoice/correct` | `{lines?, purchase_order?, buyer_reference?, payment_means?}` | `Invoice`: a blank string or `null` clears `purchase_order` or `buyer_reference` and omission preserves it. This corrects an e-invoice the provider refused before the buyer or the FTA had it (status `rejected`, or `failed` and never accepted, delivered or reported, with neither track still `pending`) and sends it again: the seller's (a VAT group member's with the group's TRN), buyer's and principal's details and a self-billed invoice's supplier account are taken again from their records, under the same number, dates and amounts and a new UUID; a provider that answers with the version it took before (it still holds the number) leaves it `rejected`, saying so (credit and re-issue it then). `lines` are the document's lines with only `name`, `item_type`, `hs_code`, `service_code` and `gtin` changed (`422 lines.N.<field>: as_issued` otherwise); the document takes the company's PINT AE release now set; `409 not_correctable`; `422` with PINT AE problems as on issue. Accountant+; tokens need `full` |
| POST | `/api/companies/:cid/invoices/:id/write-offs` | `{date, amount?, reason?, notified_on, notice_file_id?, previous_return_settled?}` | `Invoice`: writes off what is still due (default all) as a bad debt and claims its VAT back in the return of `date` ([TAX-FILING.md](TAX-FILING.md#bad-debt-relief)). `422 date: too_early` (not more than six months after the date of supply), `date: before_cutover` (a document brought over, on or before its cut-over), `previous_return_settled: required` (its VAT was in a return of the previous app: `true` confirms that it was reported and paid, once per invoice), `notified_on: required \| out_of_range` (after `date` or before the supply), `amount: out_of_range` (also more than was owed on `date`: retention withheld upfront is owed only from its release), `amount: credited` (more than is left once the invoice's own credit notes are counted: their VAT was already reduced; the default amount leaves them out), `notice_file_id: invalid`; `409 not_writable` (not an issued invoice of our sale, an advance or a deemed supply), `vat_not_reported` (its period's VAT return is not filed), `vat_unpaid` (settlement missing by the claim date), `period_locked`, `no_free_code`, `invoice_changed`. Accountant+; tokens need `full`; audited `invoice.written_off` |
| DELETE | `/api/companies/:cid/invoices/:id/write-offs/:wid` | – | `Invoice`: takes a write-off back; `409 period_locked` when its date or a later payment's is in a closed period. Audited `invoice.write_off_cancelled` |
| POST | `/api/companies/:cid/invoices/:id/opening-vat` | `{vat}` | `Invoice` (accountant, session only): the VAT in the total of an invoice brought over as one amount, once ([MIGRATION.md](MIGRATION.md#the-vat-in-what-is-brought-over)). `422 vat: out_of_range \| requires_vat_registration`; `409 opening_vat` when it has VAT already, or a credit note or bad debt used it. Audited `invoice.opening_vat_entered` |
| POST | `/api/companies/:cid/invoices/:id/bad-debt-notice` | `{amount?, email?, to?}` | `{file_id, notified_on, amount, vat_aed, emailed}`: the notice of the amount written off (English and Arabic; `amount` defaults to and is checked as for the write-off), kept in Files linked to the invoice and the customer; with `email: true` sent to `to` (up to 10) or the customer's address through the company's mail server (`422 to: required`, `409 email_disabled`, `424 email_failed`). Accountant+; tokens need `full`; audited `invoice.bad_debt_notice` |
| PUT | `/api/companies/:cid/invoices/:id/export-evidence` | `ExportEvidence` | `Invoice`: records a goods export's evidence after issue, in any period (history kept). Evidence can change Excise on a zone release or a duty-paid export while its period is open. `409 not_export` unless it is an issued invoice of zero-rated goods with a buyer or delivery address abroad or flagged as an export; `422 kind \| exported_on \| files …`; `409 period_locked` when completing or removing it would move an excise deduction already in a filed excise period. Audited `invoice.export_evidence_updated` |
| POST | `/api/companies/:cid/invoices/:id/charge-vat` | `{treatment?: "S" \| "Z" \| "E", exemption_code?, price?: "included" \| "on_top"}` | `201 {credit_note: Invoice, invoice: Invoice}`: a sale billed without VAT that was taxable: an export without evidence past its deadline (no body: 5% on top), or a sale billed before the company was registered, supplied since the registration took effect (`price` required at 5%, `exemption_code` for `E`). A credit note takes it back and a debit note charges it, both issued today ([TAX-FILING.md](TAX-FILING.md#exports), [TAX-FILING.md](TAX-FILING.md#sales-before-a-backdated-registration)); the debit note stays a draft when it cannot be issued, with why in `refused: {error, message}`, and the sale stays to be answered until it is issued. `409 nothing_to_charge \| charge_draft` (its debit note is a draft already) `\| charge_by_hand \| approval_required \| period_locked`. API tokens: `full` |
| POST | `/api/companies/:cid/invoices/:id/late-supply` | `{updated_at?}` | `Invoice` (draft): billed after the VAT return of its date of supply was filed, it states that date (`supply_dropped`) and counts in the return of its own date ([TAX-FILING.md](TAX-FILING.md#when-input-tax-is-recovered)); `409 other_filer` when the two returns belong to different taxable persons, `422 supply_date: invalid` for any other ineligible draft |
| POST | `/api/companies/:cid/invoices/:id/reissue` | `{reason_code?, reason?}` | `{credit_note: Invoice, draft: Invoice}`: credit and re-issue an issued invoice: a credit note for all of it (default reason `DL8.61.1.A`; `DL8.61.1.C` when it bills goods of a delivery note, where `A` and `D` are `422 reason_code: invalid`), issued at once and settling what is still owed, and a draft copy dated today (`replaces`) with the same date of supply through every reissue, including a late sale. The copy has `supply_dropped` and no summary flag when that day belongs to an earlier VAT return (without a filing calendar, an earlier month), an approved return or closed books. The original links to the copy (`reissued_as`) before the credit note is issued. `409 linked_invoice` for an asset disposal; `409 mixed_goods` when it bills goods of a delivery note and goods it took out of stock itself; `422 reason_code: invalid` for a reason that leaves the latter with the customer. `409 conflict` once re-issued or for a credit note. `409 invoice_changed` when the invoice kept changing meanwhile (nothing is issued then); `409 approval_required` when this member's credit notes wait for approval ([PURCHASING.md](PURCHASING.md#approvals)). Accountant+; tokens need `full` |

`InvoiceInput` is the editable subset: `kind, customer_id, issue_date, due_date?, supply_date?, stock_release_date?,
currency, exchange_rate?, transaction_flags, purchase_order?, buyer_reference?, period_start?,
period_end?, payment_means, credit_note?, debit_note?, lines, notes?, terms?, principal_id?, margin_confirmed?,
emirate?, delivery?, beneficiary?, rc_declared_on?, customs_declaration?, incoterms?, tax_free_tag?, adjustments?,
attachments?, embed_pdf?, issue_date_reason?`.

- `adjustments`: up to 20 discounts and charges on the whole document ([E-INVOICING.md](E-INVOICING.md#discounts-and-charges-on-the-whole-document)):
  `{ charge, amount? | percent?, reason?, reason_code?, tax_category, exemption_code?, on_behalf? }`; `422
  adjustments.N.amount: required` (neither or both of amount and percent), `adjustments.N.reason: required` (no
  reason or code), `adjustments.N.reason_code: invalid` (not UNCL 5189 / 7161), `adjustments.N.tax_category: invalid`
  (`N`; on issue `AE` without reverse-charge lines, or a taxed one on an e-invoice whose lines are all exempt or out of
  scope) or `requires_vat_registration` (a taxed one, seller not registered on the date of supply; `lines.N.tax_category` likewise), `adjustments.N.exemption_code: required`,
  `adjustments.N.amount: out_of_range` (a discount taking its category below zero), `adjustments: invalid` (a
  margin-scheme invoice, an advance or a document deducting one). `on_behalf` (charges): collected for someone else,
  booked to 2050. A percentage is of its category's lines before the retention left off them (`before_retention`,
  read-only). Quotes and sales orders drop them.
- `attachments`: up to 5 file ids of Files embedded in the e-invoice (IBG-24), `embed_pdf` its own PDF too (both
  count, `422 attachments: too_long`); checked and frozen on issue (`embedded`): `422 attachments.N: invalid |
  file_type`, `attachments: too_large` (over 5 MB). `GET …/xml` then embeds them (`409 attachment_missing` when a
  frozen version is gone).
- `credit_note.references`: the other issued invoices a credit note also credits, `[{ invoice_id }]` (up to 50;
  number and date taken from the invoices); `422 credit_note.references.N.invoice_id: required | invalid | credit_location |
  duplicate`, `credit_note.references: invalid` with asset or advance lines. A note dated before any of the invoices
  it credits fails with `422 issue_date: before_original`. Issuing settles the original first,
  then these in order. The credit must fit the remaining taxable amounts, VAT and returned quantities across
  all references (`409 credit_exceeds_original`); an invoice's limits include what its debit notes added, a fixed
  asset line comes back by value (not by quantity), and a note out of scope between VAT group members takes back the
  original's value in whatever category it was issued. `message` ends with what is left: `S: AED 9.73 · VAT: AED 0.48`. The
  note that takes back the last units takes the net left when only roundings are between them (an `adjustments` entry set on
  issue). The note that credits the rest of the taxable amount takes the VAT
  left, up to 0.02 from 5% of its net (`credited_vat`, set on issue: [E-INVOICING.md](E-INVOICING.md#one-credit-note-for-several-invoices)). All references and applications must have the same principal. A write-off blocks a credit until reversed or recovered.
- `issue_date_reason`: why an e-invoice is dated another day than it is issued (up to 500). From the company's
  mandatory e-invoicing go-live an e-invoice dated another day without it is `422 issue_date: must_be_today`
  ([E-INVOICING.md](E-INVOICING.md#issue-date)).

Set on issue and returned with the invoice: `advances` (`[{ invoice_id, number, issue_date }]`, the advance tax
invoices a final invoice references), `prepaid` (what was paid when it was issued: the e-invoice's `PrepaidAmount`),
`embedded` (`[{ file_id, version_id, filename, mime, size, sha256 }]`) and, on a sale a customer raised for us,
`raised_by_buyer: { number, inbound_id }` (submitting it: `409 self_billed_by_buyer`; its XML is the one received).
`totals` adds `allowance_total`, `charge_total`, `adjustments: [{ amount, base }]`, `on_behalf`, `on_behalf_aed`,
`retention_held` (withheld upfront and not released by today: outside `due`) and `vat_rounding` (what a credit note's VAT
differs by from 5% of its net, when the notes of an invoice credited in parts add up to its VAT, and a progress
certificate's, when those of a contract add up to the contract's; in `tax_total`). `billed_deliveries`
(`[{ order_line, note, line, quantity }]`) are the delivered units an invoice of a sales order bills;
the invoice list's summaries `raised_by_buyer`. A summary's `due_date` is the day what the invoice still asks for fell due:
its own, or that of the oldest unsettled release once only released retention is open.

Issuing a domestic reverse-charge (`AE`) line needs the buyer's declarations covering its goods before the date of
supply (metal scrap: `rc_declared_on`) and its TRN verified by then: `422 lines.N.tax_category: rc_conditions_unmet`,
`customer.trn_verified_on: required`, unless the company's tax setting `rc_declarations` is `warn`. A supply by or to a
party in a designated zone sets transaction flag 1 on issue. Changing an existing customer TRN clears registration
verification, the linked evidence reference and declarations, and updates a TIN derived from the old TRN.

Issuing also refuses a summary, deemed-supply or margin-scheme document that is wholly exempt or out of scope
(`422 transaction_flags: not_for_out_of_scope`, ibr-157-ae), a buyer on a predefined endpoint identified only by a
legal registration (`422 customer.tin` or `customer.foreign_tax_id: required`, ibr-135-ae) and a UAE buyer's legal
registration without its type (`422 customer.legal_id_type: required`). A *deemed supply* (flag 2) has no due date
or terms and payment means `1`, goes to `0235:9900000097` and books only its VAT (`deemed: true`)
([E-INVOICING.md](E-INVOICING.md#deemed-supplies)).

**PINT AE special scenarios** ([E-INVOICING.md](E-INVOICING.md#profit-margin-scheme)):

- *Profit margin scheme*: `transaction_flags` with flag 3 (`00100000`) puts every line in `N`
  (`422 lines.N.tax_category: invalid` for `N` without the flag). The document shows no VAT
  (`tax_total` 0); `totals.margin_vat` is the VAT on the margins that the ledger and the VAT return book.
  Issuing needs every line's `purchase_price` (`422 lines.N.purchase_price: required`) and
  `margin_confirmed: true` (`422 margin_confirmed: required`).
- *Disclosed agent billing*: `principal_id` (flag 6 follows it; the flag without it is `422 principal_id:
  required`). Issuing needs the principal's TRN (`422 principal.trn: required`), not ours (`422
  principal_id: invalid`). The XML carries it as Principal ID (BTAE-14); the books and the VAT return
  leave the sale out (it is the principal's).
- *Self-billing*: `kind: "self_billed"`, `customer_id` the supplier. Issuing needs the supplier's
  `self_billing_agreed` on or before the issue date (`422 customer.self_billing_agreed: required` /
  `out_of_range`), the supplier's TRN, TIN and legal ID, our TRN, a taxable line (`422 lines: not_taxable`),
  for a credit transfer the IBAN of the supplier's profile matched by TRN (frozen on issue as `supplier_bank`;
  `422 payment_means: no_supplier_iban` without one), no reverse charge
  line and only flags 4 and 5 (`not_for_self_billing`). On issue it books an expense (the XML attached) and
  sets `expense_id`; payments, debit notes, sending and payment links are for sales (`404`).
- *Self-billed credit notes*: `POST …/invoices/:id/credit-note` on an issued self-billed invoice drafts one:
  `kind: "self_billed"` with `credit_note` (its reasons and rules as for credit notes) naming the invoice. A
  self-billed draft never changes between invoice and credit note (`422 kind: invalid`). Issuing needs what a
  self-billed invoice needs (the agreement dated on or before it, Executive Regulation Art. 60(4)); a credit
  transfer is paid back to our account (`422 payment_means: requires_iban` without our IBAN). Its
  `original_invoice_id` must be an issued self-billed invoice of the same supplier (`422
  credit_note.original_invoice_id: invalid`) at the same exchange rate (`409 exchange_rate_mismatch`). It is
  numbered `SBCN-00001`, `261` in a PINT AE Self-Billing `CreditNote`, and books a supplier credit note
  expense (`credit_note: true`, `original_document` the invoice number). It reduces the linked bill up to
  the amount still owed. If a payment batch holds the bill, that batch can apply the credit.
  Any balance remains open until applied to another bill or refunded. Only a recorded refund moves cash.

### Totals algorithm (the client mirrors it for live previews; the server is authoritative)

Rounding is half away from zero to 2 decimals (`round2`).

1. `gross = round2(quantity × unit_price)`, `discount = round2(gross × discount_percent / 100)`, `net = gross − discount`.
2. `line tax = round2(net × rate / 100)` where rate is 5 for `S`, otherwise 0 (reverse charge `AE` shows 0 VAT; the buyer accounts for it; `N` shows 0 VAT, and `margin_vat = round2(max(net − round2(quantity × purchase_price), 0) × 5 / 105)` per line).
3. Adjustments: `amount = round2(amount)`, or `round2(base × percent / 100)` where `base` is the category's `Σ net`.
4. Breakdown: group lines by (category, rate); `taxable = Σ net + Σ charges − Σ allowances` of the category (a category
   only an adjustment uses is one too); `tax = round2(taxable × rate / 100)`.
5. `line_total = Σ net`, `tax_exclusive = line_total − allowance_total + charge_total`, `tax_total = Σ breakdown.tax`,
   `tax_inclusive = tax_exclusive + tax_total`.
6. `paid = Σ payments`, `due = max(tax_inclusive − paid, 0)`.
7. AED values: `x_aed = round2(x × exchange_rate)` (rate 1 for AED).

### AI outreach (session only; no API token reaches these)

Under `/api/companies/:cid/outreach` ([OUTREACH.md](OUTREACH.md)).

```ts
type Agent = { available: boolean /* AGENT_KEY set */; enabled: boolean; enabled_by: string | null; enabled_at: string | null;
               ai_enabled: boolean; mailbox: boolean; consent_version: number };
type CampaignIn = {
  name: string; goal: "collect_overdue" | "book_meeting" | "renew_contract" | "qualify_lead" | "re_engage" | "custom";
  goal_text: string | null; // required for "custom"
  steps: { channel: "email" | "call"; delay_days: number /* 0–90 */ }[]; // 1–10
  language: "auto" | "en" | "ar"; tone: string; signature: string | null;
  max_touches: number /* 1–20 */; send_from: number; send_until: number /* UAE hours, from < until ≤ 24 */;
  end_date: string | null; mode: "approve" | "auto"; overdue_days: number | null; // filter applied on start
};
type Campaign = CampaignIn & { id: string; status: "draft" | "active" | "paused" | "ended"; created_at: string;
  results: { targets: number; states: Record<string, number>; outcomes: Record<string, number>; converted: number; conversion: number /* % */ };
  targets?: Target[] }; // targets on GET of one campaign
type Target = { id: string; customer_id: string; deal_id: string | null; customer_name: string | null;
  state: "pending" | "contacted" | "replied" | "outcome" | "done"; outcome: string | null; step: number; touches: number;
  next_at: string | null; last_error: string | null; promised_date: string | null; summary: string | null };
type Message = { id: string; target_id: string; direction: "out" | "in"; channel: "email" | "call";
  status: "draft" | "approved" | "sending" | "sent" | "skipped" | "failed" | "placed" | "completed" | "received" | "bounce" | "auto_reply";
  step: number | null; created_at: string; to: string | null; from: string | null; subject: string | null; body: string;
  outcome: string | null; detail: { summary?: string; date?: string | null; amount?: string | null } | null;
  call_id: string | null; error: string | null };
type Contact = { do_not_contact: boolean; dncr: boolean; call_consent: boolean; email_opt_out: boolean; call_rejected: boolean };
```

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| GET | `/outreach/agent` | – | `Agent` |
| PUT | `/outreach/agent` | `{enabled, consent}` | `Agent`. Owner/admin. On: `409 agent_unavailable` (no `AGENT_KEY`), `409 ai_disabled`, `consent: true` required. Off: deletes the grant and rotates the company key |
| GET | `/outreach/mailbox` | – | `{configured, host, port, username, folder, has_password}`. Owner/admin |
| PUT | `/outreach/mailbox` | `{host, port, username, password?, folder?}` | Same. Owner/admin. Port 993; `422 host: private_address \| unresolved \| residency_blocked`; an empty password keeps the stored one for the same host and login |
| DELETE | `/outreach/mailbox` | – | `204`. Owner/admin |
| POST | `/outreach/mailbox/test` | – | `{ok, messages}`; `502 imap_failed` (the reason in the message). Owner/admin, 10 per 10 minutes |
| GET | `/outreach/campaigns` | – | `Campaign[]` |
| POST | `/outreach/campaigns` | `CampaignIn` | `201 Campaign` (draft). Owner/admin |
| GET | `/outreach/campaigns/:id` | – | `Campaign` with `targets` |
| PUT | `/outreach/campaigns/:id` | `CampaignIn` | `Campaign`. Owner/admin; `409 campaign_ended`. `PUT` takes `updated_at` ([concurrent edits](#concurrent-edits)) |
| DELETE | `/outreach/campaigns/:id` | – | `204`. Owner/admin; `409 campaign_active` |
| POST | `/outreach/campaigns/:id/targets` | `{customer_ids?, deal_ids?}` (up to 1000) | `{added, targets}`. Owner/admin; a customer is in a campaign once |
| POST | `/outreach/campaigns/:id/status` | `{status: "active" \| "paused" \| "ended"}` | `Campaign`. Owner/admin; starting needs the assistant (`409 agent_disabled`) and adds the `overdue_days` filter's customers |
| GET | `/outreach/targets/:id` | – | `Target` fields with `campaign_id`, `contact: Contact`, `messages: Message[]` (oldest first) |
| GET | `/outreach/approvals` | – | Drafts waiting, `Message & {customer_name, campaign_id, campaign_name}` (up to 200) |
| POST | `/outreach/messages/:id/approve` | `{subject?, body?}` (emails) | `{ok, target, status}`: `sent`, or `approved` until the sending or calling hours open. Accountant+; `409 already_decided \| campaign_inactive \| agent_disabled \| busy \| draft_outdated` (an earlier step's draft, or the address or open invoices changed since drafting: a new draft follows) |
| POST | `/outreach/messages/:id/skip` | – | `{ok, target}`; the customer moves to the next step. Accountant+ |
| GET | `/outreach/contacts/:customer` | – | `Contact` |
| PUT | `/outreach/contacts/:customer` | `Partial<Contact>` | `Contact` (as stored). Owner/admin; only the flags sent change |
| POST | `/outreach/run` | – | `{replies, calls, steps}`: reads the mailbox now and runs due steps (none while the assistant or AI is off, or in a restored company until its automatic work is resumed). Owner/admin; `409 busy` |

A VAT-group claim inconsistent with the seller's group TRN blocks issue (`422 customer_id: group_trn_mismatch`).
Correction checks the buyer's reverse-charge eligibility and refuses changes to intra-group treatment
(`409 group_treatment_changed`). Refresh checks the stored service identity (provider, URL and account)
when present and rejects a conflicting bridge reference or UUID (`424 asp_error`) without updating status.

## E-invoicing settings

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| GET | `/api/companies/:cid/einvoicing` | – | `{provider, endpoint_url?, account?, has_api_key, auto_submit, fetch_inbound, environment}` |
| PUT | `/api/companies/:cid/einvoicing` | `{provider, endpoint_url?, account?, api_key?, auto_submit?, fetch_inbound?}` | same as GET. `422 endpoint_url: invalid_url` unless a public `https` address without a user name, password, query or fragment |
| GET | `/api/companies/:cid/einvoicing/profile` | – | `{profile: EinvoicingProfile, scope: {phase: "large" \| "standard" \| "government" \| "b2c_only" \| "non_taxable_individual", revenue?: {amount_aed, from?, to, source: "books" \| "books_12_months" \| "entered"}, asp_by?, mandatory_from?, live_from?}, threshold_aed, pint_versions: {current: "1.0.5", legacy: "1.0.4"}}`; the books' `revenue` only for members with the accounting area |
| PUT | `/api/companies/:cid/einvoicing/profile` | `EinvoicingProfile` (without `changes`) | same as GET. Owner/admin; API tokens need `full`; audited `einvoicing.profile_updated`. A retail-only choice conflicting with business sales, or issuing a business sale under it, returns `409 business_transaction`. `422 phase: invalid`, `pint_rules: invalid`, `revenue_year_end: required` (with `revenue_aed`), `voluntary_from: out_of_range` (before 1 Jul 2026), `voluntary_from: required` (with `pilot`) |
| GET | `/api/companies/:cid/einvoicing/readiness` | – | `{checklist: [{item, done}], company: string[], customers: [{id, name, missing}], items: [{id, name, missing}]}` (customers and items with sales access; an item's `missing`: `hs_code`, `unit`, and under the legacy PINT AE release `service_code` for S and B) |
| PUT | `/api/companies/:cid/einvoicing/changes/:id` | `{fta_confirmed_on?, asp_notified_on?, evidence?}` | the change `{id, changed_on, fields, fta_confirmed_on, asp_notified_on, evidence, fta_due, asp_due, open, exposure_aed}` (`exposure_aed`: CD 173/2026 item 4 for the days late from the mandatory date, none for a `b2c_only` company). Owner/admin; API tokens need `full`; audited `einvoicing.data_change_updated`. `422 …: out_of_range` for a date in the future, an FTA confirmation before the change, or the provider told before the FTA confirmed (the dates given checked against those already recorded) |
| POST | `/api/companies/:cid/einvoicing/test` | – | `{ok: true}`; `424 asp_error` (owner/admin; API tokens need `full`) |
| GET | `/api/companies/:cid/einvoicing/registration` | – | `{provider, registration: null \| {found: false} \| {found: true, id, status, enabled, name_en, vat_trn, capabilities: string[], smp_sync_at, registry_sync_at, differs: ("legal_name" \| "trn")[]}}`: the company's legal entity at A-Cube, read from A-Cube ([E-INVOICING.md](E-INVOICING.md#a-cube-acube)); `null` for other providers. Owner/admin; `424 asp_error` |
| POST | `/api/companies/:cid/einvoicing/registration/sync` | – | same as GET, after A-Cube published the capabilities on Peppol again (`POST /legal-entities/{uuid}/sync`). Owner/admin; API tokens need `full`; audited `einvoicing.capabilities_published`; `409 not_supported` (not A-Cube), `424 asp_error` |
| GET | `/api/companies/:cid/einvoicing/webhook` | – | `{available, on, has_secret, url, token_header}`: the provider's status webhooks applied at once ([E-INVOICING.md](E-INVOICING.md), "Status webhooks"). `available`: the server has `PLUGIN_KEY`; `url` (owners and admins, while `on`): the address to give Flick or A-Cube; `token_header`: where A-Cube's token goes |
| PUT | `/api/companies/:cid/einvoicing/webhook` | `{on, secret?}` | same as GET. Owner only, browser session only (`403` for admins and API tokens). `on: true` grants the server the company key for this purpose (audited `einvoice.webhook_granted`); `secret`: Flick's signing secret or A-Cube's token, write-only (`einvoice.webhook_secret_updated`); `on: false` deletes the grant and rotates the company key (`einvoice.webhook_revoked`). Saving another provider, URL or account in `…/einvoicing` revokes it too, and so does the granting owner leaving, stepping down (`PUT …/members/:uid/role`) or being made to change their password (`einvoice.webhook_revoked`, `reason: owner_left \| password_change`). Turning it on indexes the documents already at the provider (`indexed` in the audit). `409 webhooks_unsupported` (provider not Flick or A-Cube), `409 background_unavailable` (no `PLUGIN_KEY`), `422 secret: invalid` (16–256 printable characters) |
| POST | `/api/einvoice-hooks/flick/:company/:secret` | Flick's webhook body | Public, for Flick. `401` without a valid `X-Flick-Signature` (`sha256=<hex HMAC-SHA256 of the raw body>`), `404` for an unknown or revoked address, `202` taken (the document it names is checked at once), `200` an event `id` already taken. 64 KiB at most, 120 a minute per company, counted once the address matched |
| POST | `/api/einvoice-hooks/acube/:company/:secret` | A-Cube's webhook body | Public, for A-Cube: as Flick's, with the token in `X-Auth-Token` instead of a signature; dedupe by `eventId` |

`provider` is `"none"`, `"sandbox"` (built-in simulator that accepts valid documents), `"http"`
(generic connector, see `docs/E-INVOICING.md`), or a native adapter: `"acube"` (A-Cube) or `"flick"` (Flick
Network), whose account details go in `endpoint_url`/`account`/`api_key` as `docs/E-INVOICING.md` "Connecting an
ASP" describes. `api_key` is write-only; omit it to keep the stored key, which is
kept only while `endpoint_url` stays the same (a new URL needs the key again, so it is never sent to another host).
`auto_submit` hands every e-invoice to the provider as it is issued (never a consumer's simplified tax invoice or an
excluded transaction); `fetch_inbound` brings in the e-invoices the provider receives for the company with every
automation run (not for `none` or `sandbox`; INBOUND.md "From the provider"; a new provider, URL or account reads its
feed from the start);
`environment` is where documents go: `live`, `test` (A-Cube's or Flick's sandbox host) or `sandbox` (the
simulator). Only `live` makes a document sent and the onboarding step done ([E-INVOICING.md](E-INVOICING.md#transmission)).

## Exchange rates

Daily rates for amounts in other currencies ([FX-RATES.md](FX-RATES.md)). Rates are public data: every
member (viewer and up) reads them whatever their area restrictions, API tokens included. Choosing the provider
is the settings area, owners and admins, browser sessions only.

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| GET | `/api/companies/:cid/fx?currency=USD&date=YYYY-MM-DD&purpose=vat` | – | `Quote`. `date` defaults to today (a later date takes today's); `purpose`: `vat` (default, the Central Bank of the UAE's rate, the one VAT law requires) or `books` (the company's provider) |
| GET | `/api/companies/:cid/fx-settings` | – | `{provider, own, has_api_key, ready, default, vat_provider: "cbuae", providers: [{id, name, short, keyed, vat, server_key, allowed}]}` |
| PUT | `/api/companies/:cid/fx-settings` | `{provider, api_key?}` | same as GET. `api_key` is write-only, kept when left out for the same provider; a new key is tried first. `422 provider: invalid \| residency_blocked`, `api_key: required \| invalid`, `fx_key_rejected` |
| POST | `/api/companies/:cid/fx-settings/test` | – | `Quote` for USD today, asked of the provider past the cache |

```ts
type Quote = {
  provider: string;   // cbuae, ecb, openexchangerates, exchangerate_api, fixer, currencylayer
  name: string;       // "Central Bank of the UAE"
  short: string;      // "CBUAE", for "CBUAE, 11 Dec 2026"
  currency: string;
  rate: string;       // AED for one unit, as published (CBUAE) or crossed and rounded to 6 decimals
  rate_date: string;  // the publication used: the asked day or the latest one before it (weekend, holiday, before 18:00)
  date: string;       // the day asked for
  vat: boolean;       // the Central Bank's rate
};
```

Errors: `422 fx_currency_unsupported`, `404 fx_not_published` (nothing in the week up to the date), `502
fx_unavailable` (the provider did not answer for the day: type the rate it published; a VAT rate is never taken from
an earlier day instead), `409 fx_key_missing`, `422 fx_key_rejected`, `422 fx_provider_refused` (the provider's
reason in `message`), `429 rate_limited` (120 provider calls an hour per company), `403 residency_blocked`.
Invoices and expenses carry `fx_source: {provider, date}` when their rate is exactly a Central Bank
publication of the week up to their date of supply (set by the server on save); projects in another
currency carry `fx` (the `Quote` their figures used). The assistant and MCP tool `get_exchange_rate` takes
`{currency, date?, purpose?}` and answers a `Quote`.

## First-setup checklist

The "Set up services" step of the onboarding wizard and the bell's "Finish setting up" suggestion
(docs/OPERATIONS.md "First setup"). Owners and admins only (`403` otherwise); API tokens never reach it.

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| GET | `/api/companies/:cid/setup` | – | `{steps: {email, einvoicing, corrections, ai, payments, phone, messengers, bank, fx, migrate, crm, team: "done" \| "skipped" \| "todo"}, dismissed}` |
| PUT | `/api/companies/:cid/setup` | `{step, state: "done" \| "skipped" \| "todo"}` and/or `{dismissed: bool}` | same as GET. `422 step: required \| invalid`, `state: required \| invalid`; `todo` clears a mark |

A step is `done` while its service is configured, whatever was marked: an SMTP server, an e-invoicing
provider other than `none`, AI switched on, a Stripe key or an enabled plugin granted `payments.provider`,
the company's own Twilio account, messengers on or the company's own bot, a bank account, an exchange-rate
provider chosen in Settings (`fx`), corrections by adjusting entries only on (`corrections`), records moved
from Zoho Books, QuickBooks, Xero or Tally, a customer (not in the trash), an invitation or a second
member. Otherwise it is what an owner or admin marked (`done` also covers services that need nothing set,
such as calls on the server's Twilio account).

## Company email server (SMTP)

Owners and admins only (403 otherwise); API tokens are refused. Rules: `docs/SECURITY-MODEL.md`.

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| GET | `/api/companies/:cid/smtp` | – | `SmtpOut` |
| PUT | `/api/companies/:cid/smtp` | `SmtpIn` | `SmtpOut`; 422 field errors |
| DELETE | `/api/companies/:cid/smtp` | – | 204: company mail goes through the instance server again |
| POST | `/api/companies/:cid/smtp/test` | – | `{ok: true, to}` (the caller's email); 409 `smtp_not_configured`; 502 `smtp_connect_failed` \| `smtp_tls_failed` \| `smtp_auth_failed` \| `smtp_rejected`; 429 after 5 per 10 minutes |

```ts
type SmtpIn = {
  host: string;                 // name or IP; must resolve to a public address
  port: 25 | 465 | 587 | 2525;
  security: "starttls" | "tls"; // STARTTLS required, or implicit TLS; no plaintext option
  username?: string;            // both empty: no sign-in
  password?: string;            // write-only; empty or absent keeps the stored one
  from_email: string;
  from_name?: string;           // empty: the company name on documents
  reply_to?: string;            // empty: the company email
};
type SmtpOut = { configured: false } | ({ configured: true; has_password: boolean } & Omit<SmtpIn, "password">);
```

Field errors: `host` `invalid` \| `private_address` \| `unresolved`, `port` `invalid`, `security` `invalid`,
`from_email`/`reply_to` `invalid_email`, `password` `required` (a username without a stored password).
When configured, documents to customers, payment reminders, purchase orders, review requests and team
notifications go through it, and `email_enabled` on sales cards and settings is true even without
`SMTP_URL`.

## Team and keys

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| GET | `/api/companies/:cid/members` | – | `{members: [Member], invitations: [Invitation]}` |
| POST | `/api/companies/:cid/invitations` | `{email, role, valid_until?, auditor?}` | `201 {invitation, token}`. `valid_until`: the membership's last day (UAE time, `YYYY-MM-DD`, today to five years ahead; `422 valid_until: invalid_date \| out_of_range`); the membership then ends as a revocation does. `auditor: true`: an accountant who only reads (`role` must be `accountant`, `422 role: invalid`; `valid_until` required) |
| DELETE | `/api/companies/:cid/invitations/:id` | – | `204` |
| POST | `/api/invitations/preview` | `{token}` | `{company_name, email, role, invited_by, expires_at, valid_until, auditor}` (no auth) |
| POST | `/api/invitations/accept` | `{token}` | `{company_id}` (signed; the user's email must match) |
| PUT | `/api/companies/:cid/members/:uid/role` | `{role, password}` | `{user_id, role}` (owner only, browser session; `403` for an admin, a token, or a self-promotion; `409 last_owner` when the only owner steps down). Keeps the member's area restrictions that still lower the new role (none for an owner). Does not rotate the key. Audited `member.role_changed` and emailed to the owners |
| PUT | `/api/companies/:cid/members/:uid/until` | `{valid_until}` | `{user_id, valid_until}`: moves the membership's last day (as in the invitation), or lifts it with `null` (not an auditor's: `422 valid_until: required`). Owner or admin, for members they manage (`403` otherwise, for an owner and for yourself); `404` once the membership has ended. Audited `member.until_changed` and emailed to the owners and admins |
| DELETE | `/api/companies/:cid/members/:uid` | – | `204` (revokes access **and rotates the company key**) |
| POST | `/api/companies/:cid/members/:uid/regrant` | – | `204` |
| POST | `/api/companies/:cid/members/:uid/require-password-change` | – | `204`: the member must change their password at the next sign-in (FTA checklist 2.14): their sessions end now, and until they change it their sessions get `403 password_change_required` except for `/api/me`, sign-out and the password change. The password and sessions are the account's, so this reaches all their companies; their API tokens, connectors, messenger links and plugin grants lose **this** company for good (as on revocation), and keep their other companies (docs/SECURITY-MODEL.md "Passwords"). Owner or admin, for members they manage (`403` otherwise, `400` for yourself); audited as `member.password_change_required` `{user_id, role}` |
| GET | `/api/companies/:cid/members/:uid/access` | – | `MemberAccess` (owner or admin) |
| PUT | `/api/companies/:cid/members/:uid/access` | `{access: {area: "none" \| "view" \| "totals" \| "full" \| "default"}}` | `MemberAccess`; replaces every restriction and the payroll totals grant (areas left out keep the role's access); `422` with `access.<area>` for an unknown area or level (`totals` only for an accountant's or a viewer's payroll); `403` when the member cannot be restricted by you. Audited as `member.access_changed` `{user_id, role, access}` |
| POST | `/api/companies/:cid/rotate-key` | – | `{key_version}` |
| POST | `/api/companies/:cid/recovery-key` | `{password}` | `{recovery_key}` (old one stops working) |
| GET | `/api/companies/:cid/audit?from&to&user_id&action&record&before&limit` | – | `[{id, at, actor, action, ip, details}]` newest first: `limit` entries (default 100, at most 500) older than `before` (the last `id` of the page before: keyset paging, each entry once). `from`/`to`: days in UAE time, both included; `action`: an action, or every action of a kind when it ends with a dot (`invoice.`); `record`: entries naming that id. Owners, admins and auditors. `422 from \| to: invalid_date`, `to: out_of_range`, `user_id \| record \| before \| action: invalid`, `limit: out_of_range` |
| GET | `/api/companies/:cid/audit/export?from&to&user_id&action&record&format=csv\|json` | – | The entries the filters select, oldest first, as a file sealed like the return files (`audit-log-<from>-<to>.csv`: `id, at, actor, action, ip, details` then the seal row; `.json`: `{list: "audit_log", company, trn, from, to, generator, generated_at, rows, signature}`); `POST /filings/check-file` verifies it. At most 100,000 entries (`409 too_many`). Owners, admins and auditors; audited `audit.exported` |
| GET | `/api/companies/:cid/audit/amendments?from&to&user_id&kind&record&before&limit[&format=csv\|json]` | – | The amendments of the period across records (`revisions`), newest first: `[{id, at, kind, record_id, user_id, user, via, changes: [{field, old, new}]}]`, paged by `before` (an amendment `id`); only the kinds of record the member's access reaches. With `format`, a sealed file of every amendment selected, one row per changed field (`at, kind, record_id, user, via, field, old, new`), audited `audit.amendments_exported`. Owners, admins and auditors; `422 kind: invalid` |
| GET | `/api/companies/:cid/integrity[?audit=<seq>:<hash>&postings=<seq>:<hash>]` | – | `Integrity`: both chains and posted records checked in one repeatable-read snapshot; the heads given (from a sealed return file, the FAF summary or a backup manifest) looked up. Owners, admins and auditors; `422 audit \| postings: invalid`; `429 rate_limited` after 30 checks of the company in an hour (each decrypts every posted record); audited `integrity.checked {ok}` |

```ts
type Member = { user_id: string; name: string; email: string; role: Role; joined_at: string; has_key: boolean;
                access: Partial<Record<Area, 'view' | 'none' | 'totals'>> | null; // restrictions and grant; {} for none
                password_change_required: boolean;                                // asked for a new password, not changed yet
                valid_until: string | null;                                       // the membership ends then (RFC 3339)
                auditor: boolean };                                               // an accountant who only reads
type MemberAccess = { user_id: string; role: Role; editable: boolean;
                      defaults: Record<Area, Level>;                    // what the role reaches
                      access: Partial<Record<Area, 'view' | 'none' | 'totals'>> }; // stored restrictions and grant
type Invitation = { id: string; email: string; role: Role; invited_by: string; expires_at: string;
                    valid_until: string | null; auditor: boolean };
type ChainHead = { seq: number; hash: string };                                        // hex SHA-256
type Integrity = {
  ok: boolean; checked_at: string;
  audit: { entries: number; head: ChainHead | null; break: { seq: number; reason: "missing" | "edited" | "relinked" } | null };
  postings: { entries: number; head: ChainHead | null; break: { seq: number; reason: "missing" | "edited" | "relinked" } | null;
              records: number; changed_count: number;                                   // records unlike their last entry
              changed: { seq: number; kind: "invoices" | "journals" | "expenses" | "filings"; record: string;
                         reason: "missing" | "changed" | "unreadable" }[] };            // the first 20, in chain order
  anchors: { audit?: { seq: number; matches: boolean }; postings?: { seq: number; matches: boolean } };
};
```

A membership with `valid_until` ends at the first request after it (`403 membership_expired`) or at the hourly
housekeeping: the membership, its tokens' grants to the company and its employee link go, audited `member.expired`,
and the company key rotates at the next owner's or admin's `POST /automation/run` (`{rotated: true}`). An auditor's
writes answer `403 auditor_read_only` before any handler (the read-only POSTs such as `/filings/check-file` pass),
and each of their reads is audited `auditor.read {path}`. `GET /api/companies/:cid` says `auditor: true` for them
(docs/SECURITY-MODEL.md "Roles").

The invite link is `{origin}/invite#{token}`. The token sits in the URL fragment so it never
reaches server logs or `Referer` headers. Invitations expire after 7 days and are invalidated by
key rotation.

## Dashboard and reports

`GET /api/companies/:cid/dashboard` → (all amounts in AED)

```ts
{ receivable: string; credits: string; overdue: string; overdue_count: number; draft_count: number;
  payable: { total: string; credits: string; overdue: string; overdue_count: number; due_soon: string }; // open bills
  source: "books" | "documents"; payroll_hidden: boolean;
  revenue_month: string; expenses_month: string; profit_month: string | null; vat_month: string;
  revenue_year: string; profit_year: string | null;                // the financial year to date
  previous: { revenue: string; expenses: string };                 // the same days of last month
  monthly: { month: "2026-01"; revenue: string; vat: string; expenses: string; profit: string | null }[]; // last 12 months, oldest first
  aging: { current: string; days_1_30: string; days_31_60: string; days_61_plus: string }; // outstanding by days past due
  top_customers: { id: string; name: string; revenue: string }[];  // up to 4, by revenue this financial year
  recent: InvoiceSummary[];                                        // 5 newest invoices and credit notes
  recent_expenses: { id: string; date: string; supplier_name: string; category: string; total: string }[]; // 5 newest
  low_stock: number }             // items at or below a reorder point (ITEMS.md "Reorder points")
```

Every figure is a report's as of today. `receivable`, `overdue` and `aging` are the open items of aged receivables
(STATEMENTS.md); that report's total is `receivable` less `credits`, what customers are owed. `payable` is the same of
aged payables; `due_soon` falls due within 7 days. With the accounting area (`source: "books"`), revenue, expenses (cost
of sales and operating expenses) and profit before tax are the profit and loss's, on the company's basis; with
`payroll_hidden` they leave out the salaries and advances this member may not see. `vat` is the VAT summary's sales VAT,
by date of supply. Without the accounting area (`"documents"`) they are the member's sales and purchases net of VAT by date of supply or
service period: no deposits before the final invoice, supplier advances, capitalised purchases or lease settlements, and
no profit. A deemed supply contributes only VAT.

`GET /api/companies/:cid/reports/cash-purchases?from=YYYY-MM-DD&to=YYYY-MM-DD&format=json|csv|xlsx|pdf` (Tax and
Purchases areas) → the purchases dated (date of supply) in the range and how each was paid (TAX-FILING.md "Cash
payments"; at most five years, `422 to: out_of_range`, `format: invalid`):

```ts
{ from: string; to: string; limit: "100000";
  rows: { id: string; date: string; supplier_name: string; supplier_trn: string | null; document_number: string | null;
          currency: string; value_aed: string; vat_aed: string; recovered_vat_aed: string;
          cash_aed: string;                 // the value paid, or to be paid, in cash
          paid: string;                     // the evidence as text (the files' column)
          how: { payments: { date, method, amount, reference?, account?, cash_funded }[]; open: string; intended: string | null }
             | { method: string; in_cash: boolean; paid_at: string | null; account: string | null };
          status: "" | "cash" | "part_cash" | "over_limit" }[];
  totals: { value_aed: string; cash_aed: string; blocked_vat_aed: string };
  year: { from: string; to: string; cash_aed: string; limit: "1000000"; over: boolean } } // 12 months ending on `to`
```

`GET /api/companies/:cid/reports/vat?from=YYYY-MM-DD&to=YYYY-MM-DD` → output VAT helper for VAT 201 (`422 to:
out_of_range` when `to` is before `from`)

```ts
{ from: string; to: string; emirate: Emirate;
  internal_vat: string[]; // excluded internal document numbers with VAT to review
  rows: { category: TaxCategory; rate: string | null; taxable_aed: string; tax_aed: string; documents: number }[];
  totals: { taxable_aed: string; tax_aed: string };
  boxes: { box1_standard: { taxable: string; vat: string };   // all emirates together
           box1_by_emirate: { emirate: Emirate; taxable: string; vat: string }[]; // includes qualifying e-commerce by delivery emirate for each VAT period
           box4_zero: string; box5_exempt: string; out_of_scope: string; reverse_charge: string } }
```

`GET /api/companies/:cid/reports/vat-registers/:kind?from&to&format` (tax area with a view of sales and purchases):
the VAT registers ([TAX-FILING.md](TAX-FILING.md#registers)), `kind` one of `bad_debts`, `exports`, `margin` (the
profit margin scheme's stock book through `to`, including returns and price reductions. `quantity` is blank
for a purchase not yet linked to a sale) or `tax_free`; dates default to this year. JSON `{kind, from, to,
columns: string[], rows: string[][]}`, or with `format` `csv`, `xlsx` or `pdf` a download (audited `report.exported`).
For `exports`, the date range and `supplied` column use the stated date of supply even for a late invoice.
`404` for another kind, `422 from \| to: invalid_date`.

Issued invoices minus issued credit notes, selected as the VAT return selects them (docs/TAX-FILING.md): by tax
point (`supply_date` when given, else `issue_date`; a credit note's is its `issue_date`), without documents
brought over at a migration cut-over or billed as a disclosed agent. Box 1 is by each document's `emirate` (the
company's for documents without one).

## Misc

`GET /api/health` → `{ "ok": true, "version": "x.y.z", "build": {…}, … }` (no auth; `build` below). `503` with
`"ok": false` and the same fields while the database does not answer within 2 seconds.

`GET /api/seal-key` → `{ algorithm: "ed25519", key_id, public_key }` (no auth; `public_key` base64): the public half
of the key that signs this installation's return files, audit trail exports and FAF seals, for checking them offline
with `fiscenvo verify-seal --key <public_key> <file> [<file>.seal]` (docs/TAX-FILING.md "Return files").

---

# Email, expenses, tax filings, AI

## Instance features

`GET /api/health` → `{ ok, version, build, email: boolean, residency }`. `email` is `true` when SMTP is configured;
the UI shows "Forgot password?" only then. `GET /api/me` also returns `features: { email: boolean }`.

`build` = `{ version, commit, built, official: boolean, product, binary_sha256 }`: which build runs
([RELEASES.md](RELEASES.md)). `commit` and `built` are empty strings unless the build set them; `official` is
`true` only for the release workflow's builds; `product` is the text used in the FAF `ProductVersion`, PDF
metadata and export `generator` fields (`Fiscenvo 0.1.0 (official build 1a2b3c4d5e6f)`); `binary_sha256` is
the SHA-256 of the running program (`null` if it cannot be read), to compare with the release's signed
`SHA256SUMS`.

`residency` = `{ mode: "off" | "ae", services: { anthropic, openai, xai, google, qwen, deepseek, stripe, gleif: boolean } }`:
in `ae` mode a service is `true` only when its host is in `RESIDENCY_ALLOWED_HOSTS`; the UI disables the
others. Saving a provider that is not allowed (AI, voice, Stripe, an ASP or filing endpoint) fails with
`422` and the field error `residency_blocked`; calling one fails with `403 residency_blocked`.

## Local mode (Fiscenvo on the user's computer)

Only in local mode ([OPERATIONS.md](OPERATIONS.md#local-mode)); a server answers `404`. Session only: API
tokens cannot reach them.

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| GET | `/api/local` (no auth) | – | `{ first_run }`: `true` while a local install has no account (the welcome screen); always `false` on a server |
| GET | `/api/local/access` | – | `{ access: "local" \| "network" \| "internet", public_url, url, local_url, can_change, totp, data_dir, network }` |
| PUT | `/api/local/access` | `{ access, public_url?, password }` | `200 { url }`, then the server restarts at `url` |
| GET | `/api/local/ca.crt` | – | The install's CA certificate (DER, `application/x-x509-ca-cert`): to the first account, and to everyone while network access is on (`403 forbidden` otherwise; `404` when the computer's name cannot be a network name) |

- `can_change` is `true` for the install's first account only; `PUT` answers `403 forbidden` to anyone else.
  `data_dir` (the data folder's path) is `null` for them.
- `network`: `{ url, ip_url, page, page_qr_svg, fingerprint }` for other devices on the network: the https
  address at the computer's name and by IP address, the plain http page with the CA, a QR code of that page,
  and the CA's SHA-256 fingerprint. Shown to the first account (the CA is made on first use) and to everyone
  while network access is on; `null` when the computer's name cannot be a network name.
- `PUT`: `internet` needs `public_url`, an https origin at a domain name (field errors `invalid_url`,
  `https_required`, `domain_required`); `network` fails with the field error `no_network_name` when the
  computer's name is unusable. Changing the address needs the authenticator app on the account
  (`409 totp_first`: passkeys only work at the address they were made for), then the password (field error
  `password: invalid`). Audited as `install.access_changed` with `{ access }` only.

## Password reset by email

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| POST | `/api/auth/forgot` | `{email}` | `204` always (no account enumeration; rate limited) |
| POST | `/api/auth/reset` | `{token, new_password, device_key, fingerprint}` | `200 {user}` + cookie |

The email contains `{PUBLIC_URL}/reset#{token}` (valid 1 hour, single use). Because company keys are
sealed to the old key pair, a reset **does not restore data access**: every membership becomes
`has_key: false` until an owner/admin uses *Restore access* (owners and admins are emailed). Owners can
instead use `/recover` with the recovery key. TOTP and passkeys are switched off by a reset, and the
new session is restricted until a new second factor is enrolled.

Invitations: `POST /api/companies/:cid/invitations` also returns `emailed: boolean` (`true`: the letter with the link is
queued for the invitee, which needs SMTP; it is not a receipt, and the link is still returned for copying). At most 200 a day per company
(`429 rate_limited`); a mailbox that got 10 letters that day from any companies gets none (`emailed: false`).

## Expenses (purchases, input VAT)

The purchase linked to an issued self-billed document keeps its invoice details and XML. Changing those,
deleting or reversing the purchase returns `409 self_billed_purchase`. Record payments, internal notes
and cost allocations on the purchase. Correct the document through self-billing.

```ts
type ExpenseTreatment =
  | "standard"        // 5% VAT charged by a UAE supplier on a tax invoice → box 9
  | "zero" | "exempt" | "out_of_scope"   // no input VAT
  | "reverse_charge"  // imported services or domestic reverse-charge goods: self-assessed → boxes 3 and 10
  | "import_goods"    // goods imported through customs: see `customs`
  | "margin_goods";   // goods bought without VAT to resell under the profit margin scheme → box 9 amount, no VAT
type ExpenseCategory = "cost_of_sales" | "rent" | "utilities" | "salaries" | "travel" | "entertainment" |
  "vehicles" | "professional_fees" | "software" | "marketing" | "office" | "bank_charges" | "other" |
  "employee_benefits" |  // 6320; input VAT blocked unless `employee_benefit` holds (PURCHASING.md "Employee benefits")
  "supplier_advance";    // 1450 Advances to suppliers (cash basis: 7900 when paid): out of scope, one amount, applied to later bills
type PurchaseLine = {           // a document's line (PURCHASING.md "Lines"); may be negative (a deduction)
  description: string; category: ExpenseCategory; account?: string; // an expense account of the chart
  net_amount: string; vat_amount: string; treatment: ExpenseTreatment; customs?: string;
  recoverable_percent: string; attribution?: string; project_id?: string; deductibility?: string;
  employee_benefit?: EmployeeBenefit;
};
type EmployeeBenefit = {
  exception: "none" | "labour_law" | "contract_or_policy" | "health_insurance" | "deemed_supply";
  policy_case?: "transport" | "remote_food" | "work_accommodation" | "new_hire_accommodation" | "phone_internet" | "parking";
  no_cash_alternative?: boolean; policy_file?: string; spouses?: number; children?: number;
};
type BillPayment = {            // set by the server; in the bill's currency
  id: string; date: string; amount: string;
  method: "bank_transfer" | "cheque" | "cash" | "card" | "set_off" | "credit_note" | "advance" | "applied" | "marketplace";
  reference?: string; account?: string; applied_with?: string; // the credit note, advance or bill of an application
  credited_vat?: string[][];    // server-recorded direct and residual VAT applied against the named original bill, by box 9 and 10
  paid_on?: string;             // of an advance applied: the day it was paid, recorded by the server; before the bill, that part of the bill costs what was paid
  by?: string;                  // the bank line or payment batch that recorded it (undone there)
};

type ExpenseInput = {
  date: string;                 // tax invoice date
  supply_date?: string;         // selects the default VAT exchange rate. Defaults to date.
                                // Date of supply or customs clearance, used for VAT group membership.
                                // An earlier supplier date stays when omitted on an edit for the same supplier.
                                // after `date` only for reverse charge and imports (Decree-Law Art. 25)
                                // a reverse-charge credit reduces both sides on receipt even with the original supply date
  supplier_name: string;        // required
  supplier_trn?: string;        // ^1\d{12}03$; needed to recover standard-rated VAT
  supplier_country: string;     // ISO alpha-2, default "AE"
  document_number?: string;
  description: string;         // required
  category: ExpenseCategory;
  currency: string;             // default "AED"
  exchange_rate?: string;       // when currency != AED: left out, the Central Bank of the UAE's rate for `date`
                                // (FX-RATES.md); required when none can be had
  net_amount: string;           // excl. VAT, >= 0
  vat_amount: string;           // charged (standard) or self-assessed (reverse_charge/import_goods); 0 otherwise
                                // up to 4 decimals for foreign-currency self-assessment, 2 otherwise (also on lines)
  treatment: ExpenseTreatment;
  recoverable_percent: string;  // 0..100, default 100, and 0 for entertainment, vehicles and staff benefits (blocked input tax)
                                // up to 2 decimals, or 12 for a marketplace credit reversing previously recovered tax
  notes?: string;
  payment_method?: "bank_transfer" | "card" | "credit_card" | "cheque" | "cash" | "employee" | "marketplace";
                                // employee purchases go to 2210 (EXPENSE-CLAIMS.md), marketplace fees to 1160
  credit_note?: boolean;        // a supplier credit note: amounts as printed, every total counts negative
  debit_note?: boolean;         // a supplier debit note (an extra invoice raising an earlier one); not with credit_note
  original_document?: string;   // the supplier invoice a credit or debit note adjusts (≤ 100); dropped otherwise
  import_value?: string;        // import_goods, also per line. Art. 35 VAT base in document currency, defaults to net_amount
  permit_no?: string;           // customs declaration (import permit) number, ≤ 20, import_goods only: FAF PermitNo
  // import_goods only (TAX-FILING.md "Imported goods"): "reverse_charge" (default, boxes 6 and 10),
  // "paid_at_customs" (box 9, VAT paid with the goods), "suspended" (customs suspension or designated zone: VAT 0)
  customs?: "reverse_charge" | "paid_at_customs" | "suspended";
  customs_release?: boolean;    // goods released from a suspension: books only the VAT (not with capitalize or a service period)
  // what the input tax is used for (TAX-FILING.md "Partial exemption"): "taxable" (default), "exempt"
  // (not recovered, part of the cost), "residual" (recovered at the VAT period's percentage)
  attribution?: "taxable" | "exempt" | "residual";
  // Verification thresholds combine purchases with the same supplier_trn across profiles (Decision 13/2026 Art. 6).
  // the supplier profile a bill is paid to (SUPPLIERS.md): on create, one of this supplier's (else 422
  // supplier_id: invalid); left out, the one profile that fits. Edits keep it, or link again when they change the
  // supplier; an admin changes it with PUT /expenses/:id/supplier
  supplier_id?: string;
  account?: string;             // an expense account of the chart instead of the category's (422 account: invalid)
  project_id?: string;          // lines inherit this project unless they specify their own (PROJECTS.md)
  lines?: PurchaseLine[];       // ≤ 200; the header's amounts become their totals; one line is stored as the header
  employee_benefit?: EmployeeBenefit;
  received_on?: string;         // the tax invoice (credit note) was received: input tax is recovered from then (≥ date)
  vat_date?: string;            // a later day whose return claims it (not on credit notes; later than the next
                                // return raises the check input_tax_recovered_late)
  due_date?: string;            // a bill to pay later, excludes cash, card, credit_card, employee and marketplace
  pay_later?: boolean;          // request only: a bill due on the supplier's payment terms (else its date)
  // a bill's intended means of payment: "cash" counts what it still owes as paid in cash for the cash limit of input
  // tax (TAX-FILING.md "Cash payments"); dropped on a purchase paid when bought (422 intended_payment_method: invalid)
  intended_payment_method?: "bank_transfer" | "cheque" | "cash" | "card";
  paid_in_cash?: boolean;       // payment_method "employee" only: the employee paid in cash (claim receipts set it)
  // paid_at on a bill, or a date still to come: the bill's due date (a date passing never pays a bill)
};
type Expense = ExpenseInput & {
  id: string; created_at: string; updated_at: string; has_attachment: boolean; attachment_type?: string;
  // recoverable_vat_aed: recovered by the document itself (taxable attribution); residual_vat_aed: residual input
  // tax the return recovers at the period's percentage; total_aed: what is paid (no self-assessed VAT)
  totals: { net_aed: string; vat_aed: string; recoverable_vat_aed: string; residual_vat_aed: string; total_aed: string };
  locked: boolean;              // inside a filed VAT period or closed books: read-only
  ever_booked: boolean;         // ever in the books: deleting it voids it and the trash keeps it (Trash, record retention)
  imported_cutover: string | null; // brought over from another app (MIGRATION.md): claims no input VAT; posts payments and
                                   // changes of its input tax after it
  rate_unchecked?: boolean;     // made by a schedule or from an order on a day without a Central Bank rate (FX-RATES.md)
  paid_account?: string;        // ledger code of the bank account a bank line paid it from (set by the reconciliation only;
                                // ignored on create, kept by an edit that leaves paid_at as it was)
  adjusting_only: boolean;      // posted while corrections by adjusting entries only is on: see below
  reversal?: { at: string; by: string; replaced_by: string | null }; // reversed: out of returns and reports, read-only
  corrects?: string;            // the reversed purchase this one corrects
  tax_point: string;            // max(date, received_on), or vat_date: the VAT period, the lock and the books
  payments?: BillPayment[];     // a bill's (an advance's applications); edits keep them
  open_balance?: string;        // bills and advances: what is left; bills: paid_at = the day it was settled
  overdue?: boolean;            // a bill with something left past its due date
  bad_debt_notice?: { date: string; amount: string }; // the supplier's write-off notice (POST …/bad-debt-notice)
  vat_taken_back?: string;      // AED: of a bill brought over, the input tax its previous app had taken back (MIGRATION.md)
  late_recovery?: { reason: string; by: string; on: string }; // expired deferred input VAT marked handled
  cash_blocked: boolean;        // the cash limit took its input tax at its tax point (recoverable_vat_aed is 0)
  // how the input tax the bill recovered changes after its tax point (`box9`, and `box10` for the reverse charge), each
  // in box 9's adjustment column of the return of `date` (TAX-FILING.md "Unpaid bills and cash payments"); future days
  // while unpaid are what will happen unless it is paid by then. Residual VAT counts at what its own period recovered,
  // and input tax deferred until verified is held and released as the return does (company's own figures; a VAT
  // group's return applies the group's percentage).
  input_vat_changes: { date: string; reason: "unpaid" | "bad_debt" | "paid" | "cash" | "deferred" | "released" | "credited";
                       box9: string; box10: string; suspended: string; cost: string }[];
  // `reversal`, `corrects`, `payments` and `bad_debt_notice` are set by the server only (ignored in a body)
};
```

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| GET | `/api/companies/:cid/expenses?from=&to=` | – | `[Expense]` newest first |
| POST | `/api/companies/:cid/expenses` | `ExpenseInput & { allow_duplicate? }` | `201 Expense` |
| GET / PUT / DELETE | `/api/companies/:cid/expenses/:id` | `ExpenseInput & { updated_at?, allow_duplicate? }` | `Expense` / `204`. `409 bill_has_payments` or `409 reconciled` if a settled purchase would need fresh approval. A matched immediate payment's terms are also protected by `409 reconciled`. A delete racing a payment or edit returns `409 bill_has_payments` or `409 expense_changed`; `DELETE ?updated_at=` names the version the person saw. `409 voucher_locked` protects the evidence behind a numbered voucher. `409 landed_cost`: an edit would leave too little cost to cover landed costs, billed receipts and billed goods still expected on open orders (or make it capitalised or a credit note), or a landed cost uses the purchase to delete; a receipt that took a whole line follows its new cost, else keep the allocated amount, cancel the relevant landed costs or take the receipt back first ([ITEMS.md](ITEMS.md#landed-costs)) |
| POST | `/api/companies/:cid/expenses/:id/reverse` | `{ updated_at?, replacement?: ExpenseInput & { allow_duplicate? }, rematch? }` | `201 { reversed: Expense, replacement: Expense \| null }`: reverses a posted purchase and, with `replacement`, enters the corrected copy in the same transaction (see below); with `rematch: true` a bank line matched to it moves to the copy in that transaction (same amount, currency and supplier: `422 replacement: required \| rematch_mismatch`, `409 approval_pending`; needs the bank area); without it `409 reconciled` |
| PUT | `/api/companies/:cid/expenses/:id/attachment` | `{file: dataUrl \| null}` | `204` (png, jpeg, webp, pdf; max 5 MiB). The file it replaces or removes is kept as a version; the old and new SHA-256 go into the purchase's history and the audit entry `expense.attachment_updated` (`old_sha256`, `new_sha256`). With corrections by adjusting entries only, a booked purchase's file cannot be removed (`409 adjusting_entries_only`); in a filed period or closed books `409 period_locked` |
| GET | `/api/companies/:cid/expenses/:id/attachment` | – | file bytes (the current version) |
| GET | `/api/companies/:cid/expenses/:id/attachments` | – | every version, oldest first: `[{version, sha256, type, size, pages, added_by, added_at, removed_by, removed_at, current}]` ([FILES.md](FILES.md#purchase-files)) |
| GET | `/api/companies/:cid/expenses/:id/attachments/:version` | – | that version's bytes, as it was |
| PUT | `/api/companies/:cid/expenses/:id/supplier` | `{ supplier_id }` | admin: `Expense` paid to another supplier profile ([SUPPLIERS.md](SUPPLIERS.md)) |
| GET | `/api/companies/:cid/expenses/:id/margin-purchase-invoice` | – | `application/pdf`: the buyer's own purchase invoice of goods bought for the profit margin scheme from a person who is not registered (Executive Regulation Art. 29(6)(b)), with lines for the seller's address and signature. `409 not_margin_goods`, `registered_seller` (a supplier TRN: it issues its own) |
| POST | `/api/companies/:cid/expenses/extract` | `{file: dataUrl}` | `{suggestion: Partial<ExpenseInput>, confidence: "high"\|"medium"\|"low", notes?: string}` (`suggestion.lines` when the document mixes treatments) |
| POST | `/api/companies/:cid/expenses/:id/payments` | `{ date, amount, method?: "bank_transfer"\|"cheque"\|"cash"\|"card", account?, reference?, rate?, allow_duplicate? }` | `201 Expense`: a payment of a bill by hand (part payments leave the rest open; `409 duplicate` for a [repeated one](#repeated-records)). `rate`: AED per unit of a foreign-currency bill's currency when paid (default: the day's rate of the company's provider; the difference from the bill's rate is a realised exchange difference). `409 not_a_bill \| not_posted \| period_locked \| in_payment_batch` (a batch not paid yet holds it), `422 amount: amount_exceeds_due`, `date: before_cutover`, `account: invalid`, `rate: out_of_range \| invalid_decimal` |
| DELETE | `/api/companies/:cid/expenses/:id/payments/:pid` | – | `Expense`: removes a payment recorded by hand or credit applied (from both documents). `409 payment_linked`: a bank line or batch recorded it; `409 settlement_payment`: a marketplace settlement did and keeps it ([MARKETPLACES.md](MARKETPLACES.md)); `409 retention_released`: a retention hold a release draws on (any change of a bill's payments that would leave it releasing more retention than it holds on a day) |
| POST | `/api/companies/:cid/expenses/:id/apply-credit` | `{ credit_note_id, amount? }` | `Expense`: applies an open supplier credit note or an advance of the same supplier and currency, today (default: as much as both have); at another exchange rate the bill books the difference (docs/LEDGER.md "Exchange differences"). `409 in_payment_batch`, `422 credit_note_id: not_applicable`, `amount: amount_exceeds_due` |
| POST | `/api/companies/:cid/expenses/:id/opening-vat` | `{vat}` | `Expense` (accountant, session only): the input tax recovered on what an open bill brought over still asked at the cut-over, once ([MIGRATION.md](MIGRATION.md#the-vat-in-what-is-brought-over)). `409 opening_vat`, `409 period_locked` when the bill would give it back in a filed or closed period. Audited `expense.opening_vat_entered` |
| POST | `/api/companies/:cid/expenses/:id/bad-debt-notice` | `{ date, amount }` | `Expense` (accountant): records the supplier's notice that it wrote off `amount` (VAT included, the bill's currency) as a bad debt; its input tax is taken back in the return of `date` and recovered as the bill is paid (Decree-Law Art. 64(2)-(3)); a later notice replaces it. `409 not_a_bill \| not_posted \| not_applicable` (a credit note, an advance, a bill brought over at a cut-over), `period_locked`, `no_free_code`; `422 date: too_early` (not more than six months after the date of supply, Art. 64(1)(c)), `date: out_of_range` (before its tax point), `amount: amount_exceeds_due` (more than it owed that day) |
| POST | `/api/companies/:cid/expenses/:id/late-recovery` | `{ reason }` (1-500 characters) | `Expense` (accountant): marks input tax deferred until verified that no return can recover any more as handled (a voluntary disclosure, or given up); the VAT returns stop listing it under `deferred_input_tax_expired`. No figure changes, so a purchase in a filed period takes it too. `DELETE` takes it back (`404` without a mark). Audited `expense.late_recovery_handled` / `expense.late_recovery_reopened` |
| DELETE | `/api/companies/:cid/expenses/:id/bad-debt-notice` | – | `Expense`: removes a notice recorded by mistake (`404` without one, `409 period_locked` once a return it changed is filed or the books are closed over it) |

`extract` sends the image/PDF to the company's AI provider and returns a **suggestion only** (nothing is
saved). PDFs are supported with Anthropic, OpenAI and Google; xAI, Qwen and DeepSeek accept images only (DeepSeek reads them with `deepseek-flash`, whatever model is set) (`422 fields.file = unsupported_for_provider`).
`409 ai_not_configured` when AI is off.

For `reverse_charge` and `import_goods`, scan suggestions use the net price (or the amount paid
when the net price is missing) and calculate 5% separately. Check customs status before conversion.
The suggested tax on a foreign document can have four decimal places.

**Duplicates.** A new expense (also one saved from a scanned document, `POST /documents/:id/convert` with
`{ expense: { …, allow_duplicate? } }`, and one created by the AI assistant) whose supplier document is
already recorded by an expense not in the trash is refused with `409 duplicate`: the same
`document_number` and kind (bill, supplier credit or debit note) from the same supplier, by
`supplier_trn` when both have one, otherwise by `supplier_name`,
whatever the date. Numbers and names are compared folded: case, surrounding and repeated spaces, Unicode forms
(composed or decomposed accents, full-width letters, no-break spaces) and invisible characters (zero-width,
bidirectional controls) aside, so a bill typed again in another form is still caught. An edit is checked only when it changes the
supplier, kind or number. Send `allow_duplicate: true` once the user confirmed it is a different document
(a supplier that restarted its numbering); it is not stored. Received e-invoices use the same rule
(`POST /inbound/:id/convert`, `allow_duplicate`) and so do imports (`POST /import/expenses`: the preview lists
the rows in `duplicates`, `allow_duplicates` imports the confirmed ones). The same check applies when creating
an expense from a bank line or with a manual bank entry, restoring an expense from Trash (optional body
`{ allow_duplicate: true }`), and [approving employee claims](EXPENSE-CLAIMS.md) (confirm individual
receipt IDs with `allow_duplicates`). Expenses without a document number are checked in imports only: one with the same supplier, date, amounts, currency and description as another is listed too.

**A supplier abroad.** A purchase (or a line) of a supplier outside the UAE without a TRN that names neither `treatment` nor
`vat_amount` is refused, `422 treatment: required` (`lines.<i>.treatment`), in the import and for a line the assistant adds too: such a supplier charges no UAE VAT,
and only you know whether it is the reverse charge, imported goods or out of scope.

**VAT and recovery left out.** A request for a new purchase that names no `vat_amount` or `recoverable_percent` (per line
with `lines`) gets what the purchase form fills in: 5% of the net where the treatment bears VAT, of imported goods 5% of
their `import_value`, nothing under a customs suspension, exact to four decimals for self-assessed VAT in another currency;
recovery 100%, and 0% for `entertainment`, `vehicles` and `employee_benefits` without an exception. This holds for `POST`
and `PUT /expenses`, a purchase from a bank line or a document, the `bill` of a recurring schedule, rows of
`POST /import/expenses` and the assistant's and MCP's tools. Send `"0"` for a purchase the supplier charged no VAT on.

The purchase CSV includes `document_type`, `original_document` and `exchange_rate`. For `POST /import/expenses`,
use the boolean fields `credit_note` and `debit_note`. Flat rows with the same supplier, kind,
number and date become lines of one purchase. Conflicting header details, including currency or
due date, reject the group with `inconsistent_header` in the row errors.

An expense with `imported_cutover` has `adjusting_only: true`. Changing its posted fields, deleting
it or reversing it returns `409 opening_balance`. Notes, due dates and settlements remain editable.
Apply advances and supplier credits, including a payment batch offset, only after the cut-over
of each imported document (`422 date: before_cutover`).

**Concurrent edits.** `PUT /expenses/:id` with the `updated_at` the expense was read with is refused with
`409 expense_changed` if the version has changed. Without `updated_at` the server checks the version it
read. Another edit or bank match in progress on the same purchase also returns `409 expense_changed` to
the editor. Reload the purchase before retrying.

Writes whose date falls inside a **closed** period are refused with `409 period_locked`. Two locks close one
([LEDGER.md → Closing the books](LEDGER.md#closing-the-books)): **a filed VAT period** and **closed books**, on or before
the date they are closed up to. Both refuse expenses (their date, payment date `paid_at` and the months a
service period spreads their cost over, before and after an edit), issuing invoices whose tax date
(`supply_date` or `issue_date`), issue date or any month their service period recognises revenue in is in
such a period, stock movements (manual and purchase-order receipts), a digital tax stamp range with
a cost, closing a POS session while today is in it (cash over and short posts on the closing day) and income booked from
a bank line as zero-rated or exempt. Closed books alone refuse what no VAT return reads: recording or removing a payment
or applied credit, journals, reconciling a bank line (match, categorise, reset; ignoring stays allowed), fixed asset
changes that would alter an entry, revaluations, loans, leases, and payroll runs whose month ends there (create, import,
approve) or paid on a date there; in a filed VAT period such a write is refused where it moves input tax or bad debt
relief the return reported, or posts a journal on a VAT account. A draft supplied in a filed return and billed after it answers `409 supply_filed`
(`POST /invoices/:id/late-supply`), or `409 other_filer` where a VAT group or the company on its own filed that return and
the other files the open one. In that case correct the filed return by voluntary disclosure. For the same filer,
a delivery note matches the marked draft by its stated supply day. See docs/LEDGER.md, "Amendments".

An expense booked from an approved expense claim keeps its AED total and `payment_method: "employee"`, and
cannot be deleted (`409 claim_expense`, [EXPENSE-CLAIMS.md](EXPENSE-CLAIMS.md#approval-and-booking)).

**Corrections by adjusting entries only** (`PUT /ledger/settings { adjusting_entries_only }`, owner or admin;
[LEDGER.md](LEDGER.md#corrections-by-adjusting-entries)). While it is on, a posted purchase (in the books: not
waiting for approval, not rejected) is refused with `409 adjusting_entries_only` when an edit changes anything
but `notes`, `project_id`, `custom_fields`, the Corporate Tax tags (`deductibility`, `private_percent`,
`connected_person`) and the payment (`paid_at`, `payment_method`), and when it is deleted; the attachment and
the supplier profile link (`PUT …/supplier`) still change. Such an edit never sends it back for approval.
Purchases waiting for approval or rejected stay editable and deletable. The same refusal reaches the AI
assistant and MCP tools (they call these routes), and bank matching, payment batches and expense claim
reimbursements still record payments.

`POST /expenses/:id/reverse` (with the setting on or off) takes a posted purchase out of the VAT return, the
FAF purchase listing and the reports; the general ledger keeps its entries and their reversal, both on the
original dates. With `replacement`, the corrected copy is checked as a new purchase (`422`, `409 duplicate`
unless `allow_duplicate`; the original does not count), keeps the original's file, its supplier profile while
the supplier stays and its bank account while `paid_at` stays, and needs approval like any new purchase. A copy
that needs approval is entered `pending` and the purchase stays in the books (`reversed` is it, unchanged); an
approver's approval of the copy reverses the purchase in the same transaction, a rejection leaves it. While a copy
waits, the purchase is not reversed again, with or without a copy (`409 correction_pending`); approving the copy is
refused when the purchase changed since the copy was made (`409 correction_outdated`: its `corrects_version` is
the version it was made from; reject it and correct the purchase again). The
original gets `reversal.replaced_by`, the copy `corrects`, the original's History the change, and the audit log
`expense.reversed`. A reversed purchase's file and supplier link are kept too (`PUT …/attachment` and
`PUT …/supplier`: `409 already_reversed`). Imports (`POST /import/expenses` and the JSON backup import) skip rows
with a `reversal` and corrections still waiting for approval, drop `corrects`, and do not count reversed purchases
as already recorded. `409 already_reversed`, `not_posted` (waiting for approval or rejected: edit or delete it),
`reverse_charge_filed` (the return of the date of supply is filed and the VAT accounted for on the purchase belongs to
it: [two steps](TAX-FILING.md#when-input-tax-is-recovered)), `reverse_charge_books_closed` (only the books are closed on
that date: open them, record it, close them again), `opening_balance` (brought over at a cut-over: [delete it and import the right one](MIGRATION.md#correcting-what-was-brought-over)), `reconciled` (a bank line is matched
to it: reset the line first), `claim_expense`, `landed_cost`, `correction_pending`, `period_locked` (any entry of
it, or of the register entries of a capital purchase, later month-ends included, is dated in a closed period),
`expense_changed`.

## Tax settings (compliance calendar)

Stored **unencrypted** (dates only) so reminders can be scheduled without anyone logged in.

```ts
type TaxSettings = {
  configured: boolean;            // false until saved once
  vat_period_months: 1 | 3 | 12;  // from the FTA VAT registration certificate (12: annual, Executive Regulation Art. 62(2))
  vat_first_period_start: string; // first day of any VAT period (fixes the FTA "stagger"), e.g. "2026-02-01"; with
                                  // vat_first_period_end the registration day (any day; else the 1st of a month)
  vat_first_period_end?: string | null; // an FTA-assigned first period's last day, a month end (422 not_month_end,
                                  // out_of_range before the first day; required for a first day not on the 1st)
  vat_final_period_end?: string | null; // last day of registration: the final period ends that day
                                  // (PUT: these two left out, unchanged; "" clears)
  vat_changes: { start: string; months: 1 | 3 | 12; end?: string }[]; // other VAT periods the FTA assigned later, in
                                  // date order: from `start`, the first one to `end` (a month end) when it is odd or
                                  // `start` is not a 1st. PUT: the whole list; left out, unchanged. 422
                                  // vat_changes.N.start: required | invalid_date | out_of_range (not after the one
                                  // before, or after the last day of registration) | period_locked (a filed or approved
                                  // period or closed books) | vat_group_history (a member: the representative records
                                  // it, 403 vat_group_owner unless an owner of every member); .months: invalid;
                                  // .end: required | out_of_range | not_month_end
  ct_year_end_month: number;      // 1..12, financial year ends on the last day of this month (LEDGER.md "Financial years")
  ct_first_period_start?: string | null; // first CT period (both dates, 6–18 months, omit to keep, empty strings to clear)
  ct_first_period_end?: string | null;
  ct_uae_formation?: boolean; // FTA Decision 7/2024 Art. 2 confirmation for an eligible first period
  ct_transition_period_start?: string | null; // PUT when changing year end after saving returns
  ct_transition_period_end?: string | null;   // FTA-approved period, inclusive
  ct_transitions?: { start: string; end: string }[]; // recorded changes in date order (GET)
  reminders: boolean;             // email reminders to owners, admins and accountants
  tourist_refund_scheme: boolean; // in the Tax Refunds for Tourists Scheme: box 2 takes the refunds (PUT: left out, unchanged)
  rc_declarations: "refuse" | "warn"; // a reverse-charge line without the buyer's declarations or its verified TRN:
                                  // refused on issue (default) or issued and flagged in the VAT return (PUT: left
                                  // out, unchanged; 422 rc_declarations: invalid)
  defer_unverified_vat: boolean;  // keep input VAT out of box 9 until the supplier and the supply are verified
                                  // (TAX-FILING.md "Deferring unverified input VAT"; PUT: left out, unchanged; a VAT
                                  // group member: its representative's value, another one 409 vat_group_setting)
  defer_set_by_group?: true;      // GET: a VAT group member, whose representative decides defer_unverified_vat
};
```

`GET /api/companies/:cid/tax-settings`, `PUT` (admin+) with the same shape minus `configured`. A change of the
period length, the first day or the first period's end once a VAT period is filed or the books are closed, or one that
would cut a saved return's period, answers `422 vat_first_period_start: period_locked`; for a VAT group member
`vat_group_history` ([TAX-FILING.md → Tax calendar](TAX-FILING.md#tax-calendar)). A VAT period outside the
registration (before an assigned first day, after the last day) is `404`.

Official holidays for deadlines ([TAX-FILING.md → Tax calendar](TAX-FILING.md#tax-calendar)):
`GET /api/companies/:cid/tax-settings/holidays?year=YYYY` (this year by default) answers `{year, holidays: [{day, name,
holiday, own, confirmed, source}]}`: the server's list (`source`: the announcement, or `expected` for an Islamic date
not yet announced, `confirmed: false`) with this company's corrections (`own`); a server day the company says is not a
holiday stays listed with `holiday: false`. `PUT …/holidays/:day` (owner or admin; API tokens need `full`) with
`{name, holiday?}` (default `true`; the name is required for a holiday) adds or corrects a day for this company's
deadlines only; `DELETE …/holidays/:day` takes the correction back (`404` when there is none). Both answer the
year's list. `422 day: invalid_date \| too_many` (200 corrections), `name: required \| too_long`, `year: out_of_range`;
audited `tax.holiday_updated` / `tax.holiday_removed` (the day). Filed returns keep their due dates.

Input VAT recovery (partial exemption, sealed), `GET/PUT /api/companies/:cid/tax-settings/recovery` (PUT admin+,
API tokens need `full`): `{ exempt_supplies: boolean; special: null | { kind: "specified" | "alternative";
reference: string; percent: string /* whole number 0..100 */; from: string /* the 1st of a month */; until?: string
| null }; earlier_special?: (the same, with `until`)[] /* the approvals before it: sent back as read, left out: kept; a new
`special` with a later `from` adds the one before it, ended the day before */; year_ends: { date: string /* last day of a VAT period */; reason: "deregistration" | "tax_group_joined" |
"tax_group_left" | "business_transfer" | "fta" }[]; actual_use: { year_end: string /* last day of a tax year */;
method: "outputs" | "transaction_count" | "floorspace" | "sectoral"; percent?: string | null /* whole number; empty
with "outputs": taxable over all supplies of the year */ }[]; ecommerce: { exceeded_on: string /* the day the
threshold was passed, 2022 on, one per calendar year */; taxable: string /* that year's taxable e-commerce supplies,
AED */; qualifying: boolean /* the Qualifying Registrant confirmation */ }[] }` (`ecommerce`: TAX-FILING.md
"E-commerce supplies by emirate"; `422 ecommerce.taxable: out_of_range` when confirmed at AED 100,000,000.00 or less,
`ecommerce.exceeded_on: invalid_date` for a second entry of the same year). `422` field errors on `special.*`,
`year_ends.N.date` (`invalid_date`, `not_period_end`, `duplicate`), `year_ends.N.reason`, `actual_use.N.year_end`
(`invalid_date`, `not_year_end`, `duplicate`), `actual_use.N.method`, `actual_use.N.percent` (`required`,
`out_of_range`, `invalid_decimal`), `year_ends` / `actual_use: too_many` (more than 50); `special.from`, `year_ends`
or `actual_use: period_locked` when the change would alter a filed VAT period or closed books; `409 not_configured`
when year ends or actual use are sent before the VAT calendar is set. Kept in the `tax_settings` history; audited as
`tax.recovery_updated` (with the counts of year ends and actual uses). See
[TAX-FILING.md](TAX-FILING.md#partial-exemption).

Filing integrator (encrypted; api_key write-only), `GET/PUT /api/companies/:cid/filing-provider`:
`{ provider: "manual" | "http" | "plugin:<install id>", endpoint_url?, api_key?, has_api_key }`. Left out, `api_key`
keeps the stored key only when `provider` and `endpoint_url` are unchanged; otherwise the key is dropped.
`manual` = export and file on EmaraTax yourself. `http` = bridge to an FTA-approved tax integrator (see
`docs/TAX-FILING.md`). `plugin:<install id>` = a filing plugin granted `tax.file` ([PLUGINS.md](PLUGINS.md)):
select the installed provider in Settings → Tax filing, which lists those of `GET …/plugins/providers?kind=filing`. A
second submission in progress for the same taxpayer, return type and period returns `409 submission_in_progress`.
*Submit* calls `filing_submit` with the return export and the approval's stable `idempotency_key`; opening a `submitted` return asks its `filing_status`. A plugin's answer is
shown (`integrator_answer`) and applied only when an owner or admin confirms it (`mark-filed`).
A plugin submission keeps its lookup ID in `filing.reference` and its immediate confirmation in
`filing.plugin_answer`. A failed lookup falls back to this answer. The lookup ID cannot substitute for an FTA reference.
Submitting a different approval or changed books fails before dispatch with `409 filing_changed`
or `409 changed_since_approval`. If the books change while an HTTP integrator is confirming the
filing, its receipt remains available as `integrator_answer` on the `submitted` return. Review the
figures before confirming the actual filing on EmaraTax with `mark-filed`.

## VAT groups

Account-level, like consolidation, and only in a browser session (API tokens: `403`); see
[TAX-FILING.md → VAT groups](TAX-FILING.md#vat-groups).

- `GET /api/groups/:id/vat-group` (an owner of every member; `403` otherwise, `404` for another user's group):
  `VatGroup | null`.
- `PUT /api/groups/:id/vat-group` with `VatGroup` (an owner of every member): records the registration in every member,
  or a member's last day. `422` field errors: `trn: invalid_trn`, `members: vat_group_members` (not exactly the
  consolidation group's companies, or fewer than two), `representative: invalid`, and per member
  `members.<company>.joined` (`invalid_date`, `not_period_start`, `period_locked`: in a period the member, or for a
  company new to the group the representative, filed or closed), `.left` (`invalid_date`,
  `not_period_end`: not the last day of one of the representative's VAT periods, unless `fta_set`;
  `same_period`: joined and left within one period; `required` once the representative left, `deregistered`,
  `period_locked`), `.fta_set` (`invalid` for the representative), `.tin`
  (`vat_group_tin`: not VAT registered, no TIN of its own, the group TRN's or another member's), `.calendar`
  (`no_calendar`; `period_mismatch`: its registration or the representative's ends within the period it joins in;
  `period_locked`: the representative's periods would move one it filed). The member's tax calendar gets the
  representative's VAT periods from its first day (`vat_changes`); `409 vat_group_history` (another registration, TRN, representative or first
  day; a last day already set), `409 company_changed` (a member changed meanwhile). Audited `vat_group.updated`
  (`group_id`) in every member.
- The consolidation group's companies cannot be removed, nor the group be deleted, once a member holds its
  registration (`409 vat_group_history`); a company added to it joins the registration by the next `PUT`.

```ts
type VatGroup = {
  representative: string;          // a member company
  trn: string;                     // the group's TRN
  members: { company: string; joined: string; left?: string | null; trn?: string /* GET: its TRN on registering */;
             fta_set?: boolean /* a day the FTA set within a period (ER Art. 11(2)(b)), not the representative */ }[];
  group_id: string;                // GET: the consolidation group
};
```

- `GET /api/companies/:cid/vat-group/grant`: `{available, on, member, representative}`: whether the member's owner
  lets the representative's return read this member without an owner signed in (`member`: the company is a member
  of a registered group other than its representative; `available`: the server has `PLUGIN_KEY`).
- `PUT /api/companies/:cid/vat-group/grant` with `{on}`: same answer. Owner only, browser session only (`403` for
  admins and API tokens); `on: true` seals the member's key to a token of its own wrapped under `PLUGIN_KEY`
  (audited `vat_group.access_granted`), `on: false` deletes it and rotates the member's key
  (`vat_group.access_revoked`). `409 not_vat_group_member`, `409 background_unavailable`.

The group's VAT returns and audit file are the representative's (`/api/companies/:rep/filings/vat/:start`, `/faf`):
each other member is read with the key of the person preparing them when they are an owner of it in a browser
session, else with that member's grant (above); `403 vat_group_owner` when a member has neither; a member's own
return for a period in the group is `409 vat_representative` (for a period it spent partly in the group, a day the
FTA set, its own return holds the other days), also for a restored member or one registered again, by the group
periods filed for it (`vat_group_periods`); `409 vat_group_changed` when the members' copies differ; FAF dates across a day a member
joined or left `409 vat_group_membership_changed`. Filing the group's return closes the period in every member
(audited `vat_group.filed` there, with the representative and the period). Invoices of a member carry the group TRN;
one to another member is out of scope (`intra_group: true`, `einvoice_excluded: "tax_group"`), and a purchase from one
must be out of scope (`422 treatment: out_of_scope`; expenses answer `intra_group: true`).

## Filings (VAT, Corporate Tax and Excise Tax returns)

Periods are derived from the tax settings; excise periods are calendar months of an excise-registered
company and need no tax settings ([EXCISE.md](EXCISE.md#return)). `start` in URLs is the period start
date `YYYY-MM-DD`. `kind` is `vat`, `ct` or `excise` (`409 excise_not_registered` when the company is
not registered for excise).

```ts
type FilingStatus = "open" | "in_review" | "approved" | "submitted" | "filed";
type FilingSummary = {
  kind: "vat" | "ct" | "excise"; period_start: string; period_end: string; due_date: string;
  status: FilingStatus; days_left: number;      // negative when overdue
  state: "upcoming" | "current" | "due" | "overdue" | "done";
};
// GET /api/companies/:cid/filings
type FilingsOverview = { configured: boolean; vat: FilingSummary[]; ct: FilingSummary[]; excise: FilingSummary[];
  notices: { code: "vat_credit_refund_deadline" | "einvoicing_asp_deadline" | "einvoicing_golive"
    | "einvoicing_fta_update" | "einvoicing_asp_update" | "self_billing_ending" | "ct_registration_required";
    date: string; tone?: "warn" | "danger"; n?: number; period_end?: string }[] };
// ct_registration_required gives the application deadline for a resident natural person with no CT TRN
// in the first calendar year over AED 1 million of business turnover (declared, or estimated from the books).
// self_billing_ending: self-billing agreements (either way) whose last day is within 30 days, `n` of them, `date` the
// first (members reaching sales or purchases).
// The e-invoicing notices follow the company's profile (E-INVOICING.md "Your phase and go-live"): the provider and
// go-live dates of its phase until they pass (none for a company selling only to consumers), and the next deadline
// of each change of registered data not reported yet.

type EinvoicingProfile = {
  phase: "auto" | "government" | "b2c_only";  // auto: a business phased by its Revenue
  non_taxable_from?: string;       // auto only, confirms natural person under MD 243/2025 Art. 4(1)(h)
  vat_due_from?: string;           // first day VAT registration is required or effective, ending the exclusion
  revenue_aed?: string;            // Revenue from the financial statements when the books here lack that year
  revenue_year_end?: string;       // its financial year end (required with revenue_aed)
  evidence?: string;               // where it comes from (up to 500)
  voluntary_from?: string;         // voluntary adoption or the Pilot Programme (pilot: true) from this day, 2026-07-01 on
  pilot: boolean;
  asp_appointed_on?: string; emaratax_onboarded_on?: string; participant_confirmed: boolean;
  pint_rules: "current" | "legacy"; // the PINT AE release e-invoices follow from the next one issued (default current;
                                   // pint_versions names them; E-INVOICING.md "PINT AE versions"). Under legacy the
                                   // pre-issue check adds what 1.0.4 asks: 422 lines.N.service_code: required,
                                   // customer.legal_id_type: required, adjustments.N.reason_code: required,
                                   // customer.trn: required, lines.N.rc_goods_type | customer.peppol_endpoint:
                                   // pint_legacy, lines.N.unit_price: pint_legacy_rounding
  changes: DataChange[];           // GET only, newest first (set by saving the company profile)
};
type DataChange = {                // a change of data registered with the FTA (E-INVOICING.md "Changes of registered data")
  id: string; changed_on: string;
  fields: ("legal_name" | "legal_form" | "licence" | "address" | "email" | "trn" | "tin" | "vat_group")[];
  fta_confirmed_on?: string; asp_notified_on?: string; evidence?: string;
  fta_due?: string;                // 20 Business Days after the change (TPL Executive Regulation Art. 6(4))
  asp_due?: string;                // 5 Business Days after the FTA confirmed it (MD 243/2025 Art. 5(3))
  open: boolean;                   // the provider not told yet
  exposure_aed?: string;           // AED 250 a day past asp_due, at most 5,000 a calendar month (CD 173/2026)
};
// vat: the current period plus the previous 4; ct: the current financial year plus the previous 1;
// excise: the current month plus the previous 3, not before the excise registration. Newest first.

type ChecklistItem = { item: string; confirmed_by?: string; confirmed_at?: string; note?: string;
                       reason?: true };  // an item a check adds: confirmed with the reason as its note
type AiFinding = { severity: "info" | "warning" | "error"; title: string; detail: string };

type VatBox = { box: "1a"|"1b"|"1c"|"1d"|"1e"|"1f"|"1g"|"2"|"3"|"4"|"5"|"6"|"7"|"8"|"9"|"10"|"11"|"12"|"13"|"14";
                amount: string | null; vat: string | null; adjustment: string | null };
// Box 7 (adjustments to goods imported) has no adjustment column on the VAT 201 form: adjustments["7"] is
// its VAT, counted once in box 8's VAT; its `adjustment` is null.
type Filing = {
  kind: "vat" | "ct" | "excise"; period_start: string; period_end: string; due_date: string; status: FilingStatus;
  checklist: ChecklistItem[];       // VAT items: sales_complete, purchases_complete, imports_reverse_charge,
                                    //   adjustments_reviewed, figures_reconciled; while the check
                                    //   input_tax_cash_over_aggregate is raised also cash_aggregate_reviewed (reason)
                                    // CT items: revenue_complete, expenses_complete, adjustments_reviewed,
                                    //   sbr_decision, financials_ready
                                    // Excise items: movements_complete, zones_reconciled, deductions_evidenced,
                                    //   stockpiling_reviewed, figures_reconciled
  checks: { code: string; severity: "info" | "warning" | "error"; count: number; refs: string[] }[]; // deterministic data checks
  adjustments: Record<string, string>; // VAT: keys = box ids ("1b", "9", …; "7": box 7's VAT as returns stored it
                                       //   before `box7`); CT: see ct.adjustments;
                                       // excise: "5_value", "5" (stockpiling) ≥ 0 and "7" (other deductible; may be
                                       //   negative while box 7 stays ≥ 0, else 422 adjustments.7: out_of_range)
  notes?: string;
  ai_review?: { provider: string; model: string; at: string; findings: AiFinding[];
               // what the AI saw: at most 300 of each kind, flagged by the checks first, then the largest
               coverage?: { selection: "flagged_then_largest"; sales: AiCoverage; purchases: AiCoverage } };
               // AiCoverage = { total, reviewed, flagged, left_out: number; left_out_net_aed: string }
  approved?: { by: string; at: string };
  ref_companies?: Record<string, string>; // VAT group check or input change document ID to member company ID
  integrator_answer?: { status: "filed" | "rejected"; reference: string | null; message: string | null };
                                       // a submitted return of a filing plugin: its answer, shown and not applied
  changed_since_approval: boolean;     // live figures differ from the approved snapshot
  unverified_input_tax?: string | null; // VAT, live: input tax at risk under FTA Decision 13/2026 (check
                                       //   input_tax_supplier_unverified); not a figure, so recording a check after
                                       //   approval changes no approved return
  prefilled?: Record<"2" | "6", { amount: string; vat: string }>; // VAT: boxes 2 and 6 as EmaraTax shows them
  box7?: { amount: string; vat: string; reference?: string; note: string } | null; // VAT: adjustments to imports
  previous_app_days?: { company: string; from: string; to: string }[]; // VAT: companies whose cut-over falls within the
                                       //   period, with the days before it (TAX-FILING.md "The period you moved in")
  previous_app?: Record<string, { from: string; to: string; // VAT: by company, the figures entered of its previous app
    boxes: Record<string, { amount: string; vat: string }> }>; //   for them; no boxes: confirmed that there were none
  out_of_scope_sales?: string[];       // VAT: sales billed before the registration, answered as outside the scope
  vat_accounts?: {                     // VAT: the books' VAT accounts against boxes 12 and 13 (TAX-FILING.md
    output: VatAccountsSide;           //   "Reconciliation with the books"); null for other kinds
    input: VatAccountsSide;            // { books, return, entered, timing, opening, unexplained, previous_app? }
    ok: boolean;                       // nothing unexplained
    basis: "accrual" | "cash";
  } | null;
  filing?: { reference?: string; filed_at?: string; paid_at?: string; via: string; // "manual", "integrator", "plugin:<id>"
             message?: string; figures_sha256?: string }; // SHA-256 of the approved figures sent to an integrator, then filed
  vat?: {
    emirate: string;                   // box 1x used for standard-rated sales
    boxes: VatBox[];                   // EmaraTax VAT 201 layout, AED, adjustments applied
    input_net?: "full";                // boxes 9 and 10 hold the full net value behind the VAT recovered; absent on
                                       // returns approved before, whose amounts hold the recovered share
    payable: string;                   // box 14 (negative = refundable)
    refund_requested: boolean;         // box 15, only meaningful when payable < 0
    documents: { invoices: number; credit_notes: number; expenses: number };
    reverse_charge_sales: string;      // informational: domestic reverse-charge supplies you made
    profit_margin_scheme: boolean;     // margin-scheme sales or purchases in the period: answer Yes to the
                                       // return's profit margin scheme question (TAX-FILING.md)
    recorded_6?: { amount: string; vat: string };    // with box 6 as customs prefilled it: the imports recorded
    box7_proposed?: { amount: string; vat: string }; //   and box 7 proposed as their difference
    import_adjustment?: { reference: string | null; note: string }; // box 7's declaration and reason
    previous_app?: { company: string; from: string; to: string; // the previous app's figures counted in the boxes
                     boxes: { box: string; amount: string; vat: string }[] }[];
    // Partial exemption, only for a company that apportions input tax (TAX-FILING.md): the period's method
    // ("standard" | "specified" | "alternative", reference), basis ("input_tax" | "supplies"), input_tax
    // { taxable, exempt, residual, residual_box10 }, supplies { taxable, total, capital_assets } | null, percent,
    // capital_assets shows excluded proceeds. Register-only disposals do not reduce taxable or total.
    // computed, recoverable, recoverable_box10, and annual: the yearly correction in box 9's adjustment column
    // ({ year_start, year_end, basis, input_tax, supplies, percent, computed, recovered, recoverable, adjustment,
    // actual_use: { method, percent, recoverable, threshold, adjustment } | null }) | null, capital_assets: the capital
    // assets scheme years it reports ([{ asset_id, name, year, intervals, year_start, year_end, input_tax,
    // initial_percent, percent, after_disposal, reversal?, adjustment }]; `reversal`: a year a sale settled, taken back
    // on the day a credit note returned the asset), and adjustment: all of them, box 9's computed adjustment.
    // Also present (without exempt supplies) when the period reports a capital assets scheme year.
    recovery?: object;
    // Bills whose input tax changed on a day of the period after their tax point (unpaid six months after the due
    // date, a supplier's write-off notice, paid later, the cash limit), all in box 9's adjustment column (`box9` of what
    // box 9 recovered, `box10` of the reverse charge's), and the input tax the cash limit took from the period's
    // purchases. Includes residual VAT at the original period's percentage (TAX-FILING.md "Unpaid bills and cash payments").
    input_vat?: { box9: string; box10: string; cash_blocked_vat: string;
                  changes: { expense_id: string; date: string; reason: string; box9: string; box10: string }[] };
    // Corrections and disclosure rows on VAT boxes 1a–1g take online?: boolean (default false).
    // Within an e-commerce reporting window (TAX-FILING.md "E-commerce supplies by emirate"): each emirate's two rows,
    // the box being their sum; adjustments are entered as "1c_online" (≤ 0) and "1c" (the other supplies' row).
    emirate_split?: { box: string /* "1c_online" | "1c_other" … */; label: string; amount: string; vat: string;
                      adjustment: string }[];
    ecommerce?: { exceeded_on: string; taxable: string; qualifying: boolean }[]; // the windows that apply
    group_trn?: string;                // a VAT group's return (representative): the group TRN, also in the export
    members?: string[];                //   and its member companies
  };
  ct?: {
    revenue: string; expenses: string; non_recoverable_vat: string; accounting_profit: string;
    adjustments: { entertainment_addback: string; exempt_income: string; other_addbacks: string;
                   other_deductions: string; tax_losses_used: string };
    sbr_eligible: boolean; sbr_elected: boolean;  // Small Business Relief (revenue <= AED 3M)
    taxable_income: string; zero_rate_band: string; tax_due: string;
  };
  excise?: {                           // EX200 layout (EXCISE.md "Return")
    boxes: { box: "1"|"2"|"3"|"4"|"5"|"6"|"7"|"8"; value: string; tax: string;
             adjustment: string | null; value_adjustment: string | null }[];
    payable: string;                   // box 8; negative: excess carried forward (carried_forward)
    carried_forward: string | null; excise_trn: string | null;
    declarations: { imports: ExciseLine[]; production: ExciseLine[]; releases: ExciseLine[];
                    deductible: ExciseLine[]; zone_movements: ZoneMovement[];
                    stockpile?: object[] };  // EX203D lines: item, date, on_hand, acquired, sold, average_stock,
                                       //   previous_duty, unit_duty, excluded, reason, audited, quantity, value, tax
    stockpile_categories?: { category: string; value: string; tax: string }[]; // EX203D totals, in box 5
  };
  stockpile?: Stockpile[];             // excise: the EX203D rows entered (PUT them with the return)
};
// Excise ER Art. 11 (EXCISE.md "EX203D"): the item (stock-tracked excise goods), the day the tax rose (in the period),
// the tax already paid per unit (0 up to the new unit tax), units excluded (0 up to those held) and why (required with
// exclusions or without audited records); box 5 then takes the schedule, and a manual box 5 with one is
// `422 adjustments.5: duplicate`. 422 stockpile.item_id: invalid, stockpile.date: invalid_date, stockpile: duplicate |
// too_long (200 rows).
type Stockpile = { item_id: string; date: string; previous_duty: string; excluded?: string; reason?: string;
                   audited?: boolean };
```

Check codes ([TAX-FILING.md → Automatic checks](TAX-FILING.md#automatic-checks)): `drafts_in_period`,
`expense_missing_trn`, `expense_vat_mismatch`, `blocked_input_claimed`, `employee_benefit_input_claimed`,
`input_tax_recovered_late`, `deferred_input_tax_expired` (deferred input VAT no return can recover, until marked
handled), `customer_missing_trn`, `einvoice_not_sent` (from 1 January 2027, documents not sent
through a live provider), `einvoice_not_reported` (sent, but the provider has not confirmed the FTA's receipt of their
tax data), `domestic_reverse_charge_sales`, `expense_recovery_percent_unknown`, `expense_import_suspended`,
`bank_income`, `expense_pending_approval`, `expense_dated_ahead`, `invoice_dated_ahead`, `income_outside_documents`, `box6_differs_from_customs`,
`correction_needs_voluntary_disclosure`, `correction_no_tax_difference`, `correction_in_taxpayers_favour`,
`correction_later_than_required`, `input_tax_deferred`, `input_tax_released`, `delivery_emirate_missing` (an
e-commerce invoice without a UAE delivery emirate in a reporting window); excise: `excise_credit_notes`,
`excise_drafts`, `excise_exports_not_deducted`, `excise_stamp_overrides`, `excise_correction_needs_voluntary_disclosure`,
`excise_foreign_receipts` (references are purchase orders);
Corporate Tax: `ct_closing_entries` (journals between income or costs and retained earnings: a year-end closing entry takes
that income out of the return; the references are the journals), `ct_error_revenue_required`, `ct_prior_turnover_missing`, `ct_opening_loss_invalid`,
`ct_tp_evidence_missing`, `ct_first_deadline_review`, `ct_correction_needs_voluntary_disclosure`, `ct_exemption_apply_by`, `ct_filed_return_interest_changed`, `ct_filed_return_losses_changed`
(approved or filed earlier periods whose losses no longer add up after a disclosure), `ct_filed_return_relief_lost`
(approved or filed earlier periods with Small Business Relief that the corrected revenue of a period before them ends),
`ct_filed_return_impairment` (approved or filed earlier periods that exempted income of a participation taxed up to an
impairment deducted before), `ct_error_no_tax_effect` (periods whose errors here leave their tax as it was: only the losses they use up are added),
`ct_error_loss_unused` (periods that lose the relief to an error here and are a Tax Loss without it, not carried
forward; the amount is `prior_period_errors.periods[].loss_unused`), `ct_loan_interest_trued_up` (a
loan's final settlement in the period booked principal against interest that instalments of the earlier periods in
`refs` overstated; its `detail`, read live, gives each loan's share of each of them with the status of the return
covering it, `group: true` when that is a Tax Group's, as beside `amount` for the settlement period:
[FACILITIES.md](FACILITIES.md#loans)), `ct_tax_group_member` (a period of a Tax Group the company is in: the Parent files
the group's return), `ct_errors_tax_group_period` (errors of earlier Tax Periods saved before a Tax Group covered their
period or this one: an error on a return of the company's own, a warning on a group period's), `ct_tax_group_not_filed` (the last return of a Tax Group
the company was in is not marked filed: what it took out of the group is from an earlier one), `ct_tax_group_ceased_pre_grouping` (a Tax Group ended immediately before this period while a Subsidiary in it at cessation had unused pre-grouping Tax Losses: confirm the Art. 42(7)(a)-(b) treatment with a tax adviser), and for the R&D tax credit
`ct_rd_claim_blocked`, `ct_rd_project_not_approved`, `ct_rd_clawback`, `ct_rd_forfeited_continuity`,
`ct_rd_audit_required`, `ct_rd_claim_documents`.

The filing also answers `ct_errors` (Corporate Tax), `offer_close_books` (a filed Corporate Tax return while the books
are open to its period's end: that day), `deferred_input_tax` and `released_input_tax` (VAT, under the deferral of
unverified input VAT). `GET /filings` periods carry `outstanding` for a filed return in the FTA account (a filed one
still owing is `due`, then `overdue`); a VAT group member's own return of a period it joined or left within (a day
the FTA set) carries `reporting_start` and `reporting_end`, the days it reports, in `GET /filings`, the filing and its
export's `period` (the period's first day stays its address and `due_date` follows the reporting end); and the overview a `registration` block:
`{registered, from, to, supplies, expenses, upcoming, upcoming_expenses, status: "required" | "expected" | "voluntary" |
"deregistration_due" | null, since?, apply_by?}` (`since` keeps the earliest registration trigger even after supplies fall out of the 30-day forecast.
Includes net zero-rated bank income for the past and expected supplies tests, for members reaching sales and purchases; [TAX-FILING.md](TAX-FILING.md#registration-thresholds)).

| Method | Path | Body | Who | Effect |
| ------ | ---- | ---- | --- | ------ |
| GET | `/api/companies/:cid/filings/:kind/:start` | – | all | live figures (or the approved snapshot plus `changed_since_approval`) and `revision`, the version and figures shown ([Revisions](#revisions); its stored part is `new` before anything was saved); for a return submitted through a filing plugin, the plugin's answer as `integrator_answer`. Writes nothing |
| PUT | `…/:kind/:start` | `{adjustments, corrections?, prefilled?, box7?, previous_app?, previous_app_days?, out_of_scope_sales? (ids of the sales `sales_before_registration` lists that were outside the scope, all of them; left out: unchanged; `422 out_of_scope_sales: invalid` for another), notes?, sbr_elected?, refund_requested?, ct_errors?, revision?}` | accountant+ | status `open`/`in_review` only; with `revision` (the form's), `409 filing_changed` once another change was saved since, a return never saved included (left out: written over whatever is stored). Editable VAT adjustments: 1a–1g (≤ 0: bad debt relief etc.), 9 (any sign: every input tax adjustment), and `7` (box 7's VAT alone, like `box7`); the totals 8 and 11 are computed (`422 adjustments.8: invalid`); box 10 has no adjustment column on EmaraTax (`422 adjustments.10: use_box_9`; a zero is dropped, and one stored before shows in `adjustments["9"]`). VAT `prefilled` (left out: unchanged; all of it when sent): `{"2": {amount, vat}, "6": {amount, vat}}`, boxes 2 and 6 as EmaraTax shows them; box 2 zero or negative and only for a company in the Tax Refunds for Tourists Scheme (`422 prefilled.2: invalid`, `prefilled.2.amount \| .vat: out_of_range`); other keys `prefilled.N: invalid`. VAT `box7` (left out: unchanged): `{amount, vat, reference?, note}`, signed, the note required when not zero (`422 box7.note: required`, `box7.reference: too_long` above 50). VAT `previous_app` (left out: unchanged; all of it when sent): `{<company>: {<box>: {amount, vat}}}`, the previous app's figures of the companies in `previous_app_days`, boxes 1a–1g (`1b_online`: its e-commerce supplies, on top), 3, 4, 5, 6, 9, 10; `{}` for a company confirms that there were none; send `previous_app_days` (`[{company, from, to}]`) as the return showed them with it: `409 filing_changed` when the days are others now (left out: not checked) (`422 previous_app.<company>: invalid`, `previous_app.<company>.<box>: invalid`, `.amount \| .vat: out_of_range \| invalid_decimal`). VAT `corrections` (left out: unchanged): `[{period, box, amount, vat, note, found_on?}]`, at most 50, corrections of an earlier return added to the box's Amount and VAT columns ([TAX-FILING.md](TAX-FILING.md#corrections-of-earlier-returns)); `422 corrections.N.period: invalid_date \| out_of_range` (not the first day of a return before this one: a VAT period's, an excise month's), `.box: invalid` (1a–1g, 3, 4, 5, 9, 10; boxes 2 and 6 are prefilled on EmaraTax — import adjustments go in `box7`), `.vat: out_of_range` (boxes 4 and 5 have no VAT), `.note: required \| too_long`, `.found_on: invalid_date \| out_of_range` (after today), `.box: already_disclosed` (a submitted voluntary disclosure corrected that box of that period); Excise `corrections` take boxes 1-5 and 7 (value and tax); Corporate Tax `ct_errors` (left out: unchanged): `[{period, increase, revenue?, description}]`, at most 20, `422 ct_errors.N.period: invalid_date \| out_of_range` (an earlier Tax Period's first day) `\| already_disclosed`, `.increase` (0.01 and up), `.revenue` (gross increase ≥ 0, required before approval if the earlier period had SBR, this return elects it or a future election is possible, otherwise 409 `ct_error_revenue_required`. For an earlier SBR period `tax_impact` is null until entered. On loss of SBR, `prior_period_errors.periods[].increase` and `total` include the whole positive corrected income before losses), `.description: required \| too_long`; a period whose rows grow in number or amount over those saved (saved rows may stay, be reduced or be removed): `422 tax_group_period` when a Tax Group's return covers that period, `422 tax_group_member` when one covers the return's own period (the Parent corrects the group's return: [CORPORATE-TAX.md](CORPORATE-TAX.md#errors-of-earlier-periods)); on another kind `corrections` (Corporate Tax), `ct_errors`, `prefilled`, `box7: invalid`. The filing returns them as `corrections`, `ct_errors`, `prefilled`, `box7` |
| POST | `…/:kind/:start/request-review` | `{revision?}` | accountant+ | status → `in_review`; emails owners, admins and accountants asking them to confirm the checklist |
| POST | `…/:kind/:start/confirm` | `{item, note?, confirmed: boolean, revision?}` | accountant+ | ticks or unticks a checklist item; an item with `reason` needs the note (`422 note: required`) |
| POST | `…/:kind/:start/ai-review` | – | accountant+ | runs the AI reviewer, stores `ai_review` (not on a `filed` return: `409 conflict`) |
| POST | `…/:kind/:start/approve` | `{revision?}` | admin+ | with `revision` (the screen reviewed), `409 filing_changed` once the return or its figures changed since (an invoice issued in the period meanwhile); the snapshot is the figures it named; every checklist item confirmed (`409 checklist_incomplete`, also for an item a check adds) → freezes a snapshot, status `approved`; `409 ct_rd_audit_required` for a positive R&D claim without confirmed audited statements (also on filing), `409 ct_turnover_required` for a natural person missing current turnover or earlier turnover affecting losses, the relief threshold or accounting basis; `409 previous_app_required` while the check `previous_app_figures_missing` is raised (the period holds the company's cut-over); `409 voluntary_disclosure_required` while a check `correction_needs_voluntary_disclosure`, `correction_no_tax_difference`, `excise_correction_needs_voluntary_disclosure` or `ct_correction_needs_voluntary_disclosure` is raised; `409 tax_group_member` for a Corporate Tax period of a Tax Group the company is in (check `ct_tax_group_member`: the Parent files the group's return); `409 tax_group_period` while the return holds errors of earlier Tax Periods of a Tax Group's periods (check `ct_errors_tax_group_period`). Audited `filing.approved` in the same transaction |
| POST | `…/:kind/:start/reopen` | `{revision?}` | admin+ | back to `open` (not after `filed`: `take-back`); a `submitted` return's integrator reference is kept in the audit entry `filing.reopened` (`submission`). An excise return whose stockpiling schedule a later filed month, or one with closed books, gives back: `409 schedule_in_use`, as `approve` of one that would change such a month ([EXCISE.md](EXCISE.md)) |
| POST | `…/:kind/:start/submit` | `{revision?}` | admin+ | After the reporting period ends (`409 period_not_ended`). `approved` (with `revision`, the approval the screen showed: `409 filing_changed` before anything is sent once reopened or approved again) → sends to the integrator (`http` or a filing plugin) → `submitted`/`filed` (a plugin's `filed` stays `submitted` until confirmed with `mark-filed`), keeping `filing.figures_sha256`; `manual` → `409`; `409 correction_limit` as `mark-filed`; Corporate Tax: `409 rd_claim_late` after the due date, as `mark-filed` (nothing is sent) |
| POST | `…/:kind/:start/mark-filed` | `{reference, filed_at, paid_at?, accept_changes?, revision?}` | admin+ | After the reporting period ends (`409 period_not_ended`). The filing date must be after its last day and no later than today in the UAE (`422 filed_at: out_of_range`). `approved`/`submitted` → `filed` (with `revision`, the approval the screen showed: `409 filing_changed` once reopened or approved again); locks what the return reads of its period (excise: changes to excise goods dated in the month, EXCISE.md "Period lock"; Corporate Tax: nothing). VAT and Excise: holds the company row and counts the filing, so a write into the period that began before is refused (`409 period_locked`); when the books changed after approval, `409 changed_since_approval`, and when another return filed since took the corrections of one return above AED 10,000, `409 correction_limit`, unless `accept_changes: true` (the approved figures were filed; audited `filing.filed` with `accepted_changes`); `409 filing_changed` when the approved figures are not those an integrator was sent (`filing.figures_sha256`); Corporate Tax: `409 rd_claim_late` when `filed_at` is after the due date and the approved figures claim an R&D tax credit the FTA has not accepted late (`ct.rd.accepted_late`; CD 215/2025 Art. 9(3)). Confirms a filing plugin's `filed` answer |
| PUT | `…/:kind/:start/mark-filed` | `{reference, filed_at, reason, revision?}` | admin+ | corrects the reference and date of a filed return's mark; `422 filed_at: out_of_range` as for marking, or after a disclosure of the return or the FTA's answer to its refund; `409 not_filed`. API tokens: `full` |
| POST | `…/:kind/:start/take-back` | `{reason, revision?}` | admin+ | takes the filed mark back: `filed` → `approved`, the period opens, the assessment leaves the FTA account ([TAX-FILING.md](TAX-FILING.md#review-workflow)). `409 not_filed \| provider_confirmed \| later_return_filed \| return_disclosed \| corrected_later \| books_closed \| refund_answered \| credit_in_use \| vat_group_changed`; `409 tax_account_entries` with `entries` (as in `TaxAccount`): remove those first. The return lists what was corrected or taken back in `filing_changes: {action: "corrected" \| "taken_back", reference, filed_at, reason, by, at}[]` |
| POST | `…/:kind/:start/archive` | – | admin+ | a filed VAT or Excise return's audit file, seal, return files and complete audit trail (numbered CSV parts for large trails) kept again in Files → Tax archive (versions); answers the archive (`409 not_filed`) |
| GET | `/api/companies/:cid/filings/archive` | – | all (Tax) | `{folder_id, retention_years, periods: [{folder_id, name, files: FileItem[]}]}`; `null` before the first managed archive and when access is denied. Current owners and admins with Tax access see the managed folders. Older unmarked folders stay in Files. |
| POST | `/api/companies/:cid/filings/vat/:start/emaratax-template` | `{file}` (data URL of the blank VAT 201 offline template downloaded from EmaraTax, at most 2 MB decoded) | accountant+ | an approved, submitted or filed return (`409 not_approved`): the template filled from the approved figures, `VAT201-<TRN>-<start>-<end>.xlsx` ([TAX-FILING.md](TAX-FILING.md#emaratax-offline-template)); only its input cells, the refund and profit margin scheme answers and `fullCalcOnLoad` change. Kept in Files → Tax archive with the return (a new version each time) and audited `filing.template_filled` (`kind`, `period_start`, `file_id`). `422 file: invalid \| too_large \| template_unrecognised` (not the template, a layout it does not know, a VBA project, or a part name that unpacks outside its folder or over another part), `409 template_out_of_range` (a figure beyond the template's ±99,999,999,999.99, or a positive box 1 adjustment) |
| GET | `/api/companies/:cid/filings/vat/:start/refund-documents?format=csv\|xlsx\|pdf&limit=` | – | accountant+ (Tax and Purchases) | the largest positive claims after allocation and bill adjustments across reporting members, with company ID (20 by default, at most 200), sealed: support for a refund application (VAT311) |
| GET | `…/:kind/:start/export?format=json\|csv` | – | all | EmaraTax-ready figures (file download); VAT also `xlsx` (the VAT 201 boxes in EmaraTax order under the taxpayer's name and TRN, the period, due date, status and the software name and version) and `xml` (the same content as `<VATReturn form="VAT201">`); excise also `xlsx` and `pdf`: the EX200 boxes and every declaration line; Corporate Tax also `xlsx` and `pdf`: the return as EmaraTax shows it, the accounting schedule and the tax summary lines 1-26 with whole dirhams ([CORPORATE-TAX.md](CORPORATE-TAX.md#the-return-as-emaratax-shows-it)). Every file of every kind is sealed (JSON `signature`, a last CSV row `"signature"`, a last XLSX row `Signature`, a last XML element `<Signature>`, a last PDF comment line `%fiscenvo-seal`: `hmac-sha256:<key id>:<hex>;ed25519:<public key id>:<signature>` over the file's content, the signature checked offline with `GET /api/seal-key`'s key, [TAX-FILING.md](TAX-FILING.md#return-files)); every file also carries the integrity chains' heads (`integrity`, `audit_chain`, `postings_chain`); the VAT CSV ends with the return's details (`form`, `taxpayer`, `trn`, `period_start`, `period_end`, `status`, `software`, `generated_at`) before the seal. With `FTA_VENDOR_NAME` and `FTA_VENDOR_REGISTRATION` set, every VAT file and every JSON export carries them (`vendor_name`, `vendor_fta_registration`) |
| POST | `/api/companies/:cid/filings/check-file` | `{file, seal?}` (data URL, at most 6 MB decoded; `seal`: the text of an FTA Audit File's `.seal` file, at most 1,000 characters) | all | `{format: "json" \| "csv" \| "xlsx" \| "xml" \| "pdf" \| "faf", status: "unchanged" \| "changed" \| "unknown_key" \| "unsigned"}`: whether a return file (VAT, Excise, the Corporate Tax pack and its transfer pricing schedule) is still exactly as this server exported it (`unknown_key`: sealed by another server; `unsigned`: no seal found). With a `seal` the file is checked as the FTA Audit File it seals ([FAF.md](FAF.md#seal)), whatever its first bytes (one saved again with other line ends reads as `changed`); without it, `{format: "faf", status: "unsigned"}`. Nothing is stored. `422 file: invalid \| too_large`, `seal: too_long` |

Every change is written only over the filing as the request read it: a request that raced another
change (a reopen or AI review against marking the return filed) gets `409 filing_changed`; reload and retry.

### Revisions

Every tax document a screen shows (a return, a voluntary disclosure, a Tax Group and its report) carries `revision`:
`<stored>.<digest>`, the version stored (a return never saved: `new`) and a digest of the figures shown, keyed with
the company key. A change sends it back: a save, a checklist item, a review request, a reopening, a disclosure's
change or assessment, a Tax Group's definition, members or a filed mark taken back are refused (`409 filing_changed`,
`disclosure_changed`, `group_changed`) once the stored version moved on; an approval, a submission, a filing or a
recording also once the figures did (an invoice issued in the period, another disclosure of the return submitted
first, a later return filed). Left out (API scripts), the change acts on what is stored, still only over the version
the request itself read. The web shows the document again on any of these and asks to review it.
A `submit` whose return was reopened (and perhaps approved again) while the integrator answered records
nothing and gets `409 filing_changed` too: the answer is about figures that are no longer the approved ones.

## FTA account

What filed returns and submitted disclosures assessed, payments, penalties, credits, offsets and refunds
([TAX-FILING.md](TAX-FILING.md#fta-account)). Amounts are plaintext (the reminders read them without the company key).

| Method | Path | Body | Who | Response |
| ------ | ---- | ---- | --- | -------- |
| GET | `/api/companies/:cid/tax-account` | – | all (Tax) | `TaxAccount` |
| POST | `/api/companies/:cid/tax-account/entries` | `{entry, kind, on_date, amount, reference?, period_start?, disclosure_id?, refund_id?, origin_end?, arose_on?, authority_decision?, bank_tx_id?}` | owner, admin | `201 TaxAccount` |
| DELETE | `/api/companies/:cid/tax-account/entries/:id` | – | owner, admin | `TaxAccount`; `409 assessed` (filing wrote it; it goes with the filed mark, `take-back`), `bank_linked` (reset the bank line), `refund_answered` (remove its decision and payments first, including entries posted concurrently) |

`entry`: `payment` and `penalty` (on a return filed here, `period_start`, or a submitted disclosure, `disclosure_id`:
`422 period_start | disclosure_id: not_filed`), `opening` (a credit from before the app, `origin_end` required).
For an opening credit that arose late, supply `arose_on` no later than `on_date`. It is required for
`authority_decision: true`. Keep the decision or evidence for the application deadline. Other entries include
`offset` (credit the FTA used outside the app) and `refund_requested` (`422 amount: above_available_credit`),
`refund_decided` (`refund_id`, the approved amount, 0 for a refusal; `409 already_decided`, `422 amount:
above_requested | below_paid`: less than its payments already recorded), `refund_paid` (`refund_id`; `422 amount:
above_approved`: above what was approved, or requested while undecided); a refund's `status` is `paid` once all of
what was approved (undecided: requested) is paid, `decided` or `submitted` before. `kind`: `vat`, `excise`, `ct`.
`on_date` not after today; `amount` 0.01 to 10¹² (0 allowed for a decision); `reference` at most 60 characters. A
`payment` (money out) or `refund_paid` (money in) may name the bank line it was, categorised to 2100, 2150 or 2600 for
that tax, of the same amount in AED. A reset or change to the categorisation is checked under the bank line
lock (`422 bank_tx_id: invalid | amount_mismatch`, `409 already_linked`). Categorising
a money-out line to one of those accounts with `tax_period` (`POST /bank/transactions/:id/categorise {account,
tax_period}`, the return's first day) records its payment in the same transaction (`422 tax_period: invalid |
not_filed`); resetting or categorising the line again removes it. Audited `tax_account.entry_added` and
`tax_account.entry_removed` (ids only). Draws must be fully covered on their own dates
(`422 amount: above_available_credit`). An edit or deletion that would leave another entry
without enough credit is refused with `409 credit_in_use`.

```ts
type TaxAccount = {
  obligations: { id: string; kind: "vat" | "excise" | "ct"; period_start: string | null; period_end: string;
                 disclosure_id: string | null; reference: string | null /* the FTA's, as recorded */;
                 due: string; assessed: string; penalties: string; paid: string;
                 offset: string; outstanding: string;
                 penalty_estimate: string | null;   // 14% a year, monthly; null before the rule applied (VAT, Excise: 14 April 2026)
                 settled_on: string | null; state: "paid" | "unpaid" | "overdue" }[];
  lots: { id: string; kind: string; source: "return" | "disclosure" | "opening" | "overpayment";
          period_start: string | null; origin_end: string; amount: string; offset: string; refunded: string;
          remaining: string; lapsed: string; expires_on: string; refund_by: string;   // offsets and applications respectively
          state: "available" | "expiring" | "lapsed" | "used" }[];
  refunds: { id: string; kind: string; amount: string; submitted_on: string; reference: string | null;
             decided_on: string | null; approved: string | null; paid: string; paid_on: string | null;
             status: "submitted" | "decided" | "paid" }[];
  entries: { id: string; kind: string; period_start: string | null; disclosure_id: string | null; entry: string;
             amount: string; on_date: string; due_on: string | null; origin_end: string | null; arose_on: string | null;
             authority_decision: boolean; refund_id: string | null;
             reference: string | null; bank_tx_id: string | null }[];
  available: { vat: string; excise: string; ct: string };   // credit usable today for offsets
  refundable: { vat: string; excise: string; ct: string };   // includes any refund-only amount
  outstanding: { vat: string; excise: string; ct: string };
};
```

## Voluntary disclosures

Prepared from a filed return ([TAX-FILING.md](TAX-FILING.md#voluntary-disclosures)); the figures, reason and FTA
reference are sealed, the dates plaintext.

| Method | Path | Body | Who | Response |
| ------ | ---- | ---- | --- | -------- |
| GET | `/api/companies/:cid/disclosures` | – | all (Tax) | `Disclosure[]`, newest first |
| GET, POST | `/api/companies/:cid/filings/:kind/:start/disclosures` | `{rows, reason, aware_on, refund_id?, audit_notified?, assessment_on?, notes?, book_to?}` (a Corporate Tax row's `box` is `taxable_income`, `revenue`, or `losses_received` with a negative amount and the transferor's `company`: the Tax Losses received from it that its disclosure took back, `422 rows.N.amount: out_of_range` above nil or beyond what is left of that transfer, `422 rows.N.company: required \| invalid` without it, for a company that transferred nothing, or on another box; `assessment_on`: the day the tax assessment after an audit notice was received, `422 assessment_on: invalid_date \| out_of_range` without `audit_notified` or after today) | POST accountant+ | the return's `Disclosure[]`. Excise corrections recalculate `carried_forward` and reject a negative final box 7 (`422 rows.N.vat: out_of_range`), including at submission. `201 Disclosure` (`409 not_filed` for a return not filed here); its `penalty.provisional` is `true` while a disclosure under the 2021 rule after an audit notice has no `assessment_on` |
| GET | `/api/companies/:cid/disclosures/:id[?submitted_on=YYYY-MM-DD]` | – | all (Tax) | `Disclosure`; with `submitted_on`, one not submitted yet shows the `penalty` as recording its submission on that day would (`422 submitted_on` as `submit`) (`period_start` identifies the filed return. `reporting_start` and `reporting_end` are the actual days it reported, including split VAT group periods. `route: time_barred` has no deadline. `last_submission` is the last qualifying day, null while open-ended. `refunds` lists linked applications to choose from if an overclaim occurred. Corporate Tax: `rd_overused: [{period_start, amount}]`, later filed returns that used R&D credit it takes away; `relief_lost: [period_start]`, later filed returns whose Small Business Relief its corrected revenue ends; `before.corrected_in_returns`, the tax of the period that errors in later filed returns already corrected: `before` includes them and `route` counts them with `difference`; `transfers_reduced: [{company, name, trn, filed, corrected}]`, receivers of a Tax Loss transfer it shrinks) |
| PUT | `/api/companies/:cid/disclosures/:id` | as POST, and `revision?` | accountant+ | `Disclosure` (an approved one goes back to draft; `409 submitted`; with `revision`, `409 disclosure_changed` once changed since) |
| DELETE | `/api/companies/:cid/disclosures/:id?revision=` | – | accountant+ | `204` (`409 submitted`; with `revision`, `409 disclosure_changed` once changed since) |
| POST | `/api/companies/:cid/disclosures/:id/approve` | `{revision?}` | admin+ | draft → `approved`, keeping the figures approved (before, after, difference, route, `rd_overused`, `transfers_reduced`); an approved one is approved again only once its figures changed since (`changed_since_approval`; else `409 conflict`). With `revision`, `409 disclosure_changed` once it or its figures changed since the screen |
| POST | `/api/companies/:cid/disclosures/:id/submit` | `{reference, submitted_on, revision?, tax_assessment?: {issued: boolean, payable?: string}}` | admin+ | A preview with `assessment_required` (tax reduction submitted from 10 November 2026) requires an answer on submission. `422 tax_assessment: required`, `assessed_payable: required` when issued, `assessment_review` if corrected payable is lower. The disclosure returns the recorded answer. Finalises the disclosure (`409 disclosure_time_barred` outside the five-year or permitted refund window) and records the tax difference in the FTA account. `409 disclosure_changed` when its figures are not those approved (another disclosure of the return submitted first moved them: approve it again), and with `revision` when it was changed (approved again) or its figures moved since the screen (checked under the lock every change waits for). `422 rows.N.amount: out_of_range` when a disclosure submitted since left less of a transfer received than a `losses_received` row takes off. A change to Corporate Tax can be submitted even when credits keep the payable at zero, or when only its losses (used, created, carried forward, transferred or received) or its R&D credit carried forward or clawed back change. Errors include `422 reference`, `422 submitted_on` (invalid date, before `aware_on` or after today), `409 period_locked`, `409 no_difference`, `409 already_corrected` if a later return not filed yet already corrects that period and box in the same direction (Corporate Tax: that period), and `409 disclosure_order` when dated before a disclosure of the same return already submitted (on the same day, one recorded later). |
| POST | `/api/companies/:cid/disclosures/:id/assessment` | `{assessment_on, revision?}` | admin+ | A submitted VAT or Excise disclosure of before 14 April 2026 after an audit notice whose penalty is still `provisional`: the day the FTA's tax assessment was received (on or after the submission, not after today: `422 assessment_on: invalid_date \| out_of_range`; else `409 conflict`; recorded once: of two recorded at once, the second gets `409 disclosure_changed`). The penalty then runs to it; the estimate stays booked on the submission day, the rest is booked today (`409 period_locked` when today is closed). Audited `disclosure.assessed` |
| GET | `/api/companies/:cid/disclosures/:id/export?format=json\|csv\|xlsx\|pdf` | – | all (Tax) | sealed file |

A VAT disclosure starts from the original return or its last submitted disclosure. Its `before.corrections_in_returns`
lists the amounts and VAT corrected in later filed returns by row or late invoice, by box and `return_end` (a late invoice
a disclosure restated, and the row that takes it off again, both).
Only corrections outside a submitted disclosure count towards the AED 10,000 limit in `before.corrected_in_returns`.

`rows`: `[{box, amount, vat, note}]`, 1 to 50; VAT boxes 1a–1g, 2–7, 9, 10 (no VAT on 4 and 5), Excise 1–5 and 7,
Corporate Tax `taxable_income` (before the interest limitation and losses), `revenue` (independent signed change
for Small Business Relief), or `losses_received` (reduction only). For CT omit `vat`. An active Qualifying Free
Zone Person needs a separate correction in EmaraTax (`409 qfzp_disclosure`). Old unsupported drafts remain
readable and can be deleted. `aware_on` not after today; `reason` 1–2000 characters; `book_to` an
expense or asset account of the chart (`422 book_to: invalid`; left out: nothing is booked for the tax). Audited
`disclosure.created`, `.updated`, `.approved`, `.submitted`, `.assessed`, `.deleted`, `.exported`.

```ts
type Disclosure = {
  id: string; kind: "vat" | "excise" | "ct"; period_start: string; period_end: string; return_due: string;
  status: "draft" | "approved" | "submitted"; aware_on: string;
  deadline: string;                 // 20 Business Days after aware_on
  submitted_on: string | null; payment_due: string | null;   // 20 Business Days after the submission
  rows: { box: string; online?: boolean; amount: string; vat: string; note: string }[]; reason: string; audit_notified: boolean;
  notes: string | null; book_to: string | null; reference: string | null; approved: { by: string; at: string } | null;
  revision: string;                 // the version and figures shown, sent back with a change (Revisions)
  changed_since_approval: boolean;  // approved, but its figures changed since: approved again before submitting
  before: object; after: object;    // previously declared and corrected figures, including recalculated CT credits in `ct_result`
                                    // and CT `income_before_losses` and `losses` ({available, used, created, forfeited, carried_forward})
  difference: string; route: "required" | "optional" | "next_return";
  penalty: { months: number; rate: string; rule: "2026" | "2021"; audit: boolean; amount: string };
  // rule "2026": 1% a month or part (rate), 15% more after an audit notice; "2021" (VAT and Excise submitted before
  // 14 April 2026): rate 5%-40% by year, or after an audit notice 50% and 4% (rate) a month or part
  outstanding: string | null; paid: boolean;
};
```

## Ledger report details

On the exchange differences report `receipt` is the difference on goods received on an order and billed later
(`source_id`: the stock movement), and `retention_release` identifies realised amounts on a retention invoice or
its credit note, on accrual only. With `basis=cash` a cheque's difference is dated when it clears and
`credit_applied` appears only for imported documents. General ledger `lines[].fcy` includes foreign payments on
opening documents under the current ledger rules. Ageing `items[].aed` uses the rounded AED settlements posted before revaluation.

## Period-close checklist

[LEDGER.md](LEDGER.md#closing-a-period). Accounting area (with sales, purchases and bank to view).

| Method | Path | Body | Who | Response |
| ------ | ---- | ---- | --- | -------- |
| GET | `/api/companies/:cid/close/:period_end` | – | all | `{period_start, period_end, closed, books_closed_until, checks: [{key, count, ok, blocking, href, accounts?, amount?, remaining?, half_capital?}], tasks, ready, signed, signed_before, updated_at}` (`signed` `{by, at, override_reason}` while the period is closed; `signed_before`: the sign-offs that ended when the books were reopened; `updated_at`: the revision, `null` before the first save) |
| PUT | `/api/companies/:cid/close/:period_end` | `{tasks: [{id?, title, assignee?, status: "open" \| "done", note?}], updated_at}` | accountant+ | the checklist (`updated_at` as read, required once the checklist was saved: `409 close_changed` when it changed since, nothing is saved; `422 tasks.N.title`, `.status`, `.assignee: invalid`, `tasks: too_long` above 50). `409 already_closed` while the period is closed. |
| POST | `/api/companies/:cid/close/:period_end/close` | `{reason?, updated_at}` | admin+ (API tokens: `full`) | checks tasks and blockers under the closing lock and closes the books to the day. `409 close_changed` when the tasks changed since the `updated_at` read (required as on `PUT`); `409 close_checks_failed` while a blocking check fails or a task is open, unless an owner gives `reason` (3–500); `409 already_closed` |

Check keys: `bank_unreconciled`, `draft_invoices`, `purchases_pending_approval`, `payroll_not_approved` (blocking);
`deliveries_not_invoiced`, `clearing_balances`, `negative_stock`, `write_down_changed`, `fx_not_revalued`, `returns_not_filed`, `input_vat_not_registered`, `output_vat_not_registered`,
`reconciliation_not_signed` (`accounts` names them), `receivables_difference` and `payables_difference` (`amount`: what
1100 or 2000 holds that no open document explains).
`returns_not_filed` counts each registered VAT period or Excise month ending in the interval once until filed, even before a draft exists. A VAT group filing covering the whole period counts as filed.

A signed checklist with a saved start keeps that `period_start` while closed. Drafts count by issue or
posting date, or the day their stock left.
Mainland LLC and joint stock reviews are non-blocking. At year end `statutory_reserve` gives the annual AED
`amount` and `remaining` to transfer, with `half_capital` when the allocation takes the reserve past half the capital
(the partners or the general assembly may then decide to stop it). At half capital `loss_llc` or `loss_jsc` gives the accumulated loss in
`amount`. When payroll figures are withheld, `capital_review` requests a review by an administrator instead.

## Certification readiness

`GET /api/companies/:cid/certification` (owners and admins): `{items: [{key, ok, href}], conforming, build: {product,
official, binary_sha256}}` with `adjusting_entries_only`, `official_build`, `vendor_metadata`, `tax_calendar`, `trn`,
`recent_backup` (a full backup, every part of it downloaded, in the last 31 days) and `books_closed`; `conforming` only when every item is met.

## AI assistant settings

AI is switched on per company first: `PUT /api/companies/:cid/ai/enabled` (owner/admin, never a token)
with `{ enabled: true, consent: true }`, where `consent` confirms that they decide to switch AI on and
take responsibility. `{ enabled: false }` revokes every API token and AI connector grant for the company
and rotates the company key. Response: `{ ai_enabled, ai_enabled_by, ai_enabled_at, ai_consent_version }`.
While AI is off every AI feature answers `403 ai_disabled`, a provider (or cloud voice) cannot be
chosen, and no token can reach the company ([INTEGRATIONS.md](INTEGRATIONS.md#ai-is-switched-on-per-company)).

`GET/PUT /api/companies/:cid/ai` (PUT admin+):
`{ provider: "none" | "anthropic" | "openai" | "xai" | "google" | "qwen" | "deepseek", model: string, api_key?: string, has_api_key: boolean, consent: boolean, catalog, voice }`,
plus the switch fields above.
Default models are the economy tier of `catalog`: `anthropic` → `claude-haiku-5-5`, `openai` → `gpt-6-luna`,
`xai` → `grok-4.3`, `google` → `gemini-3.5-flash-lite`, `qwen` → `qwen3.8-flash`, `deepseek` → `deepseek-flash` (any other id can be set).
Qwen and DeepSeek are called through OpenAI-compatible chat completions at `AI_QWEN_URL` / `AI_DEEPSEEK_URL`.
Check where a provider processes data before consenting: DeepSeek's privacy policy places processing in the
People's Republic of China, and Qwen Cloud keys belong to the region they were created in. Google is called through
`generateContent` (`x-goog-api-key`), which keeps no conversation state on Google's side.
`consent: true` is required to enable a provider: it acknowledges that the documents being analysed
(a receipt, or a period's figures and document list) are sent, decrypted, to that provider. Every
call is written to the audit log (`ai.request`).

`key_alert` is `null`, or `{ kind: "key_rejected" | "no_credit", at }` after the provider refused the
company key. It stays until the key passes a check or is replaced. The first refusal of each kind
(`ai.key_rejected`, `ai.no_credit` in the audit log) emails the company's owners and admins once; repeated
failures do not.

`POST /api/companies/:cid/ai/check` (admin+, AI on, signed-in session only: not API tokens) with `{ provider, model?, api_key? }` checks a key with
the provider using a one-output-token request (a fraction of a cent). Without `api_key` it checks the stored
key of that provider (`422 api_key: required` when there is none), with the stored model unless `model` is given. Response `200`:
`{ ok: true, model, balance: { currency, amount, available } | null }` (the balance comes from DeepSeek only)
or `{ ok: false, problem: "key_rejected" | "no_credit" | "error", message }` (a key without permission for the
model is an `error` with our own message, never the provider's, which can quote the key). A failed check raises no alert;
a passing check of the stored key clears `key_alert`. Limited to 30 checks per company per hour.

---

# Trash, document inbox, import/export

## Trash (mandatory recycle bin)

Deleting a customer, a draft invoice, an expense, a document, a CRM record (deal, note, task,
contract) or a file or an empty folder of Files **moves it to the trash**. It can be
restored for 30 days; after that it is purged automatically (hourly job). There is no "delete forever":
the 30 days always apply. Trashed records disappear from lists, reports and tax figures.

For files and folders, `purge_at` is the earliest purge date. Pending signatures, incoming uploads
and descendants that still need to be kept prevent a cascading deletion. Restore the folder or
file to finish collecting an upload or a signed copy.

```ts
type TrashItem = { type: "customer" | "invoice" | "expense" | "document" | "deal" | "note" | "task" | "contract" | "file" | "folder";
                   id: string; label: string;
                   deleted_at: string; deleted_by: string | null;
                   purge_at: string | null;   // null: a voided booked record, never purged
                   kept: boolean };
```

**Record retention.** Only what never reached the books is purged. Deleting an expense that was ever
booked **voids** it, also when a later edit sent it back for approval (`expenses.ever_booked`, set by the
database whenever the expense is booked and never cleared): it leaves the books, the VAT return, the FAF and the
Corporate Tax figures at once, but stays in the trash with its amendment history, `kept: true` and no
purge date; restoring it brings it back, unless the approval of its expense claim was taken back (`409 claim_expense`). An
invoice, credit note or bill brought over and [deleted](MIGRATION.md#correcting-what-was-brought-over) is kept there too and
is not restored (`409 opening_deleted`). Everything else that was booked cannot be deleted at all:
issued invoices and credit notes (`409`), journals (reverse them), reconciled bank lines (undo the
reconciliation first; the line and its history stay, also when its import is undone afterwards: a line
with an amendment history is voided and kept, see [BANK.md](BANK.md); its bank account cannot be deleted
then, `409 lines_kept`, but can be archived), approved payroll runs. Removing a payment from an
issued document is an amendment kept in the document's history. UAE law requires records for 5 years
after the tax period (Federal Decree-Law No. 28 of 2022 on Tax Procedures, Art. 4; Cabinet Decision No.
74 of 2023, Art. 3), 7 years for Corporate Tax (Federal Decree-Law No. 47 of 2022, Art. 56(1)), 10 for
capital assets (Federal Decree-Law No. 8 of 2017, Art. 60(2)) and 15 for real estate VAT records
(Cabinet Decision No. 52 of 2017, Art. 71(2)), longer during an audit or a dispute. The app cannot tell
which applies to a company, so voided records are kept as long as the company's data exists.

| Method | Path | Response |
| ------ | ---- | -------- |
| GET | `/api/companies/:cid/trash` | `TrashItem[]` newest first |
| POST | `/api/companies/:cid/trash/:type/:id/restore` | `204` (accountant+; `409 period_locked` for an expense whose date, payment date or spread months lie in a closed period, as for deleting it; `409 folder_in_trash` for a file or folder whose folder is in the trash; `409 duplicate` for a purchase or customer entered again meanwhile, unless the body says `{ allow_duplicate: true }`; `409 document_used`, naming the other purchase, for one whose receipt or received e-invoice has become another living purchase meanwhile: delete that one first) |

Files and folders of Files are listed and restored only where the member may see them (folder access,
[FILES.md](FILES.md#access)). A file under retention cannot be deleted or moved to shorter retention
(`409 retention`). The inclusive `keep_until` date counts from 31 December of the latest version’s
UAE calendar year, including a signed copy.

A record purged from the trash takes its amendment history with it.

## Amendment history

Every change to a recorded entry or to tax master data keeps who, when, and the previous and the new
version, sealed with the company key (docs/LEDGER.md, "Amendments"). Read-only, for members whose role and access
reach the kind's area (an employee's history needs payroll: owners and admins).

| Method | Path | Response |
| ------ | ---- | -------- |
| GET | `/api/companies/:cid/history/:kind/:id` | `Revision[]` newest first; `404` for an unknown kind |

`kind` is `expenses`, `invoices` (drafts, and payments, applied credit and e-invoice status of issued
documents), `customers`, `items`, `bank_transactions` (categorisation, matching, ignore, undo),
`fixed_assets`, `suppliers` (profiles, bank details included), `supplier_checks`, `employees` (pay, bank details and WPS person ID, also as People changes them),
`bank_rules` (made, edited and deleted), `bank_facilities` (made, edited, events, deleted), `recurring` (recurring
invoices; `recurring_bills` and `recurring_journals`, each read with the purchases or the accounting area),
`purchase_orders` (edits of drafts), `sales_orders` (edits of draft and confirmed orders, sales area), `payroll_runs`
(edits of draft runs, bank details renewed on approved ones: payroll's members only), or a company-wide one with `id` =
company id: `companies` (profile), `tax_settings`, `ct_profiles`, `ledger_settings`, `purchasing_settings` (approval
rules and matching), `payment_batch_settings` (supplier payment approvals and the CSV layout), `supplier_check_settings` (the
supplier verification policy). Creating a record is not an amendment (the audit log records it), except a bank rule,
whose making and deleting are both kept (it books lines on its own).

```ts
type Revision = { id: string; at: string; user_id: string | null; user: string | null;
                  via: string | null;   // API token or connector name
                  changes: { field: string; old: unknown; new: unknown }[] };  // field: dotted path, e.g. "lines.0.quantity"
```

## Document inbox (receipts, invoices, PDFs → expenses)

```ts
type DocumentItem = {
  id: string; status: "new" | "parsed" | "failed" | "converted";
  filename: string; mime: string; size: number; uploaded_by: string; created_at: string;
  parsed?: { suggestion: Partial<ExpenseInput>; confidence: "high" | "medium" | "low"; notes?: string; at: string };
  error?: string;           // last parse error
  expense_id?: string;      // set when converted; a document whose purchase is deleted is "new" or "parsed" again
  file_id?: string;         // sent from Files ("create expense"): the expense is linked back to that file
  pages?: number;           // photographed page by page: the pages of its PDF (FTA Decision 4/2026 Art. 2)
};
```

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| GET | `/api/companies/:cid/documents` | – | `DocumentItem[]` newest first |
| POST | `/api/companies/:cid/documents` | `{filename, file: dataUrl}` or `{filename, pages: dataUrl[]}` | `201 DocumentItem` (png, jpeg, webp, pdf; max 5 MiB; accountant+). `pages`: photos of the pages of one paper document (png, jpeg or webp, each at most 5 MiB, at most 30, together within the 8 MiB request), assembled in that order into one PDF named after the first (`.pdf`) with `pages` set; `422 pages.N: invalid_image \| image_too_large`, `pages: too_long`, `file: invalid` (both sent) |
| GET | `/api/companies/:cid/documents/:id` | – | `DocumentItem` |
| GET | `/api/companies/:cid/documents/:id/file` | – | file bytes |
| POST | `/api/companies/:cid/documents/:id/parse` | – | `DocumentItem` (AI; `409 ai_not_configured`; on AI failure the item has `status: "failed"` and `error`) |
| PUT | `/api/companies/:cid/documents/:id/parsed` | `{raw, engine: "ocr" \| "gemini-nano"}` | `DocumentItem`: stores a result read **on the user's device**; `raw` has the same shape as the AI output and is re-validated |
| POST | `/api/companies/:cid/documents/:id/convert` | `{expense: ExpenseInput}` | `{document, expense}`: creates the expense and marks the document converted together. Applies the usual purchase defaults and required dimensions (`422 expense.dims` or `expense.lines.N.dims`). A second conversion gets `409 conflict` and creates nothing, unless the purchase was deleted: then the document can be converted again, or that purchase restored while no other living one was made from it (`409 document_used`) |
| DELETE | `/api/companies/:cid/documents/:id` | – | `204` (to trash) |

## Import and export

| Method | Path | Body | Who | Response |
| ------ | ---- | ---- | --- | -------- |
| POST | `/api/companies/:cid/export` | `{password}` | admin+ | Legacy JSON export (`format: "fiscenvo/backup"`, `version: 1`), superseded by the [full backup](#full-backup) and no longer offered in the app: profile, tax settings, customers, invoices (with snapshots), expenses and the other modules' documents; no files. Session only |
| GET | `/api/companies/:cid/export/customers.csv` \| `invoices.csv` \| `expenses.csv` | – | accountant+ | CSV download (UTF-8 with BOM for Excel). Purchases include `exchange_rate`, `supply_date`, `customs`, `permit_no` and a single-line bill's separate `import_value`, and what is owed: `due_date` (empty when paid when bought), `paid` in the purchase's currency (money that moved; retention held back is not paid), `paid_at`, the last payment's day, `paid_rate`, AED per unit of a foreign currency when paid (of several payments, what makes their AED), `payment_method` (`mixed`: several) and `applied`, what an advance, a credit note, a loan or a cheque not cashed yet settled of a bill. `received_on`, `vat_date` and `attribution` place its input VAT. `treatment: mixed` (lines of different VAT) and `customs: released` are refused by the import. Customers include `legal_name_ar` and `foreign_tax_id`. One summary row per document. Use full backup to retain individual lines. |
| POST | `/api/companies/:cid/import/customers` | `{rows: CustomerInput[], dry_run?: boolean}` | accountant+ | `ImportResult`. A row with the TRN or the name of an existing customer is skipped; two of one name with different TRNs, or different tax numbers abroad (`foreign_tax_id` with its country), are two; the check and the insert hold the company, so the same file imported twice at once adds each customer once. The credit limit and hold are taken from owners and admins only, here and for a customer typed in |
| POST | `/api/companies/:cid/import/expenses` | `{rows: ExpenseInput[], dry_run?: boolean, allow_duplicates?: number[]}` | accountant+ | `ImportResult`. A foreign-currency row without `exchange_rate` takes the Central Bank's rate of its date of supply, as a purchase typed in does; `rates` lists them (`{row, currency, rate, date}`), and a row for which none is published stays an error (`exchange_rate: required`). A row whose supplier document is already recorded (pending and rejected purchases too) or is on an earlier row of the file, on any date (the rule of [manual entry](#expenses-purchases-input-vat)), or that has no number and the supplier, date, amounts, currency and description of another, is listed in `duplicates` and not created unless its index is in `allow_duplicates` (the user confirmed it is another document). The check and the insert run under the lock manual entry takes, so a purchase typed in at the same moment is seen by one or the other. With expense approvals on, rows follow the same rule as a manual entry: they may be created `pending` (out of the books until approved). A row takes the fields of the form only: what the server writes (`supply_check`, `late_recovery`, `voucher`, `fx_source`, links and marks) is dropped, and `paid_account` counts only for a cash float. Its `payments` are checked as `POST /expenses/:id/payments` checks one (errors `payments.N.<field>`; no `rate` on an AED bill, the day's rate when a foreign one has none), and a row that waits for approval cannot have any (`payments: not_posted`). Instead of `payments` a row may say what its document has been paid: `paid`, or `open`, what is still owed, with `paid_at`, `paid_rate` and `payment_method`; or `owed` (boolean) when the file says neither. The payment is worked out against the document's total, all its lines and the VAT left out included (`open` or `paid: out_of_range`; `payment_method: invalid`). `applied` lists the bills whose row has an `applied` amount (`{row, amount, currency}`): they owe it here until an advance or credit note is applied |
| POST | `/api/companies/:cid/import/backup` | `{backup: object, dry_run?: boolean}` | admin+ | Restores a JSON backup made by an earlier version (`version: 1`): `ImportResult` (customers, invoices, expenses), merged with duplicates skipped. Drafts require their source UUID in `id`, which is matched even after issue. Valid purchases with the same supplier document on different dates can both come back. A duplicate is skipped only for an expense already in the company with the same supplier, kind, number and date (without a number: the same amounts, currency and description), each matched once. Purchase matching and insertion share the manual entry lock, so concurrent merges record the purchase only once. Pending, rejected and expected purchases remain unposted. Purchases with a supplier write-off notice, an applied advance or credit, a set-off, a loan or a retention payment require a full backup (`bad_debt_notice` or `payments` field with `full_backup_required`). An unrecognised purchase approval or an invalid money payment returns a row error (`invalid`). Applied sales credits and credit notes keep pointing at their restored documents. Issued documents keep their recorded VAT dates, credit-note values and allocations to margin lots. A restored margin sale links to its restored or matched purchase. A dispatch of Excise goods in a filed Excise period is refused (`stock_release_date: period_locked`), even when the invoice date is open. An issued document whose customer was deleted (deleted customers are not in the file) comes back with its frozen buyer and no customer link. Refused rows: a kind that differs from the document's (`kind: invalid`), payments on a draft or malformed (`payments: invalid`) or dated in a filed VAT period or closed books (`payments: period_locked`). A pending online refund against a credit note blocks the whole merge or preview (`422 pending_backup_refund`). Session only |

```ts
type ImportResult = {
  dry_run: boolean;
  created: { customers?: number; invoices?: number; expenses?: number };
  skipped: number;                                        // duplicates: same TRN or name (customers); expenses: a supplier document already recorded or on an earlier row and not confirmed (`duplicates`), or without a number the same amounts, currency, description and date; backup restore: an expense already present (same supplier, number and date); same number (issued invoices) or source id (drafts)
  duplicates?: { row: number; date?: string; of_row?: number }[];  // expense import: possible duplicates not created, with the date of the purchase already recorded or the earlier row of the file
  errors: { section?: string; row: number; fields: Record<string, string> }[];  // row = 0-based index into `rows`; rows with errors are not created
};
```

Up to 5,000 rows per request. CSV files from other apps (Zoho Books, QuickBooks, Xero, any spreadsheet)
are parsed **in the browser**, mapped to these inputs and sent as rows. Of customers and purchases:

- "-", "N/A" and "none" are empty cells.
- A tax number of a customer abroad goes to `foreign_tax_id` as typed and one of a supplier abroad is left out, unless it is a
  UAE TRN. Without a country column a number that starts with its country (`LU26888617`) says it. A number of a UAE row
  that is no TRN is an error of the row.
- A purchase's category is taken when it is one of Fiscenvo's, else `other`.
- A purchase with a due date is a bill. **Amount paid**, or **Balance due** taken off the total, becomes one bank payment on
  the payment date, else on the purchase's date. A purchase with neither a due date nor what was paid is asked about once per
  file: paid on its date, or a bill due on it.

The server validates every row
exactly like a manual entry. Imported issued invoices keep their numbers, and the numbering sequence
continues after the highest imported number.

### Full backup

Every module and file of the company as encrypted zip parts, restored into a new, empty company. Format,
what is left out and the checks: [BACKUP.md](BACKUP.md). Session only (API tokens get `403
token_not_allowed`). Jobs run in the background and belong to the member who started them; poll them.

| Method | Path | Body | Who | Response |
| ------ | ---- | ---- | --- | -------- |
| GET | `/api/companies/:cid/backup` | – | admin+ | `{empty: boolean, jobs: BackupJob[]}`: whether this company may receive a restore, and this member's jobs here |
| POST | `/api/companies/:cid/backup/export` | `{password, zip_password, part_size_mb}` | admin+ | `202 BackupJob` (`kind: "export"`). `password` is the account password (`422 password: invalid`); `zip_password` encrypts the parts (12–256 characters, not a common or guessable password: `422 zip_password: too_short \| too_common`); `part_size_mb` 1–4096 (the app offers 100, 250, 500, 1000); a backup that would need more than 256 parts fails with `too_many_parts` (choose a larger part size). Audited as `data.export_started`, and as `data.exported` (`format: "full"`) once every part has arrived. `409 backup_running` while another job of the company runs (also when two requests start one at once) |
| GET | `/api/companies/:cid/backup/jobs/:id` | – | admin+ | `BackupJob` |
| GET | `/api/companies/:cid/backup/jobs/:id/parts/:n` | – | admin+ | The part (`application/zip`, named `<company>-<date>-part-01-of-NN.zip`). It can be downloaded again until it is said to have arrived: `410 part_downloaded` afterwards |
| POST | `/api/companies/:cid/backup/jobs/:id/parts/:n/received` | `{size}` | admin+ | `204`: the whole part arrived (`size`: its bytes, `422 size: invalid` when they are not the part's) and its copy here is deleted. The last part completes the backup (`data.exported`). Said again, it changes nothing |
| DELETE | `/api/companies/:cid/backup/jobs/:id` | – | admin+ | `204`; a running job stops |
| POST | `/api/companies/:cid/backup/restore` | – | owner | `201 BackupJob` (`kind: "restore"`, `status: "uploading"`); `409 backup_running` while another job of the company runs |
| POST | `/api/companies/:cid/backup/jobs/:id/chunks` | `{file, seq, data}` | owner | `204`. `file`: the uploaded file's number (1–256, any order of parts); `seq`: the chunk's position in it (0–4095); `data`: base64, at most 4 MiB decoded. `409 not_uploading` once a check or restore runs. `413 backup_too_large` when this member's restore uploads (all companies, until they expire or are deleted) already hold 4096 chunks (16 GiB); sending a chunk again replaces it |
| POST | `/api/companies/:cid/backup/jobs/:id/run` | `{password, dry_run}` | owner | `202 BackupJob`. `dry_run: true` checks everything and fills `info.summary`; `dry_run: false` (after a successful check) restores. `409 company_not_empty` when the company has records, `409 not_checked` before a check, `409 backup_running` while another job of the company runs or this one was started or changed meanwhile |

```ts
type BackupJob = {
  id: string; kind: "export" | "restore";
  status: "running" | "ready" | "uploading" | "checking" | "checked" | "restoring" | "restored" | "failed";
  created_at: string; expires_at: string;       // parts and uploads are deleted an hour after the last activity
  info: {
    // export
    tables?: number; tables_done?: number; rows?: number;
    parts?: { n: number; size: number; name: string; downloaded: boolean }[]; entries?: number; files?: number;
    // restore
    summary?: { company: string; exported_at: string; generator: string; parts: number; files: number;
                modules: Record<string, number>; tables: Record<string, number>;
                excluded: Record<"secrets" | "members" | "links" | "logs" | "transient" | "consent" | "keys", string[]>;
                plugins_skipped: number } | null;   // null if the company key was rotated since the check
    progress?: number; restored?: number;
    // failed
    error?: "wrong_password" | "missing_part" | "entry_altered" | "manifest_altered" | "not_a_backup" | "mixed_backups" | "invalid_record"
          | "unknown_part" | "newer_version" | "company_not_empty" | "key_rotated" | "too_many_parts" | "pos_pending" | "interrupted" | "internal";
    detail?: string;                              // missing part numbers, or the altered or invalid entry's name
  };
};
```

An export job fails with `pos_pending` when the snapshot has a till sale or refund still
awaiting issue. Finish that transaction at the register and start a new export.

The `empty` check excludes the main stock location generated on first use. Editing it or
adding another location makes `empty` false, even without stock movements.

Restore takes an exclusive company lock before the final emptiness check. A posting that used
the previous period locks may receive `409 period_locked`. Reload the restored books and
check the posting date before retrying.

A refused check or restore is audited as `data.import_refused` with its reason; a restore as `data.imported`
(`format: "full"`, rows and files).

### Importing a CRM (accountant for files, owner/admin for connections; session only)

Companies, people, deals, notes and tasks from another CRM, by export files mapped in the browser or by
the other app's API ([CRM-IMPORT.md](CRM-IMPORT.md)). API tokens and messenger sessions get `403`.

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| POST | `/api/companies/:cid/crm/deals/:id/document` | `{kind: "quote" \| "invoice", updated_at, currency, exchange_rate?}` | `{deal, document: {kind, id}}`. Use the saved deal's timestamp and currency. `409 deal_changed` on stale input, `422 currency: required\|invalid`, `422 updated_at: required` |
| GET | `/api/companies/:cid/crm/import` | – | `{apis, unscoped: {app: records}, redirect_uri, current: {id, source, status} \| null, imported: {app: records}}` |
| POST | `/api/companies/:cid/crm/import` | `{source, namespace, bundle, source_currency?, stages?, owners?, adopt_legacy?, dry_run?}` or `{job, source_currency?, stages?, owners?, adopt_legacy?, dry_run?}` | `{dry_run: true, report}` / `{dry_run: false, result: counts}`. Salesforce requires `source_currency` when `report.missing_currency > 0`. `409 busy`, `409 import_not_ready` |
| POST | `…/crm/import/connect` | `{source: "hubspot"\|"pipedrive"\|"freshsales"\|"bitrix24"\|"kommo"\|"salesforce", token?, host?, client_id?, client_secret?, sandbox?}` | `201 {id, status, authorize_url}` (Salesforce only); reading continues in the background. `422` per field; 20 per company per hour |
| POST | `…/crm/import/jobs/:id/callback` | `{state, code?, error?}` | `{id, status: "fetching"}`; `409 invalid_state`, `409 access_denied`, `502 source_error` |
| GET / DELETE | `…/crm/import/jobs/:id` | – | `{id, source, status, error, counts, result}` / `204` |

File imports require a stable account `namespace` (1–200 characters). Connections use the remote
account. If `unscoped` contains this app, pass `adopt_legacy` to link (true) or isolate (false)
the company's earlier imports from this app. The bundle, report and counts are described in [CRM-IMPORT.md](CRM-IMPORT.md#api). Imported deals,
notes and tasks carry `source` (`"<app>:<kind>:<id>"`).

### Moving from another app (owner/admin, session only)

A whole company at a cut-over date: chart of accounts, opening balances, customers, items, open
documents and an archive of settled ones ([MIGRATION.md](MIGRATION.md)). API tokens and messenger
sessions get `403`.

The first opening fixes the company's cut-over, even without open documents. A different date or
second trial balance appears in `report.blocking` and returns `409 cannot_import` on import.
Spreadsheet open items use the same date (`409 cutover_fixed` on a mismatch).

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| GET | `/api/companies/:cid/migrate` | – | `{sources: {zoho, qbo, xero, tally}: boolean, zoho_dcs: string[], redirect_uri, current: {id, source, status} \| null, archived: number}` |
| GET | `/api/companies/:cid/migrate/apps` | – | `{redirect_uri, apps: {zoho, qbo, xero}: {own, client_id, has_secret, instance}}`: the company's own OAuth apps, never a secret |
| PUT | `/api/companies/:cid/migrate/apps/:source` | `{client_id, client_secret?}` | Same. `client_secret` write-only, kept for the same client ID. `422 client_id \| client_secret: required \| invalid`; `404` for another source |
| DELETE | `/api/companies/:cid/migrate/apps/:source` | – | `204`; back to the operator's app |
| POST | `/api/companies/:cid/migrate` | `{source: "zoho"\|"qbo"\|"xero"\|"tally", cutover, zoho_dc?, sandbox?}` | `{id, authorize_url}` (`null` for Tally). Replaces an earlier unfinished move. `422` `source: not_configured`, `cutover: in_future`; 20 per company per hour |
| POST | `…/migrate/:id/callback` | `{state, code?, error?, realm_id?, accounts_server?}` | `{id, status: "fetching"}`; reading continues in the background. `409 invalid_state` (wrong, used or expired state, another user), `409 access_denied`, `502 source_error` |
| POST | `…/migrate/:id/tally` | `{xml}` | `MoveStatus`; `422 xml: invalid` |
| GET / DELETE | `…/migrate/:id` | – | `MoveStatus` / `204` |
| POST | `…/migrate/:id/import` | `{dry_run?, accounts?: {source_id: code \| "new"}, taxes?: {label: "S"\|"Z"\|"E"\|"O"}}` | dry run: `{dry_run: true, report}`; otherwise `{dry_run: false, result: counts}`; `409 cannot_import` while the report has blocking problems, `409 not_ready` before the data is read, `409 chart_changed` when an account added meanwhile holds a code the import planned for a new account (run it again) |
| GET | `/api/companies/:cid/archive?q=&from=&to=` | – | Settled documents from the old app, newest first, up to 200; `q` searches all of them by number or name: `[{id, source, kind, number, date, contact, currency, total, tax, balance, status, lines}]` |

```ts
type MoveStatus = {
  id: string; source: string; cutover: string;
  status: "connecting" | "upload" | "fetching" | "ready" | "done" | "failed";
  error: string | null; connected: boolean;              // connected: tokens are held right now
  result: Counts | null;                                 // after the import
  report?: Report;                                       // when ready: the dry run with the suggested mapping
};
type Report = {
  organisation: string; cutover: string;
  accounts: { id: string; code: string | null; name: string; kind: string; balance: string; suggested: string; target: string }[];
  taxes: { label: string; rate: string; suggested: string; target: string }[];
  chart: { code: string; name: string; type: string }[];  // targets to choose from
  counts: Counts;
  checks: { debits: string; credits: string;
            receivables: { trial_balance: string; documents: string }; payables: { trial_balance: string; documents: string } };
  problems: { code: string; [k: string]: unknown }[];     // warnings
  blocking: string[];                                     // must be fixed before importing
};
type Counts = { accounts_new: number; journal_lines: number; customers_new: number; items_new: number;
  invoices: { count: number; amount: string }; credit_notes: …; bills: …; vendor_credits: …;
  archived: number; after_cutover: number; skipped: number; already_imported: number };
```

---

# Online payments, AI agent

## Online payments (Stripe)

`GET /api/companies/:cid/bank/accounts` includes Stripe `comparison` with the observation date, currency,
provider, book, difference and ok flag. Values are omitted without a reading. The period checklist uses
`stripe_balance`. Add `?payouts=<clearing account UUID>` for a statement CSV (accountant, Bank and Sales).
Balance sync needs Balance read permission for the optional observation. See [BANK.md](BANK.md).

Customers pay an issued invoice by card, Apple Pay or Google Pay on a Stripe-hosted checkout. Paid sessions
are recorded on the invoice **automatically** whenever a member opens the invoice, the invoice list or the
dashboard, or the customer comes back to the pay page. No webhooks are needed: the Stripe key is encrypted
with the company key.

**On demand (with `PLUGIN_KEY`).** Where the operator set `PLUGIN_KEY` ([OPERATIONS.md](OPERATIONS.md)),
saving Stripe as the provider (an owner or admin, in their own session) makes a grant like a payment
plugin's background grant: a token of kind `plugin` with the company key sealed to it, its secret wrapped
under `PLUGIN_KEY` (`stripe_grants`). The invoice then carries Fiscenvo's lasting pay link,
`<public url>/pay/<company id>/<invoice>/<token>`, and nothing is made at Stripe until the customer clicks
*Pay*. Each click opens the company through that grant, first **expires** the invoice's earlier Checkout
Sessions that may still be open (`POST /v1/checkout/sessions/:id/expire`), then records what was paid,
and opens a fresh Checkout Session (`mode=payment`, the amount due computed on the server,
`client_reference_id` and `metadata[invoice_id]` = the invoice, open for an hour, back to the pay page with
`?result=success|cancel`). Sessions take cards only (`payment_method_types[]=card`, which includes Apple Pay
and Google Pay): a delayed method such as a bank debit completes a session before it is paid, and the next
click could then let a second payment through. A declined card therefore never blocks the next attempt,
and two paid sessions never coexist. A manual payment that changes the amount due expires the open session at once. Switching
Stripe off (or the granting member leaving, or a replaced `PLUGIN_KEY`) deletes the grant (the company key
rotates) and the pay links answer `404`; an owner or admin saving Stripe again makes a new grant.
**Without `PLUGIN_KEY`** it falls back to a Stripe **Payment Link** limited to one completed session; there,
a declined card can hold that one session for up to a day (Stripe keeps it open), so create a new link if
a customer reports the link no longer accepts payments. A fixed link (this one, or a plugin's) is offered to customers
only while its amount is what the invoice asks for; it is retired when a payment, a credit or a release of retention
changes that, for a release dated later in the first automation run of its day.

`GET/PUT /api/companies/:cid/payment-settings` (PUT admin+):
`{ provider: "none" | "stripe", secret_key?: string, has_secret_key: boolean, mode: "test" | "live" | null,
on_demand: boolean }`. A new key is tried first (`GET /v1/prices?limit=1`): Stripe refusing it is
`422 stripe_key_rejected` with Stripe's own message. Use a **restricted key** with read access to Prices,
write access to Checkout Sessions (and to Prices and Payment Links without `PLUGIN_KEY`), and write access
to Refunds to refund card payments; read access to Balance transactions for the Stripe clearing account
(docs/BANK.md "Payment providers"). From that account's switch date the receipts and refunds are booked to it
(`Payment.account`) instead of 1010. `mode` is derived from the key prefix (`sk_test_`/`rk_test_` = test).

```ts
type OnlinePayment = {
  provider: "stripe" | `plugin:${string}`; url: string; amount: string; currency: string;
  active: boolean; created_at: string; last_checked_at?: string;
  // An on-demand payment plugin (docs/PLUGINS.md): `url` is Fiscenvo's lasting pay link
  // (`<public url>/pay/<install>/<invoice>/<token>`); link_id, session_url, session_at and amount are
  // those of the last session a customer's click opened ("" / null before the first).
  on_demand?: boolean; token?: string; link_id?: string; session_url?: string; session_at?: string | null;
  last_error?: string | null; // why the last check of its links failed (shown to staff), until one succeeds
};
// Invoice gains: online_payment?: OnlinePayment
//                online_refunds?: OnlineRefund[]  (refunds of its online payments, see below; a credit note's
//                                                  GET and refunds answers list its own)
//                overpaid: string  (credit remaining after completed overpayment refunds)
//                sanctions_hold: true  (GET one, only when so: its customer is on hold, COMPLIANCE.md "What a hold stops";
//                creating a payment link or a refund then answers 409 sanctions_hold)
// totals.paid is net of completed overpayment refunds. A returned cheque can therefore reopen the invoice.
// Customer (GET) gains: overpaid: { invoice_id, number, currency, amount }[]
type OnlineRefund = { id: string /* refund_id */; credit_note_id: string | null /* null: an overpayment */;
  date?: string | null /* an overpayment refunded: booked on the invoice on this date */;
  rate?: string /* AED per unit at refund, defaulting to the document rate */;
  payment_id: string; provider: string;
  payment_reference: string; amount: string; status: "pending" | "refunded" | "failed";
  reference: string | null /* the provider's */; message: string | null; created_at: string;
  recorded: string | null /* the refund entry on the credit note */;
  note?: string | null /* closed by an owner or admin: their note */;
  returned_at?: string /* confirmed before, then reported as failed: the money is back in the provider's balance */;
  reverses?: string /* the returned refund this entry takes back, with a negative amount */;
  rate_missing?: string /* as on a payment */ };
// Payment gains: online?: boolean   (method "54" = card; reference = Stripe payment intent id; dated when it was
//                                   paid, or on the first open day after the closed books it was paid in; when a
//                                   bad debt was written off on the invoice, after a filed VAT period too)
//               account?: string   (the ledger code of the bank account a bank reconciliation recorded it from)
//               provider?: string  ("stripe" | `plugin:${string}`: who reported it; null on manual payments
//                                   and on online ones recorded before it was kept)
```

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| POST | `/api/companies/:cid/invoices/:id/payment-link` | `{ provider?: "<plugin install id>" }` (optional; empty or `{}` = Stripe) | `Invoice` with an active `online_payment` for the current amount due (accountant+; issued invoices with `due > 0`; a previous link is first synced, then deactivated, so `409 nothing_due` when it was already paid). `409 payments_not_configured` when Stripe is not set up; `409 currency_unsupported` for a currency Stripe counts without decimals (JPY, KRW…); a plugin that is not a runnable payment provider: `422 provider: invalid` or `409 provider_unavailable`. |
| DELETE | `/api/companies/:cid/invoices/:id/payment-link` | – | `Invoice` (link deactivated) |
| POST | `/api/companies/:cid/payments/sync` | – | `{ recorded: number }`: checks every invoice with an active link, and pending refunds (the client calls this when it opens the invoice list or the dashboard). `{ recorded: 0, skipped: "restored" }`, with no provider asked, while a restored company's automatic work is paused |
| POST | `/api/companies/:cid/payments/balance-sync` | – | accountant; bank, sales and purchases areas: reads Stripe's balance transactions into the Stripe clearing account (docs/BANK.md "Payment providers"): `{ imported, duplicates, skipped, fees, disputes, balance, matched }`, or `{ skipped: "not_configured" }` without Stripe or a Stripe clearing account. `fees` counts new purchases, excluding matches restored after reset. An earlier opening date triggers a replay from that date. Needs the restricted key's *Balance transactions: read* |
| POST | `/api/companies/:cid/invoices/:id/refunds` | `{ payment_id, amount, refund_id? }` on an issued credit note, or on an overpaid invoice | On a credit note (`Invoice` with its `online_refunds`): refunds `amount` of the online payment `payment_id` of the invoice it corrects through the provider that took it. On an issued invoice: refunds what was paid beyond its total (`overpaid`) to one of its online payments, **without a credit note** (no sales or VAT change; ledger: Dr receivables / Cr bank on the day it is confirmed). Accountant+, API tokens need the `full` scope. `422 payment_id: invalid` (not an online payment of that invoice), `422 amount: out_of_range` (not above zero or more than two decimals), `422 refund_exceeds` (more than that payment took less its other refunds, or than the credit left — on the credit note, or overpaid — less pending refunds; the message names the most that can still be refunded), `422 refund_id: invalid` (another document's); `409 conflict` (not an issued invoice or a credit note for one), `409 currency_mismatch` (the credit note and the invoice in different currencies), `409 busy` (another refund of the invoice is being made), `409 refund_unavailable` (the plugin lacks `payments.refund`, or a Stripe payment without a payment intent), `409 payments_not_configured`. `refund_id` (a UUID, new by default) makes it idempotent: the same again refunds nothing more and asks about a pending one. |
| POST | `/api/companies/:cid/invoices/:id/refunds/:refund/resolve` | `{ outcome: "refunded" \| "not_refunded", reference?, date?, note }` | The credit note (as above). Closes a refund that stayed `pending` for a day, after checking the provider's dashboard: `refunded` records it like a confirmed refund with the provider's `reference` (1–200 characters) and `date` (from the day it was asked for to today, after any import cut-over); `not_refunded` fails it, freeing the credit it held. `note` (1–500 characters, kept encrypted with the refund) is required. Owner or admin; API tokens need the `full` scope. `409 too_early` (asked for less than a day ago), `409 period_locked` (`date` in closed books), `409 not_pending`, `409 busy`, `404` (not this credit note's refund); `422 outcome \| reference \| date \| note`. Either way the refund id is spent: it is never asked about again. Audit `payments.refund_resolved` with the ids and the outcome. |
| POST | `/api/companies/:cid/invoices/:id/refunds/:refund/reverse` | – | The credit note or invoice (as above). Takes a refund the provider sent back (`returned_at`) out of the books: a second entry with the negative amount, at the rate it was booked with, dated today or on the first open day; the customer's credit is open again and can be refunded once more. Asking twice changes nothing. Owner or admin; API tokens need the `full` scope. `409 not_returned`, `409 busy`, `404`. Audit `payments.refund_reversed` |
| GET | `/api/pay/:install/:invoice/:token` | public | An on-demand provider's pay page (`install`: a plugin's install, or the company for Stripe): `{ seller, number, currency, total, due, provider }` (`provider`: the plugin's name, or `Stripe`), after checking (and capturing) what the customer paid. `404 not_found` for any link that is not the invoice's active on-demand link, or when the plugin (or Stripe) lost its grant |
| POST | `/api/pay/:install/:invoice/:token` | public, `{ lang?: "en" \| "ar" }` | `{ url }`: the provider's payment page for the amount due now (computed here, never taken from the request). `409 nothing_due`; `409 busy` while another click on the same invoice is being handled; `424 payment_error` while an earlier session cannot be checked or a partial capture is unresolved; `502 provider_failed` |

Creating the link of an on-demand plugin calls nothing at the provider: it needs the plugin's background
grant (`409 background_required`). The public pay page is limited to 60 requests an hour per address and
10 new sessions an hour per invoice; a click within 10 minutes of a plugin's last session, for the same
amount, gets that session again (Stripe's is expired and replaced on every click, as above). See
[PLUGINS.md](PLUGINS.md#on-demand-payment-providers).

**Refunds to the original payment.** The refund is stored `pending` before the provider is asked (Stripe:
`POST /v1/refunds` with `metadata[fiscenvo_refund]` = the refund id and the `Idempotency-Key`
`fiscenvo-refund-<refund id>`, or a plugin's `payment_refund` as described in [PLUGINS.md](PLUGINS.md#refunds-to-the-original-payment)).
Only the initial request may create a refund. Polls and repeated requests check a known provider reference.
If the answer was lost, Stripe is also checked by the metadata tag. A missing result stays pending for the
owner or admin to verify. Once the
provider confirms it (`refunded`; Stripe `succeeded`) it is recorded on the credit note as a refund (method
`54`, `online: true`, the provider's refund id as reference, today's UAE date, or, when the books are
closed over today, the first day after them: the refund happened and is recorded, and closed books
keep their payments) in the same write; a pending
one is asked again when the credit note, its invoice or the list is opened (at most once a minute per
refund), and `failed` (Stripe `failed`/`canceled`, or Stripe refusing the request: `424 payment_refused`
inside) records nothing. A card refund Stripe confirmed can still come back (a closed card): for 45 days it is asked about
once a day on the same visits, and a `failed` marks the refund `returned_at`, is audited as `payments.refund_returned` and
emailed to the owners and admins. The books stay as they are until one of them reverses the recorded refund (below
`resolve`), because only a person knows whether the customer was paid another way. While a refund is pending its amount stays held: recording a refund or applying
credit on the credit note cannot use it. Audit: `payments.refund_started`, `payments.refund_recorded`,
`payments.refund_failed` (identifiers only). Stripe errors are `424 payment_error`, or `424
payment_refused` when Stripe refused the request (a 400 or 402: nothing was made).

`GET /api/companies/:cid/invoices/:id` also syncs that invoice's link, at most once a minute. Recording a
manual payment deactivates a link whose amount no longer matches the amount due. A replaced plugin link is monitored for at least 24 hours and until the provider reports a final status. A replaced or deactivated
Stripe link is still synced for 24 hours (a Checkout session opened on it can still be paid) and until one check
that started after that window succeeds; while such a link cannot be checked, creating a new link fails
with `424 payment_error`. A replaced link Stripe no longer knows (another account or mode since) is no
longer checked: it is written to the audit log as `payments.link_unreadable` for manual reconciliation.
Each Stripe payment is recorded once, by its payment intent id, dated (UAE time) when its charge was made
(the session's creation when Stripe gives no charge). An active link Stripe cannot read fails the
sync (and a new link), after what the other links reported was recorded; why a check failed is kept as
`online_payment.last_error` and shown to staff until a check succeeds. A receipt before the tax point
also leaves an explanation here. Sync checks the original charge date before applying a closed-period
posting date, keeps the link for reconciliation and still records valid payments from other links.
Stripe counts BHD, JOD, KWD, OMR and TND in
thousandths and those amounts are converted accordingly (stored at the invoice's two decimals); zero-decimal
currencies (JPY, KRW…) are refused (`409 currency_unsupported`). A Stripe payment above what is still due
(a link paid after a manual payment) is recorded — the money is in the bank — and the excess shows as
`overpaid` on the invoice and the customer, is audited as `payments.overpaid` and emailed to owners and
admins; *Refund overpayment* on the invoice gives it back to the card (above). A
payment plugin's link is synced through its `payment_status` and each payment it reports is recorded once by
provider and its reference (two providers may use the same reference; a payment without a provider, such
as a manual one, is the same receipt only with the same reference and amount), never more than is due (a larger one is written to the
audit log as `payments.overpayment_skipped`; a date before the invoice's issue date, after today or on or
before an import cut-over is logged as `payments.misdated_skipped`). A `paid` answer that
cannot be recorded as it is (no or another currency, a bad amount, date or reference) leaves the link
unchecked, so a new link fails with `424 payment_error` until it is fixed. Each link, active or replaced, is checked
with the provider that made it; a payment plugin or Stripe switched off does not block a new link (its links
are checked again once it is back).

## AI agent (chat)

A floating chat button on every company page opens the assistant. It uses the company's AI provider
(Settings → AI assistant, consent required) and can **read data** and **prepare work**. Each chat
belongs to the user who started it, is encrypted with the company key, and is **deleted automatically
90 days after its last message**.

```ts
type ChatAction = { tool: string; ok: boolean; summary: string; link?: string }; // link: app path, e.g. /c/{cid}/invoices/{id}
// A critical action the assistant prepared: it runs only once the user confirms its card.
type PendingAction = { id: string; tool: string; summary: string; input: object; state: "pending" | "confirmed" | "cancelled" };
type ChatMessage = { role: "user" | "assistant"; text: string; at: string; actions?: ChatAction[]; pending?: PendingAction[] };
type Chat = { id: string; title: string; created_at: string; updated_at: string; expires_at: string;
              provider: string; model: string; messages: ChatMessage[] };
type ChatSummary = Pick<Chat, "id" | "title" | "updated_at" | "expires_at">;
```

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| GET | `/api/companies/:cid/chats` | – | `ChatSummary[]` (own chats, newest first) |
| POST | `/api/companies/:cid/chats` | `{message}` | `Chat`: new chat; the agent has answered |
| GET | `/api/companies/:cid/chats/:id` | – | `Chat` |
| POST | `/api/companies/:cid/chats/:id/messages` | `{message}` | `Chat` with the agent's reply appended |
| POST | `/api/companies/:cid/chats/:id/actions/:action` | `{confirm: boolean}` | `Chat`: runs or cancels a card, once (`409 already_decided`), with the member's own permissions |
| DELETE | `/api/companies/:cid/chats/:id` | – | `204` |

When the AI provider fails after the agent did or prepared something, the answer is still a `Chat`: its last message says
that the provider stopped and carries the `actions` and `pending` cards so far. A failure before that is an error, and the
message is not kept.

A message has at most 4,000 characters. Errors: `409 ai_not_configured`, `424 ai_error`, `429 rate_limited`.
Tools available to the agent:
- Read (everyone): search customers, list or open invoices, list expenses, dashboard figures, VAT return
  figures for a period, upcoming tax deadlines and the read tools of every module the member reaches.
- Write (accountant and above): what can be corrected afterwards, such as a customer, a **draft** invoice, an expense, a
  payment or a payment link.
- Critical: issuing an invoice or sending it as an e-invoice, deleting (a payment, a draft, a customer, a purchase),
  approving a tax return. By default each waits on a card for the member's *Confirm*; an admin can take these tools away
  (*Prepare only*) or let them run at once (*Act without asking*): [INTEGRATIONS.md](INTEGRATIONS.md#in-app-assistant-critical-actions).

Filing on EmaraTax stays with a person. Replies are plain text with `**bold**` and line breaks.

# Webhooks and the practice view

## Webhooks (owner and admin, browser sessions only)

Events, payloads, signatures and retries: [WEBHOOKS.md](WEBHOOKS.md).

```ts
type WebhookEndpoint = { id: string; url: string; description: string; events: string[]; active: boolean;
                         paused_reason: "failing" | "paused" | null; failures: number; created_at: string };
type WebhookDelivery = { id: string; event_id: string; type: string; state: "pending" | "delivering" | "delivered" | "failed";
                         attempts: number; last_status: number | null; last_error: string | null; duration_ms: number | null;
                         created_at: string; delivered_at: string | null; next_attempt_at: string };
```

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| GET | `/api/companies/:cid/webhooks` | – | `{enabled, events: string[], endpoints: WebhookEndpoint[]}` (`enabled` is false without `WEBHOOK_KEY`) |
| POST | `/api/companies/:cid/webhooks` | `{url, events, description?}` | `201 {endpoint, secret}`: the signing secret, shown only here |
| PUT | `/api/companies/:cid/webhooks/:id` | `{url?, events?, description?, active?}` | `WebhookEndpoint`; `active: true` resumes and clears the failure count |
| DELETE | `/api/companies/:cid/webhooks/:id` | – | `204` |
| GET | `/api/companies/:cid/webhooks/:id/deliveries` | – | `WebhookDelivery[]` (latest 50) |
| POST | `/api/companies/:cid/webhooks/:id/test` | – | `{ok, status, error, duration_ms}`: a `webhook.test` event sent now |
| POST | `/api/companies/:cid/webhooks/:id/deliveries/:did/redeliver` | – | `204`: queued again |

Errors: `409 webhooks_disabled`; `422` with `url`: `invalid_url`, `https_required`, `private_address`,
`unresolved`, `residency_blocked`, `too_many` (20 endpoints per company); `events`: `required`, `invalid`.
API tokens and messengers cannot reach these routes.

### REST hooks (Zapier, Make)

Subscriptions for automation tools ([ZAPIER-MAKE.md](ZAPIER-MAKE.md#rest-hooks-api)): an owner or admin,
through an API token with the `full` scope or a browser session. A subscription is a webhook endpoint
owned by the token that created it and deleted with it.

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| POST | `/api/companies/:cid/hooks` | `{target_url, event}` | `201 {id, target_url, event, secret}` |
| DELETE | `/api/companies/:cid/hooks/:id` | – | `204` (a token removes only its own subscriptions) |

Errors as above, with the fields named `target_url` and `event`; `403 insufficient_scope` for `read` and
`write` tokens.

## Practice view

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| GET | `/api/practice` | – | `{companies: PracticeRow[], total, truncated}` (first 200 companies) |
| POST | `/api/practice/jobs` | `{companies: uuid[], kinds: ("vat"\|"ct"\|"excise"\|"wps"\|"gpssa"\|"reconciliation"\|"close"\|"pack")[]}` | `{tasks: [{id, company_id, kind, due_date, source}]}`: one task per company and kind for the next unfiled period (accountant in each company). A second call returns the same tasks |
| GET | `/api/practice/board` | – | `{companies: [{id, name, available, tasks?}]}`: the practice tasks, each company read with that membership's key (`available: false` without a key) |
| POST | `/api/practice/template-copy` | `{from, to, parts: ("accounts"\|"fields"\|"rules"\|"folders"\|"packs")[]}` | `{copied}` copies onto the target and re-seals with its key (admin of both, audited in both). Each part needs its own area in both companies, as its routes do: `accounts` accounting, `folders` files, `fields` and `rules` settings, `packs` every area (`403 area_restricted`, nothing copied). Folders closed to the member are left out, and so is what would go below a folder closed to them in the target. The copy skips existing account codes including bank and card accounts, and existing custom fields. Restore a trashed destination folder before copying new subfolders into it (`409 folder_in_trash`). [Field edits](CUSTOMIZATION.md#custom-fields) require the current `updated_at` after a merge. Copied rules arrive switched off |
| POST | `/api/practice/requests` | `{companies: uuid[], title, message?, name?, email?}` | `{requests: [{company_id, id}]}`: the same document request in each company (admin of each), as `POST /files/requests` |

```ts
type Due = { period_start: string; due_date: string; days_left: number; status: string; state: string } | null;
type PracticeRow = { id: string; name: string; role: Role; available: boolean; // false: key not granted yet
  ai_enabled?: boolean; receivable?: string; overdue?: string; overdue_count?: number; draft_count?: number;
  tax_configured?: boolean; vat?: Due; ct?: Due; excise?: Due; // the next unfiled period of each
  wps?: { due_date: string }; // the 1st, Ministerial Resolution 340/2026
  gpssa?: { due_date: string }; // the 15th, the pension fund's usual employer date, not a statute
  notices?: unknown[]; approvals?: number; // expenses waiting for a decision (owners and admins; 0 for others)
  last_bank_import?: string | null };
```

Only the signed-in person's own memberships, each read with their own keys. Browser sessions only
(`403` for API tokens and messengers). Registers, review, AML, sanctions and UAE PASS are in
[COMPLIANCE.md](COMPLIANCE.md).
