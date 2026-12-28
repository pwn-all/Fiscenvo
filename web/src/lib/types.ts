// Mirrors docs/API.md. Keep in sync with the backend contract.
import type { ForeignSource, InterestCap, IpAsset, LossTransfer, Participation, ParticipationIncome, Party, QfzpResult, QfzpRule, QfzpSchedule, RdClaim, RdFigures, TpSchedule } from './ct.ts';
import type { ExciseFigures } from './excise.ts';
import type { Area, Level } from './access.ts';
import type { LotLine } from './items.ts';
import type { Reversal } from './ledger.ts';

export type Role = 'owner' | 'admin' | 'accountant' | 'viewer' | 'cashier' | 'employee';
export type Emirate = 'AUH' | 'DXB' | 'SHJ' | 'AJM' | 'UAQ' | 'RAK' | 'FUJ';
export type LegalIdType = 'TL' | 'EID' | 'PAS' | 'CD';
/** `N`: every line of a profit margin scheme invoice (set by the server; not a catalogue category). */
export type TaxCategory = 'S' | 'Z' | 'E' | 'O' | 'AE' | 'N';
export type ItemType = 'G' | 'S' | 'B';

export const EMIRATES: Emirate[] = ['AUH', 'DXB', 'SHJ', 'AJM', 'UAQ', 'RAK', 'FUJ'];
export const LEGAL_ID_TYPES: LegalIdType[] = ['TL', 'EID', 'PAS', 'CD'];
export const LEGAL_FORMS = [
	'llc',
	'sole_establishment',
	'civil_company',
	'free_zone_company',
	'free_zone_establishment',
	'branch',
	'pjsc',
	'private_jsc',
	'partnership',
	'other'
] as const;
export type LegalForm = (typeof LEGAL_FORMS)[number];
export const TAX_CATEGORIES: TaxCategory[] = ['S', 'Z', 'E', 'O', 'AE'];
export const ITEM_TYPES: ItemType[] = ['G', 'S', 'B'];
/** UN/ECE Rec 20 and Rec 21 units the editors offer (the server takes any code of those lists, items.rs UNIT_CODES). */
export const UNIT_CODES = [
	'H87',
	'C62',
	'HUR',
	'DAY',
	'MON',
	'KGM',
	'MTR',
	'LTR',
	'E48',
	'MIN',
	'WEE',
	'ANN',
	'GRM',
	'TNE',
	'CMT',
	'MMT',
	'KMT',
	'MTK',
	'MTQ',
	'MLT',
	'KWH',
	'SET',
	'PR',
	'DZN',
	'XBX',
	'XCT',
	'XPK',
	'XBG',
	'XPX',
	'LS'
] as const;
export const EXEMPTION_CODES = ['DL8.46.1', 'DL8.46.2', 'DL8.46.3', 'DL8.46.4'] as const;
export const RC_GOODS_TYPES = [
	'DL8.48.3.1',
	'DL8.48.3.2',
	'DL8.48.3.3',
	'DL8.48.8.1',
	'DL8.48.8.2',
	'DL8.48.8.3'
] as const;
/** The Incoterms 2020 rules (BTAE-22). */
export const INCOTERMS = ['EXW', 'FCA', 'CPT', 'CIP', 'DAP', 'DPU', 'DDP', 'FAS', 'FOB', 'CFR', 'CIF'] as const;
export const CREDIT_REASONS = ['DL8.61.1.A', 'DL8.61.1.B', 'DL8.61.1.C', 'DL8.61.1.D', 'DL8.61.1.E', 'VD'] as const;
export type CreditReason = (typeof CREDIT_REASONS)[number];
/** Art. 61(1) cases that raise the tax on a supply: a debit note (an additional tax invoice, Art. 62(1)). */
export const DEBIT_REASONS = ['DL8.61.1.B', 'DL8.61.1.C', 'DL8.61.1.E'] as const;
/** The UAE payment means (PINT AE UNCL 4461 list), most used first; 1 is a deemed supply's (nothing is paid). */
export const PAYMENT_MEANS = ['30', '20', '10', '54', '55', '68', '49', '21', '1'] as const;
export type PaymentMeans = (typeof PAYMENT_MEANS)[number];
export const CURRENCIES = ['AED', 'USD', 'EUR', 'GBP', 'SAR', 'INR', 'CNY', 'OMR', 'QAR', 'KWD', 'BHD'];
// BTAE-02 flag positions 1..8
export const TX_FLAGS = [
	'free_zone',
	'deemed_supply',
	'margin_scheme',
	'summary',
	'continuous',
	'disclosed_agent',
	'ecommerce',
	'export'
] as const;

export type User = {
	id: string;
	name: string;
	email: string;
	totp_enabled: boolean;
	email_verified?: boolean;
	passkeys?: number;
	/** This session proved a second factor; without it only the MFA setup page works. */
	mfa?: boolean;
	/** An owner or admin asked for a new password: until it is changed only /password works. */
	password_change_required?: boolean;
};
export type CompanyRef = { id: string; name: string; role: Role; has_logo: boolean; has_key: boolean; ai_enabled: boolean };
export type Me = { user: User; companies: CompanyRef[]; features?: { email: boolean } };
export type Session = {
	id: string;
	created_at: string;
	last_seen_at: string;
	ip: string;
	user_agent: string;
	current: boolean;
};

export type Address = {
	street: string;
	building?: string;
	additional?: string;
	city: string;
	emirate?: Emirate;
	region?: string; // state/province, required when country != AE
	po_box?: string;
	postal_code?: string;
	country: string;
};

export type CompanyProfile = {
	legal_name: string;
	legal_name_ar?: string;
	trade_name?: string;
	legal_form: LegalForm;
	legal_id_type: LegalIdType;
	legal_id: string;
	legal_id_authority?: string;
	passport_country?: string;
	licence_expiry?: string;
	vat_registered: boolean;
	vat_expected_on?: string;
	trn?: string;
	tin?: string;
	ct_trn?: string;
	lei?: string;
	duns?: string;
	address: Address;
	phone?: string;
	email?: string;
	website?: string;
	invoice_prefix: string;
	credit_note_prefix: string;
	payment_terms_days: number;
	bank?: { bank_name?: string; account_name?: string; iban?: string; swift?: string };
	invoice_footer?: string;
	/** Print the total in words (English and Arabic) on invoices, notes, quotes and orders (docs/SALES.md). */
	amount_in_words?: boolean;
	/** Show AED amounts with the UAE Dirham sign instead of "AED" (in the app and on PDFs; e-invoices keep AED). */
	dirham_sign?: boolean;
	brand_color?: string;
	/** Tax agency (TAN) and tax agent (TAAN) filing for the company: the head of the FTA Audit File. */
	tax_agency_name?: string;
	tan?: string;
	tax_agent_name?: string;
	taan?: string;
	/** A member of a VAT Tax Group: the TRN is the group's, the TIN the company's own (its Corporate Tax TRN's). */
	vat_group?: boolean;
	/** The VAT designated zone its establishment is in, as the FTA's list names it; unset: the mainland. */
	designated_zone?: string;
	/** E-invoices give a line of several batches one line per batch, each with its batch number (BTAE-24). */
	einvoice_batch_lines?: boolean;
};

export type Company = {
	id: string;
	role: Role;
	key_version: number;
	created_at: string;
	profile: CompanyProfile;
	profile_version: string;
	/** What this member reaches in each area (owners: everything). Missing in a till's offline copy. */
	access?: Partial<Record<Area, Level>>;
	/** This member clocks in as one of the company's employees (docs/ATTENDANCE.md). */
	clocks?: boolean;
	/** This member is an auditor: they read, the audit log included, and change nothing. */
	auditor?: boolean;
	/** Payroll is left out of the books this member sees (no grant of payroll totals): their reports say so. */
	payroll_hidden?: boolean;
	/** Restored from a backup: nothing is sent or issued on its own until an owner or admin resumes it. */
	automation_paused?: boolean;
};

export type Customer = {
	/** Tracking dimension values its invoice lines take by default (B115). */
	dims?: Record<string, string>;
	whatsapp_consent?: { phone: string; date: string; language: 'en' | 'ar' };
	/** On GET: invoices paid beyond their total and not refunded (a credit on the customer). */
	overpaid?: { invoice_id: string; number: string | null; currency: string; amount: string }[];
	/** Drafts, open quotes and orders and running recurring invoices that name it. */
	open_documents?: number;
	id: string;
	created_at: string;
	updated_at: string;
	kind: 'business' | 'government' | 'individual';
	name: string;
	legal_name?: string;
	legal_name_ar?: string;
	trn?: string;
	tin?: string;
	legal_id_type?: LegalIdType;
	legal_id?: string;
	legal_id_authority?: string;
	passport_country?: string;
	/** Its Peppol participant id when not its TIN: 10 digits (scheme 0235), or `scheme:value` (`0088:5790000435951`). */
	peppol_endpoint?: string;
	/** Whether it receives e-invoices over Peppol (docs/E-INVOICING.md "Buyers not on Peppol"); unset: on Peppol with its TIN. */
	einvoicing_status?: EinvoicingStatus;
	/** The day a buyer `not_onboarded` goes live. */
	einvoicing_from?: string;
	/** A tax number of its own country (a VAT number abroad): its buyer identifier without a UAE TIN. */
	foreign_tax_id?: string;
	/** Delivery addresses the invoice editor offers. */
	ship_to?: Delivery[];
	email?: string;
	phone?: string;
	address: Address;
	notes?: string;
	/** Date of the written self-billing agreement with this contact as our supplier (Executive Regulation Art. 59(9)). */
	self_billing_agreed?: string;
	/** Its last day, when it has one; and whether it covers tax invoices only (the supplier issues its credit notes). */
	self_billing_until?: string | null;
	self_billing_invoices_only?: boolean;
	/** The other way round: this customer raises our tax invoices (and credit notes) under self-billing. */
	self_billed_by?: SelfBillingAgreement | null;
	/** Custom fields (docs/CUSTOMIZATION.md). */
	custom_fields?: Record<string, unknown>;
	/** When this customer pays; absent: the company's payment terms. */
	payment_terms?: PaymentTerms | null;
	/** The price list it buys at (docs/ITEMS.md "Price lists"). */
	price_list_id?: string | null;
	/** A member of our VAT Tax Group: its invoices are excluded from e-invoicing until 31 December 2028. */
	same_vat_group?: boolean;
	/** Its written declarations for the domestic reverse charge (not metal scrap: declared on each invoice). */
	rc_declarations?: RcDeclaration[];
	/** When its TRN was last checked with the FTA's TRN verification tool. */
	trn_verified_on?: string;
	trn_verification_file_id?: string;
	/** The VAT designated zone it is established in, as the FTA's list names it. */
	designated_zone?: string;
	/** What it may owe in AED (docs/STATEMENTS.md "Credit control"); absent: no limit. */
	credit_limit?: string | null;
	/** On credit hold: no new invoice or confirmed order without an owner's or admin's reason. */
	credit_hold?: boolean;
	/** Payment reminders stopped for it (a dispute, a promise to pay). */
	dunning_pause?: { until?: string | null; reason?: string | null } | null;
	/** On GET: its limit and hold with what it owes and has on order (AED). */
	credit?: import('./receivables.ts').Credit;
	/** Customer due diligence for a dealer in precious metals and stones or a real-estate broker (docs/COMPLIANCE.md "AML"). */
	cdd?: Cdd;
	/** A Free Zone Person, and the Beneficial Recipient of what it buys (CD 100/2023 Art. 3): a Qualifying Free Zone
	 * Person's revenue split; what shows it buys to resell (FTA Decision 6/2026 evidence). */
	free_zone_person?: boolean;
	beneficial_recipient?: boolean;
	reseller_evidence?: string;
};
export type Cdd = {
	id_number?: string;
	expiry?: string;
	nationality?: string;
	dob?: string;
	address?: string;
	purpose?: string;
	trade_licence?: string;
	representative?: string;
};
/** A self-billing agreement: from when, until when (none: open-ended), and whether it leaves credit notes out. */
export type SelfBillingAgreement = { agreed_on: string; valid_until?: string | null; invoices_only?: boolean };
/** A discount (`charge` false) or charge on the whole document (IBG-20/21), in one VAT category: an amount or a percentage
 * of the lines of that category. `on_behalf`: a charge collected for someone else (not revenue). */
export type Adjustment = {
	charge: boolean;
	reason_code?: string;
	reason?: string;
	amount?: string;
	percent?: string;
	tax_category: TaxCategory;
	exemption_code?: string;
	on_behalf?: boolean;
	/** The percentage is of the lines before the retention left off them (set by the server). */
	before_retention?: boolean;
};
/** An earlier invoice a document names (IBG-03). */
export type InvoiceRef = { invoice_id?: string; number?: string; issue_date?: string };
/** A written declaration for the domestic reverse charge: the goods it covers, when received, until when. */
export type RcDeclaration = { goods_types: string[]; received_on: string; valid_until?: string; file_id?: string };
export type CustomerInput = Omit<Customer, 'id' | 'created_at' | 'updated_at'>;
/** Payment terms of a customer or a supplier: due `days` after the document's date, or after the end of its month. */
export type PaymentTerms = { days: number; end_of_month: boolean };
export type EinvoicingStatus = 'on_peppol' | 'not_onboarded' | 'not_subject';
export const EINVOICING_STATUSES: EinvoicingStatus[] = ['on_peppol', 'not_onboarded', 'not_subject'];
/** Deliver-to (IBG-13): who and where the goods go, and when they were delivered. */
export type Delivery = { emirate?: Emirate; party_name?: string; party_id?: string; address?: Address; date?: string };

export type Line = {
	description: string;
	name?: string;
	item_type: ItemType;
	hs_code?: string;
	/** Service accounting code (PINT AE BTAE-17): required for services only by the legacy PINT AE release. */
	service_code?: string;
	quantity: string;
	unit_code: string;
	unit_price: string;
	discount_percent?: string;
	tax_category: TaxCategory;
	exemption_code?: string;
	rc_goods_type?: string;
	gtin?: string;
	/** Catalogue item; stock-tracked items move inventory when the invoice is issued. */
	item_id?: string;
	/** Project the line bills (project profitability). */
	project_id?: string | null;
	/** Time or a cost billed from the project: no part of its fixed fee. */
	project_work?: boolean;
	/** The fixed asset this line sells: its net is the disposal's proceeds (docs/LEDGER.md "Selling a fixed asset"). */
	asset_id?: string | null;
	/** An out-of-scope line for a supply made abroad that would be taxable in the UAE (recovery percentage from 2028). */
	would_be_taxable?: boolean;
	/** Profit margin scheme: what one unit cost to buy. */
	purchase_price?: string;
	/** The sales order line (or standalone delivery note line) this line bills: goods billed this way left stock with their delivery note. */
	order_line?: { id: string; line: number } | null;
	/** Deducts the advance invoiced on this deposit (a negative line, quantity -1). */
	deposit_id?: string | null;
	/** Batches or serial numbers of a tracked item (frozen by the server on issue). */
	lots?: LotLine[];
	/** The item's custom fields printed on the issued invoice (PINT AE item attributes); set by the server. */
	attributes?: { name: string; name_ar?: string; value: string }[];
	/** Country of origin of the goods (IBT-159), for an export's e-invoice. */
	origin_country?: string;
	/** Profit margin scheme: the purchase of the goods and the costs of buying them (their cost is the purchase price). */
	margin_sources?: string[];
	/** Retention left off this tax invoice until released (a negative line the server makes from `retention`). */
	retention?: boolean;
	/** Bills the retention released of this earlier invoice (no revenue again). */
	retention_of?: string | null;
	/** The fils a progress certificate's line is away from its quantity at its price, so certificates add up to the contract; set by the server. */
	rounding?: string;
	/** The income account its revenue is booked to (B116); none: sales 4000, or its item's sales account. */
	account?: string | null;
	/** Tracking dimension values (B115): value id → percent. */
	dims?: Record<string, string>;
};

/** Retention a customer holds back (docs/SALES-ORDERS.md "Retention"): upfront (VAT now, released without VAT) or
 * left off the tax invoice and invoiced with VAT when released. */
export type Retention = {
	percent: string;
	cap?: string;
	vat: 'upfront' | 'on_release';
	schedule?: { date: string; percent: string }[];
};
/** A progress certificate of a sales order: the order's net certified before and with this invoice. */
export type Certificate = { number: number; order_number: string; contract: string; to_date: string; previous: string };
export type RetentionEvent = { id: string; date: string; amount: string; kind: 'release' | 'write_off'; reason?: string };

/** On a credit note an entry without `applied_with` is a refund; `applied_with` links both sides of applied credit. */
export type Payment = {
	id: string;
	date: string;
	amount: string;
	method: string;
	reference?: string;
	online?: boolean;
	provider?: string | null;
	applied_with?: string | null;
	/** The cheque of the register this payment is (or returns, when negative): changed there (docs/BANK.md "Cheques"). */
	cheque?: string | null;
	/** Its receipt (or refund's payment) voucher number, given when first printed (docs/SALES.md "Vouchers"). */
	voucher?: string | null;
	/** The day whose exchange rate could not be had when it was recorded; filled in later (docs/FX-RATES.md). */
	rate_missing?: string;
};

/** A refund of an online payment through its provider, kept on the invoice that holds the payment (docs/API.md). */
export type OnlineRefund = {
	id: string;
	/** The credit note it is booked on; null for an overpayment refunded (booked on the invoice on `date`). */
	credit_note_id: string | null;
	date?: string | null;
	payment_id: string;
	provider: string;
	payment_reference: string;
	amount: string;
	status: 'pending' | 'refunded' | 'failed';
	reference: string | null;
	message: string | null;
	created_at: string;
	recorded: string | null;
	/** Closed by an owner or admin who checked the provider's dashboard. */
	note?: string | null;
	/** When the provider said a confirmed refund failed after all: the money is back in its balance. */
	returned_at?: string;
	/** The returned refund this entry takes back, with a negative amount. */
	reverses?: string;
};

export type Totals = {
	line_total: string;
	/** Discounts and charges on the whole document; `tax_exclusive` is the lines' total less the one plus the other. */
	allowance_total?: string;
	charge_total?: string;
	adjustments?: { amount: string; base?: string | null }[];
	tax_exclusive: string;
	tax_total: string;
	tax_inclusive: string;
	paid: string;
	due: string;
	breakdown: { category: TaxCategory; rate: string | null; taxable: string; tax: string }[];
	tax_total_aed: string;
	tax_inclusive_aed: string;
	/** VAT owed on the margins of margin-scheme lines; never shown to the buyer. */
	margin_vat: string;
	margin_vat_aed?: string;
	lines: { net: string; tax: string; net_aed: string; tax_aed: string }[];
	/** The total in words, English and Arabic (printed when the company asks: `CompanyProfile.amount_in_words`). */
	words?: { en: string; ar: string };
	/** Retention withheld upfront, not yet released: not in `due`. */
	retention_held?: string;
	/** What a credit note's VAT is more or less than 5% of its net, crediting an invoice in parts: in `tax_total`. */
	vat_rounding?: string;
};

export type EinvoiceStatus = 'not_sent' | 'queued' | 'submitted' | 'accepted' | 'rejected' | 'failed';
/** Where an e-invoice went: an ASP's live service, its test service, or the built-in sandbox (nothing leaves). */
export type EinvoiceEnv = 'live' | 'test' | 'sandbox';
/** Delivery to the buyer (corner 4) or reporting to the FTA (corner 5), as the provider said (docs/E-INVOICING.md). */
export type EinvoiceTrack = {
	status: string;
	reference?: string;
	at?: string | null;
	/** What the provider says now against a report the FTA has taken; `status` stays `reported`. */
	contradicted?: string;
};
export type EinvoiceState = {
	status: EinvoiceStatus;
	asp_ref?: string;
	message?: string;
	updated_at?: string;
	provider?: string;
	env?: EinvoiceEnv;
	/** pending, delivered, accepted, rejected, not_required */
	exchange?: EinvoiceTrack;
	/** pending, reported, failed, not_required */
	reporting?: EinvoiceTrack;
	sent_at?: string;
	accepted_at?: string;
	attempts?: { at: string; outcome: string; message?: string }[];
	/** When the automation run hands it over again (queued) or checks on it. */
	next_at?: string | null;
};
/** A row of the e-invoice record (GET …/einvoice): the XML handed over, an answer, a Tax Data Document. */
export type EinvoiceRecord = {
	id: string;
	kind: 'attempt' | 'sent' | 'status' | 'tdd';
	created_at: string;
	uuid?: string;
	sha256?: string;
	spec?: string;
	status?: EinvoiceStatus;
	bytes?: number;
};

export type CreditNoteInfo = {
	original_invoice_id?: string;
	previous_aed?: string;
	original_number?: string;
	original_issue_date?: string;
	reason_code: CreditReason;
	reason?: string;
	/** A credit note: the day of the event it records (Decree-Law Art. 61(1)); absent: its own date. */
	event_date?: string;
	/** A credit note for several invoices: the others it also credits, after the original. */
	references?: InvoiceRef[];
};

export type InvoiceKind = 'invoice' | 'credit_note' | 'self_billed';
export type InvoiceInput = {
	/** `self_billed`: a tax invoice we raise as the buyer for a supplier with a self-billing agreement (with
	 * `credit_note`, a self-billed tax credit note for one). */
	kind: InvoiceKind;
	customer_id: string;
	issue_date: string;
	due_date?: string;
	supply_date?: string;
	stock_release_date?: string;
	currency: string;
	exchange_rate?: string;
	transaction_flags: string;
	purchase_order?: string;
	buyer_reference?: string;
	period_start?: string;
	period_end?: string;
	payment_means: PaymentMeans;
	credit_note?: CreditNoteInfo;
	/** Makes an invoice a debit note: an additional tax invoice for the invoice it references. */
	debit_note?: CreditNoteInfo;
	lines: Line[];
	notes?: string;
	terms?: string;
	/** Stock location goods leave from (catalogue items); set on issue when empty. */
	location_id?: string;
	/** Disclosed agent billing: the contact we sell for (sets transaction flag 6). */
	principal_id?: string;
	/** The emirate of the establishment making the supply (VAT 201 box 1a–1g); set on issue when empty. */
	emirate?: Emirate;
	/** Profit margin scheme: the user confirmed the conditions of Executive Regulation Art. 29. */
	margin_confirmed?: boolean;
	/** The sales order it bills (or the deposit belongs to). */
	sales_order_id?: string | null;
	/** A tax invoice for an advance payment (Decree-Law Art. 25(7)); later deducted on the final invoice. */
	deposit?: boolean;
	/** Custom fields of sales documents (docs/CUSTOMIZATION.md); never in the PINT AE XML. */
	custom_fields?: Record<string, unknown>;
	/** Deliver-to (IBG-13): e-commerce supplies and exports to a buyer with a UAE address need its address. */
	delivery?: Delivery;
	/** The free-zone beneficiary (BTAE-01) when it is not the buyer (transaction flag 1). */
	beneficiary?: { name?: string; id: string };
	/** Why the transaction is excluded from e-invoicing (MD 243/2025 Art. 4(1)); set on issue when found. */
	einvoice_excluded?: EinvoiceExclusion | null;
	exclusion_evidence?: string | null;
	customs_value_aed?: string | null;
	customs_cleared_on?: string | null;
	/** Metal scrap under the reverse charge: when the buyer's declarations for this supply were received. */
	rc_declared_on?: string;
	/** An export's customs declaration (BTAE-21) and Incoterms rule (BTAE-22). */
	customs_declaration?: string;
	incoterms?: string;
	/** A tourist's tax-free tag (Tax Refunds for Tourists Scheme). */
	tax_free_tag?: string;
	/** Discounts and charges on the whole document (IBG-20/21). */
	adjustments?: Adjustment[];
	/** Files embedded in the e-invoice (IBG-24), and whether its own PDF is too. */
	attachments?: string[];
	embed_pdf?: boolean;
	/** Why an e-invoice is dated another day than the one it is issued (a paper invoice issued during an outage). */
	issue_date_reason?: string;
	/** Retention held back on this invoice (on an order or quote: on each of its invoices). */
	retention?: Retention;
	/** A sales order: the share of each invoice's net its deposits recover. */
	advance_recovery?: string;
	/** A progress certificate of its sales order (set by the server). */
	certificate?: Certificate;
	/** How often a continuous supply is billed (IBT-008). */
	billing_frequency?: BillingFrequency;
	/** The contract it bills under (IBT-012, BTAE-05). */
	contract?: { reference: string; value?: string };
};
/** PINT AE FreqBilling codes (IBT-008). */
export const BILLING_FREQUENCIES = ['DLY', 'WKY', 'Q15', 'MTH', 'Q45', 'Q60', 'QTR', 'YRL', 'HYR', 'OTH'] as const;
export type BillingFrequency = (typeof BILLING_FREQUENCIES)[number];
/** A bad debt written off (Decree-Law Art. 64): the claim's date, the amount (VAT included) and the notice. */
export type WriteOff = { id: string; date: string; amount: string; reason?: string | null; notified_on: string; no_relief?: boolean; notice_file_id?: string };
/** An export's evidence (Executive Regulation Art. 30), recorded after issue. */
export type ExportEvidence = {
	kind: 'direct' | 'indirect';
	exported_on?: string;
	customs_declaration?: string;
	transport_document?: string;
	official_evidence?: string;
	suspension?: boolean;
	extension_until?: string;
	files?: string[];
	note?: string;
	excise_deducted?: boolean;
};

/** Excluded Transactions (MD 243/2025 Art. 4(1) as replaced by MD 197/2026). */
export const EINVOICE_EXCLUSIONS = ['sovereign', 'airline_ticket', 'airline_ancillary', 'airway_bill', 'financial_services', 'tax_group', 'board_duties', 'non_taxable_individual', 'import_agent'] as const;
export type EinvoiceExclusion = (typeof EINVOICE_EXCLUSIONS)[number];

export type Invoice = InvoiceInput & {
	payment_means_text?: string;
	/** A draft sent for approval (docs/PURCHASING.md "Approvals"): waiting, or rejected with the reason. */
	approval?: import('./purchasing.ts').ApprovalRequest | null;
	/** Where its e-invoice goes, `scheme:value`: on a predefined endpoint (`0235:99000000…`) nobody receives it over Peppol. */
	buyer_endpoint?: string;
	/** A deemed supply booked as its VAT only: nothing to collect. */
	deemed?: boolean;
	/** Set on issue: the last day to issue and transmit it as an e-invoice, and the days it was issued after the VAT
	 * law's 14 days (docs/E-INVOICING.md "Deadlines"). */
	einvoice_due?: string;
	issued_late_days?: number;
	/** An excluded transaction sent all the same (MD 243/2025 Art. 4(3)). */
	einvoice_voluntary?: boolean;
	/** Custom fields marked "print", frozen when issued (docs/CUSTOMIZATION.md). */
	printed?: { name: string; name_ar?: string; value: string }[];
	/** The Central Bank publication its exchange rate is (docs/FX-RATES.md); absent when typed by hand. */
	fx_source?: { provider: string; date: string };
	/** Made on a day without a Central Bank rate: it has the rate typed on its source, or none; a person checks it. */
	rate_unchecked?: boolean;
	id: string;
	status: 'draft' | 'issued';
	payment_status: 'unpaid' | 'partial' | 'paid' | 'written_off';
	number: string | null;
	uuid: string | null;
	type_code: string | null;
	customer: Customer | null;
	payments: Payment[];
	totals: Totals;
	einvoice: EinvoiceState;
	/** Sold to a consumer (an individual without TRN or TIN): a simplified tax invoice, never an e-invoice. On a draft: what issuing makes it. */
	b2c?: boolean;
	online_payment?: OnlinePayment;
	/** Refunds of its online payments through their provider; on a credit note (GET), its own. */
	online_refunds?: OnlineRefund[];
	/** The customer has a sanctions match nobody cleared, or a confirmed one. */
	sanctions_hold?: true;
	/** Paid beyond the total and not refunded: a credit on the customer. */
	overpaid?: string;
	/** Brought over from another app at this cut-over date: never e-invoiced here, not in VAT returns. */
	imported_cutover?: string | null;
	/** Issued past its customer's credit limit or hold: warned, or an owner's or admin's reason (docs/STATEMENTS.md). */
	credit_check?: import('./receivables.ts').CreditCheck | null;
	/** Payment reminders stopped for this invoice. */
	dunning_pause?: import('./receivables.ts').DunningPause | null;
	/** Disclosed agent billing: the principal (frozen on issue). */
	principal?: Customer | null;
	/** Self-billed: the purchase it was booked as. */
	expense_id?: string;
	/** Set on issue: the advances' tax invoices a final invoice references, what was paid when it was issued, the files
	 * its e-invoice embeds. */
	advances?: InvoiceRef[];
	prepaid?: string;
	embedded?: { file_id: string; filename: string; mime: string; size: number }[];
	/** Our sale a customer raised for us under self-billing: its number and the received document. */
	raised_by_buyer?: { number: string; inbound_id: string };
	/** Credit and re-issue: the invoice this draft replaces, and on that invoice its replacement. */
	replaces?: string;
	reissued_as?: string;
	/** On that draft: the date of supply left off because its VAT return is approved or filed or the books are closed over it. */
	supply_dropped?: string;
	/** A replacement cannot take over a delivery or an asset disposal. */
	reissue_blocked?: boolean;
	created_at: string;
	updated_at: string;
	issued_at?: string;
	/** Retention released or written off, and what it withholds and still holds (upfront). */
	retention_events?: RetentionEvent[];
	/** What it asks for on each later day a release of retention falls due (`directdebits.ts` `dueOn`). */
	due_later?: Record<string, string>;
	retention_totals?: { withheld: string; held: string; being_invoiced?: string; releasable?: boolean };
	/** Bad debts: write-offs, the day VAT relief may start, and the write-offs and recoveries with their VAT in AED. */
	write_offs?: WriteOff[];
	relief_from?: string | null;
	/** The VAT registration has ended: a write-off today relieves no VAT. */
	relief_ended?: boolean;
	/** Its VAT is in no VAT return: dated outside the VAT registration. */
	vat_outside_registration?: boolean;
	/** Bills retention outside the VAT registration: without the VAT due on it. */
	retention_outside_registration?: boolean;
	bad_debts?: { id: string; date: string; written_off: boolean; aed: string; vat: string }[];
	/** A goods export: its evidence, and the day it must have left by. */
	export_evidence?: ExportEvidence | null;
	export_deadline?: string | null;
};

export type InvoiceSummary = {
	id: string;
	kind: InvoiceKind;
	status: 'draft' | 'issued';
	payment_status: 'unpaid' | 'partial' | 'paid' | 'written_off';
	number: string | null;
	issue_date: string;
	due_date?: string;
	currency: string;
	customer_id?: string | null;
	customer_name: string;
	total: string;
	due: string;
	total_aed: string;
	einvoice_status: EinvoiceStatus;
	einvoice_env?: EinvoiceEnv;
	/** Sold to a consumer: a simplified tax invoice, not an e-invoice. */
	b2c?: boolean;
	/** The last day to issue and transmit it (set on issue when e-invoicing applies), whether that passed unsent, and
	 * why the transaction is excluded from e-invoicing (MD 243/2025 Art. 4). */
	einvoice_due?: string | null;
	einvoice_late?: boolean;
	einvoice_excluded?: string | null;
	imported_cutover?: string | null;
	overdue: boolean;
	principal_id?: string | null;
	debit_note?: boolean;
	/** Our sale a customer raised for us under self-billing (never sent from here). */
	raised_by_buyer?: boolean;
	/** A credit note (a sales one, or a self-billed one: `kind` is `self_billed`). */
	credit_note?: boolean;
	/** In the invoice list: the document's custom fields (docs/CUSTOMIZATION.md). */
	custom_fields?: Record<string, unknown>;
};

export type Member = {
	user_id: string;
	name: string;
	email: string;
	role: Role;
	joined_at: string;
	has_key: boolean;
	/** Areas an owner or admin lowered for this member; empty: the role's own access. */
	access: Partial<Record<Area, Level>> | null;
	/** An owner or admin asked them to change their password at the next sign-in. */
	password_change_required?: boolean;
	/** The membership ends then (none: until revoked). */
	valid_until?: string | null;
	/** An accountant who only reads, the audit log included. */
	auditor?: boolean;
};
export type Invitation = { id: string; email: string; role: Role; invited_by: string; expires_at: string; valid_until?: string | null; auditor?: boolean };
/** What one kind of document the AI review saw: those the checks flagged first, then the largest (`left_out_net_aed`: not shown). */
export type AiCoverageSide = { total: number; reviewed: number; flagged: number; left_out: number; left_out_net_aed: string };
export type AiCoverage = { selection: string; sales: AiCoverageSide; purchases: AiCoverageSide };
/** `GET /integrity`: the audit log's and the posted documents' chains walked, with the first break. */
export type ChainHead = { seq: number; hash: string };
export type ChainBreak = { seq: number; reason: 'missing' | 'edited' | 'relinked' };
export type Integrity = {
	ok: boolean;
	checked_at: string;
	audit: { entries: number; head: ChainHead | null; break: ChainBreak | null };
	postings: {
		entries: number;
		head: ChainHead | null;
		break: ChainBreak | null;
		records: number;
		changed_count: number;
		changed: { seq: number; kind: string; record: string; reason: 'missing' | 'changed' | 'unreadable' }[];
	};
	anchors: { audit?: { seq: number; matches: boolean }; postings?: { seq: number; matches: boolean } };
};
export type AuditEntry = { id: string | number; at: string; actor: string; action: string; ip: string; details: unknown };

export type Dashboard = {
	receivable: string;
	/** What customers are owed (credit notes, overpayments and advances not used): aged receivables are `receivable` less it. */
	credits: string;
	overdue: string;
	overdue_count: number;
	draft_count: number;
	/** Open bills, as aged payables have them; `due_soon` falls due within a week. */
	payable: { total: string; credits: string; overdue: string; overdue_count: number; due_soon: string };
	/** `books`: the profit and loss's figures; `documents`: sales and purchases, for a member without the accounting area. */
	source: 'books' | 'documents';
	/** The books of this member leave out the salaries and advances paid. */
	payroll_hidden: boolean;
	revenue_month: string;
	vat_month: string;
	revenue_year: string;
	expenses_month: string;
	/** Before tax; null without the books. The year is the company's financial year. */
	profit_month: string | null;
	profit_year: string | null;
	/** The same days of last month. */
	previous: { revenue: string; expenses: string };
	monthly: { month: string; revenue: string; vat: string; expenses: string; profit: string | null }[];
	aging: { current: string; days_1_30: string; days_31_60: string; days_61_plus: string };
	top_customers: { id: string; name: string; revenue: string }[];
	recent: InvoiceSummary[];
	recent_expenses: { id: string; date: string; supplier_name: string; category: string; total: string }[];
	/** Items at or below a reorder point. */
	low_stock: number;
};

export type VatReport = {
	internal_vat: string[];
	from: string;
	to: string;
	emirate: Emirate;
	rows: { category: TaxCategory; rate: string | null; taxable_aed: string; tax_aed: string; documents: number }[];
	totals: { taxable_aed: string; tax_aed: string };
	boxes: {
		box1_standard: { taxable: string; vat: string };
		box1_by_emirate: { emirate: Emirate; taxable: string; vat: string }[];
		box4_zero: string;
		box5_exempt: string;
		out_of_scope: string;
		reverse_charge: string;
	};
};

export type EinvoicingSettings = {
	provider: 'none' | 'sandbox' | 'http' | 'acube' | 'flick';
	endpoint_url?: string | null;
	account?: string | null;
	has_api_key: boolean;
	/** Hand every e-invoice to the provider as soon as it is issued. */
	auto_submit?: boolean;
	/** Fetch the e-invoices the provider received into Incoming e-invoices. */
	fetch_inbound?: boolean;
	environment?: EinvoiceEnv | null;
};

// Phase 2 ------------------------------------------------------------------------------

/** Corporate Tax tags of a purchase (expenses.rs `DEDUCTIBILITY`). */
export const DEDUCTIBILITY = ['normal', 'client_entertainment', 'staff_entertainment', 'fine_penalty', 'donation_non_qualifying', 'donation_qualifying', 'bribe', 'distribution', 'corporate_tax', 'foreign_tax', 'owner_drawings', 'pension'] as const;
export const EXPENSE_TREATMENTS = ['standard', 'zero', 'exempt', 'out_of_scope', 'reverse_charge', 'import_goods', 'margin_goods'] as const;
export type ExpenseTreatment = (typeof EXPENSE_TREATMENTS)[number];
/** What a purchase's input tax is used for (partial exemption, Executive Regulation Art. 55). */
export const EXPENSE_ATTRIBUTIONS = ['taxable', 'exempt', 'residual'] as const;
/** How imported goods meet import VAT (docs/TAX-FILING.md "Imported goods"). */
export const IMPORT_CUSTOMS = ['reverse_charge', 'paid_at_customs', 'suspended'] as const;
export const EXPENSE_CATEGORIES = [
	'cost_of_sales',
	'tax_stamps',
	'rent',
	'utilities',
	'salaries',
	'travel',
	'entertainment',
	'vehicles',
	'professional_fees',
	'software',
	'marketing',
	'office',
	'bank_charges',
	'other',
	'employee_benefits',
	'supplier_advance'
] as const;
export type ExpenseCategory = (typeof EXPENSE_CATEGORIES)[number];
/** Categories where UAE input VAT is normally blocked (Art. 53 Executive Regulation). */
export const BLOCKED_CATEGORIES: ExpenseCategory[] = ['entertainment', 'vehicles', 'employee_benefits'];
/** Exceptions that restore recovery on employee benefits (Executive Regulation Art. 53(1)(c), Cabinet Decision 149/2026). */
export const BENEFIT_EXCEPTIONS = ['none', 'labour_law', 'contract_or_policy', 'health_insurance', 'deemed_supply'] as const;
/** The cases of FTA Decision 17/2026 under which a contract or documented policy restores recovery. */
export const POLICY_CASES = ['transport', 'remote_food', 'work_accommodation', 'new_hire_accommodation', 'phone_internet', 'parking'] as const;
export type EmployeeBenefit = {
	exception: (typeof BENEFIT_EXCEPTIONS)[number];
	policy_case?: (typeof POLICY_CASES)[number] | null;
	no_cash_alternative?: boolean;
	policy_file?: string | null;
	spouses?: number;
	children?: number;
};
/** One line of a purchase document (docs/PURCHASING.md "Lines"). */
export type PurchaseLine = {
	description: string;
	category: ExpenseCategory;
	/** A custom expense account of the chart instead of the category's. */
	account?: string | null;
	net_amount: string;
	vat_amount: string;
	treatment: ExpenseTreatment;
	import_value?: string;
	customs?: (typeof IMPORT_CUSTOMS)[number];
	recoverable_percent: string;
	attribution?: (typeof EXPENSE_ATTRIBUTIONS)[number];
	project_id?: string | null;
	deductibility?: string | null;
	employee_benefit?: EmployeeBenefit | null;
	/** Tracking dimension values of its cost (B115); none: the document's. */
	dims?: Record<string, string>;
};
/** A payment of a bill, or credit applied to it (docs/PURCHASING.md "Bills and payments"). */
export type BillPayment = {
	id: string;
	date: string;
	amount: string;
	method: 'bank_transfer' | 'cheque' | 'cash' | 'card' | 'set_off' | 'credit_note' | 'advance' | 'applied' | 'marketplace';
	reference?: string | null;
	account?: string | null;
	applied_with?: string | null;
	/** The bank line or payment batch that recorded it. */
	by?: string | null;
	/** The cheque of the register this payment is (or returns, when negative); cleared when the bank paid it. */
	cheque?: string | null;
	cleared?: { line: string; account: string; date: string } | null;
	voucher?: string | null;
};

export type ExpenseInput = {
	date: string;
	supplier_name: string;
	supplier_trn?: string;
	supplier_country: string;
	document_number?: string;
	description: string;
	category: ExpenseCategory;
	currency: string;
	exchange_rate?: string;
	net_amount: string;
	vat_amount: string;
	treatment: ExpenseTreatment;
	recoverable_percent: string;
	notes?: string;
	// Ledger and Corporate Tax (see docs/LEDGER.md).
	service_start?: string;
	service_end?: string;
	capitalize?: boolean;
	useful_life_months?: number;
	class_id?: string;
	lease_id?: string;
	paid_at?: string;
	payment_method?: 'bank_transfer' | 'card' | 'credit_card' | 'cheque' | 'cash' | 'employee' | 'marketplace';
	deductibility?: string;
	private_percent?: string;
	connected_person?: boolean;
	/** A supplier credit note: amounts as printed, counted negative. */
	credit_note?: boolean;
	/** A supplier debit note: an extra invoice raising an earlier one. */
	debit_note?: boolean;
	/** The supplier invoice a credit or debit note adjusts. */
	original_document?: string;
	/** Customs declaration number of imported goods (FAF PermitNo). */
	permit_no?: string;
	attribution?: (typeof EXPENSE_ATTRIBUTIONS)[number];
	/** Imported goods only. */
	import_value?: string;
	customs?: (typeof IMPORT_CUSTOMS)[number];
	/** Imported goods released from a customs suspension: books only the VAT. */
	customs_release?: boolean;
	/** Project the cost belongs to (profitability, re-billing). */
	project_id?: string | null;
	/** Custom fields of purchases (docs/CUSTOMIZATION.md). */
	custom_fields?: Record<string, unknown>;
	/** A custom expense account of the chart for the cost. */
	account?: string | null;
	/** The document's lines when it has more than one (each with its own VAT treatment and account). */
	lines?: PurchaseLine[];
	/** Tracking dimension values of its cost (B115). */
	dims?: Record<string, string>;
	employee_benefit?: EmployeeBenefit | null;
	/** The day the tax invoice was received, when later than its date: input tax is recovered from then. */
	received_on?: string | null;
	/** Day of supply or customs clearance, when earlier than receipt. */
	supply_date?: string | null;
	/** A later day whose VAT return claims the input tax (the period after; later is flagged). */
	vat_date?: string | null;
	/** A bill to pay later: owed until payments settle it. */
	due_date?: string | null;
	/** Request only: a bill to pay later, due on the supplier's terms when no due date is given. */
	pay_later?: boolean;
	/** The supplier's office it was dealt with (its label; empty: the registered address); the server copies the
	 * address from the supplier's profile. */
	supplier_office?: { label: string; address?: Address } | null;
	/** A bill's intended means of payment: "cash" counts what it owes for the cash limit of input VAT (MD 256/2026). */
	intended_payment_method?: 'bank_transfer' | 'cheque' | 'cash' | 'card' | null;
	/** Paid by an employee in cash (payment method "employee"). */
	paid_in_cash?: boolean;
	/** The ledger code of the cash float it was paid from (method "cash"); one a bank line set is kept by the server. */
	paid_account?: string | null;
};
/** A change of a bill's input VAT after its tax point, in box 9 or 10's adjustment column of the return of `date`
 * (docs/TAX-FILING.md "Unpaid bills and cash payments"). */
export type InputVatChange = { date: string; reason: 'unpaid' | 'bad_debt' | 'paid' | 'cash' | 'deferred' | 'released'; box9: string; box10: string };
export type Expense = ExpenseInput & {
	/** A purchase paid when bought: its payment voucher number, given when first printed (docs/SALES.md "Vouchers"). */
	voucher?: string | null;
	/** The cash limit took its input VAT at its tax point (Executive Regulation Art. 54(3)). */
	cash_blocked?: boolean;
	input_vat_changes?: InputVatChange[];
	/** A supplier's notice that it wrote the bill off as a bad debt (Decree-Law Art. 64(2)). */
	bad_debt_notice?: { date: string; amount: string } | null;
	payments?: BillPayment[];
	/** A bill's (or an advance's) amount still open, in its currency. */
	open_balance?: string;
	/** Retention held back on a subcontractor's bill (in retention payable until released). */
	retention_held?: string;
	overdue?: boolean;
	/** The day it enters the books and the VAT return. */
	tax_point?: string;
	/** The Central Bank publication its exchange rate is (docs/FX-RATES.md); absent when typed by hand. */
	fx_source?: { provider: string; date: string };
	/** Made on a day without a Central Bank rate: it has the rate typed on its source, or none; a person checks it. */
	rate_unchecked?: boolean;
	id: string;
	created_at: string;
	updated_at: string;
	has_attachment: boolean;
	attachment_type?: string;
	totals: { net_aed: string; vat_aed: string; recoverable_vat_aed: string; residual_vat_aed: string; total_aed: string };
	locked: boolean;
	/** Expense approvals (docs/PURCHASING.md): null when booked; `expected`: a recurring bill waiting for the supplier's invoice. */
	approval?: 'pending' | 'rejected' | 'expected' | null;
	/** Booked at some point: deleting it voids it and keeps it (record retention). */
	ever_booked?: boolean;
	submitted_by?: string | null;
	decision?: { status: 'approved' | 'rejected'; by_name: string; at: string; comment?: string | null } | null;
	/** The supplier profile a bill is paid to (docs/SUPPLIERS.md); an admin changes it (PayeePicker). */
	supplier_id?: string | null;
	/** An imported bill keeps the amount in the opening journal. */
	imported_cutover?: string | null;
	/** Posted while "corrections by adjusting entries only" is on: only notes, project, payment, Corporate Tax tags,
	 * custom fields and the file change; corrections reverse it (docs/LEDGER.md "Corrections by adjusting entries"). */
	adjusting_only?: boolean;
	reversal?: Reversal;
	/** The reversed purchase this one corrects. */
	corrects?: string;
};
export type ExtractResult = { suggestion: Partial<ExpenseInput>; confidence: 'high' | 'medium' | 'low'; notes?: string };

export type VatChange = { start: string; months: number; end?: string | null };
export type TaxSettings = {
	configured: boolean;
	vat_period_months: 1 | 3 | 12;
	vat_first_period_end?: string | null; // an FTA-assigned first period's last day
	vat_final_period_end?: string | null; // the last day of VAT registration
	vat_first_period_start: string;
	/** Other VAT periods the FTA assigned later, in date order: from `start`, `months` long, the first to `end` when odd. */
	vat_changes?: VatChange[];
	ct_year_end_month: number;
	reminders: boolean;
	ct_first_period_start?: string | null;
	ct_first_period_end?: string | null;
	ct_uae_formation?: boolean;
	ct_transitions?: { start: string; end: string }[];
	/** In the Tax Refunds for Tourists Scheme: box 2 of the VAT return takes the refunds. */
	tourist_refund_scheme?: boolean;
	/** A domestic reverse-charge line without the buyer's declarations or a verified TRN: refused, or only flagged. */
	rc_declarations?: 'refuse' | 'warn';
	/** Keep input VAT out of box 9 until the supplier and the supply are verified (FTA Decision 13/2026). */
	defer_unverified_vat?: boolean;
	/** A VAT group member: its representative decides `defer_unverified_vat` for the group (read only here). */
	defer_set_by_group?: boolean;
};
/** An official holiday of the Federal Government as this company's deadlines see it (`/tax-settings/holidays`). */
export type PublicHoliday = { day: string; name: string; holiday: boolean; own: boolean; confirmed: boolean; source: string };
/** `plugin:<install id>`: a filing plugin granted `tax.file` (docs/PLUGINS.md). */
export type FilingProvider = { provider: 'manual' | 'http' | `plugin:${string}`; endpoint_url?: string; has_api_key: boolean };
/** Input tax apportionment settings (`/tax-settings/recovery`). */
export type VatRecoverySettings = {
	ecommerce?: { exceeded_on: string; taxable: string; qualifying: boolean }[];
	exempt_supplies: boolean;
	special: { kind: 'specified' | 'alternative'; reference: string; percent: string; from: string; until?: string | null } | null;
	/** The approvals before it, each with the days it held. */
	earlier_special?: { kind: 'specified' | 'alternative'; reference: string; percent: string; from: string; until?: string | null }[];
	year_ends: { date: string; reason: VatYearEndReason }[];
	actual_use: { year_end: string; method: ActualUseMethod; percent?: string | null }[];
};
export type VatYearEndReason = 'deregistration' | 'tax_group_joined' | 'tax_group_left' | 'business_transfer' | 'fta';
export type ActualUseMethod = 'outputs' | 'transaction_count' | 'floorspace' | 'sectoral';
type InputTaxSplit = { taxable: string; exempt: string; residual: string; residual_box10: string };
type SuppliesSplit = { taxable: string; total: string; capital_assets: string };
/** A VAT return's apportionment (`vat.recovery`), with the wash-up it reports. */
export type VatRecovery = {
	start: string;
	end: string;
	method: 'standard' | 'specified' | 'alternative';
	reference: string | null;
	basis: 'input_tax' | 'supplies';
	input_tax: InputTaxSplit;
	supplies: SuppliesSplit | null;
	percent: string;
	computed: boolean;
	recoverable: string;
	recoverable_box10: string;
	annual: {
		year_start: string;
		year_end: string;
		basis: 'input_tax' | 'supplies';
		input_tax: InputTaxSplit;
		supplies: SuppliesSplit | null;
		percent: string;
		computed: boolean;
		recovered: string;
		recoverable: string;
		adjustment: string;
		actual_use: { method: ActualUseMethod; percent: string | null; recoverable: string; threshold: string; adjustment: string } | null;
	} | null;
	capital_assets: {
		asset_id: string;
		name: string;
		year: number;
		intervals: number;
		year_start: string;
		year_end: string;
		input_tax: string;
		initial_percent: string;
		percent: string;
		after_disposal: boolean;
		/** That year's deemed adjustment taken back: a credit note returned the asset. */
		reversal?: boolean;
		adjustment: string;
	}[];
	/** Box 9's computed adjustment: the yearly correction, actual use and capital assets together. */
	adjustment: string;
};

export type FilingKind = 'vat' | 'ct' | 'excise';
export type FilingStatus = 'open' | 'in_review' | 'approved' | 'submitted' | 'filed';
export type FilingState = 'upcoming' | 'current' | 'due' | 'overdue' | 'done';
export type FilingSummary = {
	kind: FilingKind;
	period_start: string;
	period_end: string;
	due_date: string;
	status: FilingStatus;
	days_left: number;
	state: FilingState;
	/** A filed return in the FTA account: what it still owes (absent before the account existed). */
	outstanding?: string | null;
	/** A VAT group member's own return of a period it joined or left within: the days it reports. */
	reporting_start?: string;
	reporting_end?: string;
};
export type FilingNotice = { code: string; date: string };
/** The VAT registration thresholds over the last 12 months (B097). */
export type Registration = {
	registered: boolean;
	from?: string;
	to?: string;
	supplies?: string;
	expenses?: string;
	upcoming?: string;
	upcoming_expenses?: string;
	status: 'required' | 'expected' | 'voluntary' | 'deregistration_due' | null;
	since?: string;
	apply_by?: string;
	/** In a VAT group: the figures are the group's (`representative`); a member's card has none (`member`), nor the
	 * representative's while a member's books cannot be read (`unread`). */
	group?: 'representative' | 'member' | 'unread';
};
export type FilingsOverview = {
	configured: boolean;
	vat: FilingSummary[];
	ct: FilingSummary[];
	excise?: FilingSummary[];
	notices: FilingNotice[];
	registration?: Registration | null;
};

/** Calendar rows on the dashboard or the next return of each tax in Practice. Filed but unpaid returns can still be due. */
export function filingDeadlines<T extends { due_date: string; state: string }>(f: Partial<Record<FilingKind, T | T[] | null>>): T[] {
	const rows = (items?: T | T[] | null) => Array.isArray(items) ? items : items ? [items] : [];
	return [...rows(f.vat), ...rows(f.ct), ...rows(f.excise)].filter((d) => d.state !== 'done').sort((a, b) => a.due_date.localeCompare(b.due_date));
}

/** The FTA account (docs/TAX-FILING.md "FTA account"). */
export type TaxKind = 'vat' | 'excise' | 'ct';
export type Obligation = {
	id: string;
	kind: TaxKind;
	period_start: string | null;
	period_end: string;
	disclosure_id: string | null;
	/** The FTA's reference of the return or disclosure, as recorded. */
	reference?: string | null;
	due: string;
	assessed: string;
	penalties: string;
	paid: string;
	offset: string;
	outstanding: string;
	penalty_estimate: string | null;
	settled_on: string | null;
	state: 'paid' | 'unpaid' | 'overdue';
};
export type CreditLot = {
	id: string;
	kind: TaxKind;
	source: 'return' | 'disclosure' | 'opening' | 'overpayment';
	period_start: string | null;
	origin_end: string;
	amount: string;
	offset: string;
	refunded: string;
	remaining: string;
	lapsed: string;
	expires_on: string;
	refund_by?: string;
	state: 'available' | 'expiring' | 'lapsed' | 'used';
};
export type TaxRefund = {
	id: string;
	kind: TaxKind;
	amount: string;
	submitted_on: string;
	reference: string | null;
	decided_on: string | null;
	approved: string | null;
	paid: string;
	paid_on: string | null;
	status: 'submitted' | 'decided' | 'paid';
};
export type TaxEntry = {
	id: string;
	kind: TaxKind;
	period_start: string | null;
	disclosure_id: string | null;
	entry: string;
	amount: string;
	on_date: string;
	reference: string | null;
	refund_id: string | null;
	bank_tx_id: string | null;
};
export type TaxAccount = {
	obligations: Obligation[];
	lots: CreditLot[];
	refunds: TaxRefund[];
	entries: TaxEntry[];
	available: Record<TaxKind, string>;
	refundable?: Record<TaxKind, string>;
	outstanding: Record<TaxKind, string>;
};

/** A voluntary disclosure (B095). */
/** `company`: a Corporate Tax `losses_received` row's transferor (its line of return schedule 17.2). */
export type DisclosureRow = { box: string; online?: boolean; amount: string; vat: string; note: string; company?: string };
export type Disclosure = {
	assessment_required: boolean;
	unsupported?: boolean;
	reporting_start?: string;
	reporting_end?: string;
	id: string;
	kind: TaxKind;
	period_start: string;
	period_end: string;
	return_due: string;
	status: 'draft' | 'approved' | 'submitted';
	aware_on: string;
	deadline: string | null;
	last_submission: string | null;
	refund_id: string | null;
	refunds: { id: string; on_date: string; reference: string | null; decided_on: string | null }[];
	submitted_on: string | null;
	payment_due: string | null;
	rows: DisclosureRow[];
	reason: string;
	audit_notified: boolean;
	notes: string | null;
	book_to: string | null;
	reference: string | null;
	approved: { by: string; at: string } | null;
	/** The version shown, with its figures: sent back with every change (`409 disclosure_changed` once either changed). */
	revision: string;
	/** Approved, but its figures changed since (another disclosure of the return submitted first): approved again first. */
	changed_since_approval: boolean;
	before: Record<string, unknown>;
	after: Record<string, unknown>;
	difference: string;
	route: 'required' | 'optional' | 'next_return' | 'time_barred';
	/** `provisional`: the 2021 rule after an audit notice, estimated to the submission until the assessment day is known. */
	penalty: { months: number; rate: string; rule: '2026' | '2021'; audit: boolean; amount: string; provisional: boolean };
	/** The day the FTA's tax assessment was received after the audit notice (the 2021 rule's months run to it). */
	assessment_on: string | null;
	outstanding: string | null;
	paid: boolean;
	/** Later filed Corporate Tax returns that used R&D credit this disclosure takes away (each needs a disclosure). */
	rd_overused?: { period_start: string; amount: string }[];
	/** Later filed returns with Small Business Relief that the corrected revenue ends (each needs a disclosure). */
	relief_lost?: string[];
	/** Tax Losses this company transferred to another one that the corrected return no longer leaves (each recipient needs its own disclosure). */
	transfers_reduced?: { company: string; name: string | null; trn: string | null; filed: string; corrected: string }[];
};

/** The period-close checklist (B101). */
export type CloseCheck = { amount?: string; remaining?: string; half_capital?: string; comparison?: import('./bank.ts').ProviderBalance; accounts?: string[]; key: string; count: number; ok: boolean; blocking: boolean; href: string };
export type CloseTask = { id?: string; title: string; assignee: string | null; status: 'open' | 'done'; note?: string | null; done_by?: string | null; done_at?: string | null };
export type CloseChecklist = {
	period_start: string;
	period_end: string;
	closed: boolean;
	books_closed_until: string | null;
	checks: CloseCheck[];
	tasks: CloseTask[];
	ready: boolean;
	signed: { by: string; at: string; override_reason: string | null } | null;
	/** Sign-offs that ended when the books were reopened, oldest first. */
	signed_before: { by: string; at: string | null; override_reason: string | null }[];
	/** The version shown, sent back with every change (`409 close_changed`); none before the first save. */
	updated_at: string | null;
};

/** `reason`: an item a data check adds (the adviser's decision), confirmed with the reason as its note. */
export type ChecklistItem = { item: string; confirmed_by?: string; confirmed_at?: string; note?: string; reason?: boolean };
export type AiFinding = { severity: 'info' | 'warning' | 'error'; title: string; detail: string };
export const VAT_BOXES = ['1a', '1b', '1c', '1d', '1e', '1f', '1g', '2', '3', '4', '5', '6', '7', '8', '9', '10', '11', '12', '13', '14'] as const;
export type VatBoxId = (typeof VAT_BOXES)[number];
/** Boxes the FTA prefills on EmaraTax: our figure is an estimate for reconciliation. */
export const FTA_PREFILLED_BOXES: VatBoxId[] = ['2', '6'];
/** Adjustments on boxes 1a–1g reduce output tax (bad debt relief etc.), so they must be ≤ 0. */
export const NON_POSITIVE_ADJUSTMENT_BOXES: VatBoxId[] = ['1a', '1b', '1c', '1d', '1e', '1f', '1g'];
/** Boxes that take an adjustment (the server's list); 8 and 11 only show the computed totals. Box 10 has none: EmaraTax's
 * VAT 201 has one input tax adjustment column, box 9's. */
export const VAT_ADJUSTABLE_BOXES: VatBoxId[] = [...NON_POSITIVE_ADJUSTMENT_BOXES, '7', '9'];
/** Where a return check's references open: purchases, bank lines, earlier VAT, excise or CT periods, journals, items, else
 * sales, each in the company holding it (`company`: a VAT group member's own). Up to 10, each once: a bank line split
 * across income accounts, or a document with several lines, is listed once per part. */
/** Corporate Tax checks whose refs are the first days of other Tax Periods: links to their returns. */
export const PERIOD_CHECKS = ['ct_filed_return_losses_changed', 'ct_filed_return_relief_lost', 'ct_filed_return_impairment', 'ct_error_no_tax_effect', 'ct_error_loss_unused', 'ct_loan_interest_trued_up'];
/** Checks whose refs open nothing: an amount, a day, or the company of a section of the return itself. */
export const NO_LINK_CHECKS = ['domestic_reverse_charge_sales', 'previous_app_figures_missing', 'previous_app_figures_unreported', 'excise_cut_over_in_period', 'goods_owned_at_deregistration'];
export function checkLinks(code: string, refs: string[], company: (id: string) => string): string[] {
	const purchase = ['blocked_input_claimed', 'box6_differs_from_customs', 'employee_benefit_input_claimed', 'deferred_input_tax_expired'];
	const to = (id: string, c = company(id)) =>
		code.startsWith('expense_') || code.startsWith('input_tax_') || code.startsWith('cash_') || purchase.includes(code)
			? `/c/${c}/expenses${id === '6' ? '' : `?open=${id}`}` // box 6 itself: customs reported imports no purchase has
			: code === 'member_year_unreported' // the member itself
				? `/c/${id}/tax`
			: code.startsWith('bank_income')
				? `/c/${c}/bank?line=${id}`
				: code.startsWith('correction_') || PERIOD_CHECKS.includes(code)
					? `/c/${c}/tax/${code.startsWith('ct_') ? 'ct' : 'vat'}/${id}`
					: code === 'excise_correction_needs_voluntary_disclosure'
						? `/c/${c}/tax/excise/${id}`
						: code === 'income_outside_documents' || code === 'ct_closing_entries'
							? `/c/${c}/accounting?tab=journal`
							: ['excise_content_missing', 'excise_excluded_units_deducted', 'designated_zone_shortage'].includes(code)
								? `/c/${c}/items?open=${id}`
								: code === 'excise_foreign_receipts'
									? `/c/${c}/purchase-orders/${id}`
									: `/c/${c}/invoices/${id}`;
	return [...new Set(refs.map((id) => to(id)))].slice(0, 10);
}
export type VatBox = { box: VatBoxId; amount: string | null; vat: string | null; adjustment: string | null };
export const CT_ADJUSTMENTS = [
	'exempt_income',
	'exempt_income_costs',
	'other_addbacks',
	'other_deductions',
	'connected_excess',
	'connected_excess_purchases',
	'pension_excess',
	'interest_specific',
	'foreign_tax_credit',
	'qfzp_non_qualifying_income',
	'qfzp_interest_expense',
	'qfzp_interest_income',
	'qfzp_depreciation'
] as const;
export type CtAdjustment = (typeof CT_ADJUSTMENTS)[number];

export type VatCorrection = { period: string; box: string; online?: boolean; amount: string; vat: string; note: string; found_on?: string };
/** What a filed return corrected of an earlier one (`corrections_in_returns` of a disclosure's figures). */
export type ReturnCorrection = { return_end: string; box: string; amount: string; vat: string; note: string };
export type BoxFigure = { amount: string; vat: string };
/** Box 7: a net amount and its VAT, with the customs declaration and the reason. */
export type ImportAdjustment = BoxFigure & { reference?: string | null; note: string };
/** One side of the reconciliation of a VAT return with the books' VAT accounts. */
export type VatAccountsSide = { books: string; return: string; entered: string; timing: string; opening: string; unexplained: string; previous_app?: string };

/** A sale billed without VAT before the company was registered, supplied since its registration took effect. */
export type UnregisteredSale = { id: string; number: string | null; date: string | null; customer: string | null; currency: string; amount: string; /** The draft that charges it again. */ charge: string | null };
export type Filing = {
	/** The version shown, with its figures: sent back with every change, which the server refuses once the return (or, for
	 * an approval, its figures) changed (`409 filing_changed`). */
	revision: string;
	ref_companies?: Record<string, string>;
	stockpile?: import('./excise.ts').Stockpile[];
	kind: FilingKind;
	period_start: string;
	period_end: string;
	/** A VAT group member's own return of a period it joined or left within: the days it reports. */
	reporting_start?: string;
	reporting_end?: string;
	due_date: string;
	status: FilingStatus;
	checklist: ChecklistItem[];
	/** `detail`: what a check lists beyond its references, read live (`ct_loan_interest_trued_up`: the loans' true-ups;
	 * `member_year_unreported`: each member's amount; `goods_owned_at_deregistration`: each company's stock and fixed assets). */
	checks: { code: string; severity: 'info' | 'warning' | 'error'; count: number; refs: string[]; detail?: (TrueUp & { company?: string; stock?: string; assets?: string })[] }[];
	adjustments: Record<string, string>;
	/** VAT: corrections of earlier returns reported in this one. */
	corrections?: VatCorrection[];
	/** VAT: boxes 2 and 6 as EmaraTax prefills them. */
	prefilled?: Record<string, BoxFigure>;
	box7?: ImportAdjustment | null;
	/** VAT: whose cut-over falls in the period, with its days before it, and the figures entered from their previous app by
	 * box (none: confirmed that there were none). */
	previous_app_days?: { company: string; from: string; to: string }[];
	previous_app?: Record<string, { from: string; to: string; boxes: Record<string, BoxFigure> }>;
	/** VAT: of the sales billed before the company was registered (check `sales_before_registration`), those the user says
	 * were outside the scope of VAT. */
	out_of_scope_sales?: string[];
	/** VAT: the books' VAT accounts against boxes 12 and 13. */
	vat_accounts?: { output: VatAccountsSide; input: VatAccountsSide; ok: boolean; basis: 'accrual' | 'cash' } | null;
	notes?: string;
	ai_review?: { provider: string; model: string; at: string; findings: AiFinding[]; coverage?: AiCoverage };
	approved?: { by: string; at: string };
	changed_since_approval: boolean;
	/** VAT, live: input tax of purchases not verified as FTA Decision 13/2026 asks (check `input_tax_supplier_unverified`). */
	unverified_input_tax?: string | null;
	filing?: { reference?: string; filed_at?: string; paid_at?: string; via: string; message?: string; figures_sha256?: string; /** Whether the integrator it went through said the FTA has it; absent: taken as said. */ confirmed?: boolean };
	/** Its filed marks corrected or taken back, oldest first: what each said, by whom and why. */
	filing_changes?: { action: 'corrected' | 'taken_back'; reference: string | null; filed_at: string | null; reason: string; by: string; at: string }[];
	/** A return submitted through a filing plugin: what the plugin reports, shown until an owner or admin confirms it. */
	integrator_answer?: { status: 'filed' | 'rejected'; reference: string | null; message: string | null };
	/** CT: errors of earlier Tax Periods corrected in this return (fields 9.5.1-9.5.4). */
	ct_errors?: { period: string; increase: string; revenue?: string; description: string }[];
	/** A filed Corporate Tax return while the books are open to its period's end: the day to close them to. */
	offer_close_books?: string | null;
	/** VAT: input tax deferred until verified (out of box 9 here), and released here. */
	deferred_input_tax?: string | null;
	released_input_tax?: string | null;
	vat?: {
		group_trn?: string;
		emirate_split?: { box: string; amount: string; vat: string; adjustment: string }[];
		emirate: string;
		boxes: VatBox[];
		payable: string;
		documents: { invoices: number; credit_notes: number; expenses: number };
		reverse_charge_sales: string;
		/** Margin-scheme supplies or purchases in the period: answer Yes to the return's margin scheme question. */
		profit_margin_scheme?: boolean;
		refund_requested?: boolean; // box 15, only meaningful when payable < 0
		/** Partial exemption: only for a company that apportions input tax. */
		recovery?: VatRecovery;
		/** A VAT group's return: the tax year each member ended by joining, in box 9's adjustment column. */
		member_years?: { company: string; annual?: VatRecovery['annual']; released: string; adjustment: string }[];
		/** Bills whose input VAT changed after their tax point on a day of the period (`box9` of standard-rated bills,
		 * `box10` of the reverse charge, both in box 9's adjustment column), and the input VAT the cash limit took from
		 * the period's purchases. */
		input_vat?: { box9: string; box10: string; changes: (InputVatChange & { expense_id: string })[]; cash_blocked_vat: string };
		/** Bad-debt relief in the adjustment column of boxes 1a–1g (negative VAT), added by the server. */
		bad_debt_relief?: Partial<Record<VatBoxId, string>>;
		/** Box 6 shows customs' figure: the imports recorded here, and box 7 proposed as the difference. */
		recorded_6?: BoxFigure;
		box7_proposed?: BoxFigure;
		/** The previous app's figures in the boxes. */
		previous_app?: { company: string; from: string; to: string; boxes: ({ box: string } & BoxFigure)[] }[];
		import_adjustment?: { reference?: string | null; note: string };
	};
	ct?: CtFigures;
	excise?: ExciseFigures;
};

export type CtBasis = 'accrual' | 'cash';
export type CtInputs = {
	basis?: CtBasis | null;
	cash_basis_approved?: boolean;
	basis_change_approved?: boolean;
	loss_continuity?: boolean | null;
	turnover?: string | null;
	mne_prior_revenue?: string | null;
	/** A Qualifying Free Zone Person's answers for the period (`QFZP_CONDITIONS` → met). */
	qfzp_conditions?: Record<string, boolean>;
	/** Foreign income and tax paid per source (CT Law Art. 47). */
	foreign_tax?: ForeignSource[];
	/** Income from the participations of the profile (Art. 22-23). */
	participation_income?: ParticipationIncome[];
	/** A Qualifying Free Zone Person's Qualifying IP (MD 229/2025 Art. 4). */
	ip_assets?: IpAsset[];
	/** The period's financial statements audited, the opinion and the auditor. */
	audited?: boolean | null;
	audit_opinion?: string | null;
	auditor?: string | null;
	/** QFZP: the adviser's own expenditure in deriving Qualifying Income (fields 12.1.23-24). */
	qfzp_opex?: string | null;
	qfzp_capex?: string | null;
	/** Written by the group's loss transfers only. */
	loss_transfers?: LossTransfer[];
	/** The R&D Tax Credit claimed (Cabinet Decision 215/2025 Art. 9). */
	rd?: RdClaim | null;
};
export const AUDIT_OPINIONS = ['unmodified', 'qualified', 'adverse', 'disclaimer'] as const;
export const CT_ADD_BACKS = [
	'client_entertainment_addback',
	'fines',
	'donations_non_qualifying',
	'bribes',
	'distributions',
	'corporate_tax',
	'foreign_tax',
	'owner_drawings',
	'private_use',
	'connected_excess',
	'pension_excess',
	'interest_specific',
	'exempt_income_costs',
	'transfer_pricing',
	'other'
] as const;
/** Corporate Tax computation for one Tax Period (backend/src/corporate_tax.rs). */
export type CtFigures = {
	taxable_person: boolean;
	entity: 'juridical' | 'natural_person';
	first_period: boolean;
	registration_waiver_by?: string;
	basis: CtBasis;
	basis_requested: CtBasis;
	basis_change?: { from: CtBasis; adjustment: string; approval_required: boolean };
	/** The first return after a Tax Group: it goes on with the group's accrual basis. */
	basis_from_group?: boolean;
	revenue: string;
	revenue_accrual: string;
	tp_revenue_adjustment?: string;
	revenue_cash: string;
	pnl: { revenue: string; cost_of_sales: string; gross_profit: string; operating_expenses: string; other_income: string; profit_before_tax: string };
	accounting_profit: string;
	add_backs: Partial<Record<(typeof CT_ADD_BACKS)[number], string>> & Record<'client_entertainment' | 'staff_entertainment' | 'total', string>;
	connected_persons_paid: string;
	/** Return section 9.2: interest expenditure and income from the interest accounts, and the net (Art. 30). */
	interest?: { expense: string; income: string; net: string; excluded: boolean };
	exempt_income: string;
	other_deductions: string;
	income_before_losses: string;
	mne_member?: boolean;
	sbr_eligible: boolean;
	sbr_elected: boolean;
	sbr_blockers: string[];
	tax_without_sbr: string | null;
	losses: { available: string; used: string; created: string; forfeited: string; carried_forward: string };
	taxable_income: string;
	zero_rate_band: string;
	tax_due: string;
	foreign_tax_credit: string;
	payable: string;
	warnings: string[];
	inputs: CtInputs;
	/** What Art. 39 continuity was taken as; `register`: the shareholder register said so (no answer stored). */
	loss_continuity?: { holds: boolean; register: boolean; listed?: boolean };
	transfer_pricing?: TpSchedule;
	/** Present for a Qualifying Free Zone Person. */
	qfzp?: QfzpResult | null;
	qfzp_schedule?: QfzpSchedule;
	/** Schedule 19, when the limitation applies or interest was carried. */
	interest_cap?: InterestCap;
	foreign_credits?: { country: string; income: string; tax_paid: string; attributable: string; credit: string; unused?: string }[];
	participations?: { lines: { participation: string; name: string; kind: string; date: string; amount: string; exempt: boolean; exempt_portion?: string; reason: string; recaptured?: string; election?: boolean }[]; exempt: string };
	realisation?: { option: string; from: string; unrealised: string };
	loss_transfers?: { lines: LossTransfer[]; received_used: string; received_unused: string; transferred: string };
	/** Master file and local file required (MD 97/2023 Art. 2(1)): why. */
	tp_documentation?: 'revenue' | 'mne_group';
	/** The R&D Tax Credit, when the company has pre-approved projects or credits were carried in. */
	rd?: RdFigures;
	/** The return as EmaraTax shows it (docs/CORPORATE-TAX.md "The return as EmaraTax shows it"): a taxable person's. */
	accounting_schedule?: CtSchedule;
	tax_summary?: CtSummaryLine[];
};
/** A loan's final settlement that booked principal the app still showed against interest (docs/FACILITIES.md), with
 * each earlier Tax Period's share (its first day) and the status of each return: the settlement period's (`status`)
 * and each share's. */
/** `group`: the settlement period's return is a Tax Group's (as each share's `group` for its period). */
export type TrueUp = { loan: string; name: string; date: string; amount: string; status: FilingStatus; group?: boolean; periods: { start: string; amount: string; status: FilingStatus; group?: boolean }[] };
/** A line of the EmaraTax return: its amount and the whole dirhams EmaraTax shows (null: the salaries line of an
 * approved return, a payroll total, for a member without payroll totals). */
export type CtLine = { key: string; amount: string | null; aed: string | null };
export type CtSummaryLine = CtLine & { line: number };
/** The accounting schedule; on the cash basis without other comprehensive income and financial position. `audit`:
 * why audited statements are required (none: not required), and the return's answers. */
export type CtSchedule = {
	basis: CtBasis;
	profit_or_loss: CtLine[];
	comprehensive_income: CtLine[] | null;
	financial_position: CtLine[] | null;
	employees: string;
	ebitda: CtLine;
	intercompany_difference?: string;
	audit?: { required: string[]; audited?: boolean | null; opinion?: string | null; auditor?: string | null };
};
/** CT Law Art. 4(1): the paragraph an Exempt Person falls under; (f) to (i) apply to the FTA. */
export const EXEMPTION_CATEGORIES = ['a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i'] as const;
export type Exemption = { category: string; applied_on?: string | null; approved_ref?: string | null; effective_from?: string | null };
export type CtProfile = {
	entity: 'juridical' | 'natural_person';
	resident: boolean;
	qualifying_free_zone: boolean;
	mne_member: boolean;
	exempt: boolean;
	exemption?: Exemption | null;
	/** A bank or insurance provider: outside the interest limitation rule (Art. 30(6)). */
	bank_or_insurer: boolean;
	/** Shares listed on a Recognised Stock Exchange: no ownership continuity test (Art. 39(3)). */
	listed?: boolean;
	/** Under the regulatory oversight of a competent authority in the UAE: no Market Value limit for Connected Persons (Art. 36(6)(b)). */
	regulated?: boolean;
	/** Own accounts holding interest, besides 4150 / 7150 (or the codes those roles moved to). */
	interest_accounts: string[];
	basis: CtBasis;
	opening_losses: { origin_end: string; amount: string }[];
	history: { start: string; end: string; revenue: string }[];
	related_parties: Party[];
	qfzp_rules: QfzpRule[];
	qfzp_activities?: string[];
	mne_group_revenue?: string | null;
	/** The realisation basis election (Art. 20(3)): irrevocable. */
	realisation?: { option: string; from: string; accounts: string[]; approved_ref?: string } | null;
	participations?: Participation[];
};

export const AI_PROVIDERS = ['none', 'anthropic', 'openai', 'xai', 'google', 'qwen', 'deepseek'] as const;
export type AiProvider = (typeof AI_PROVIDERS)[number];
// Economy defaults: the cheapest model of each provider (users can knowingly pick a stronger one).
export const AI_DEFAULT_MODELS: Record<Exclude<AiProvider, 'none'>, string> = {
	anthropic: 'claude-haiku-5-5',
	openai: 'gpt-6-luna',
	xai: 'grok-4.3',
	google: 'gemini-3.5-flash-lite',
	qwen: 'qwen3.8-flash',
	deepseek: 'deepseek-flash'
};
export type AiTier = 'economy' | 'balanced' | 'best';
export type AiModel = { id: string; tier: AiTier; input_per_mtok: number | null; output_per_mtok: number | null };
/** The company's AI switch: on only by an owner's or admin's decision. */
export type AiSwitch = { ai_enabled: boolean; ai_enabled_by: string | null; ai_enabled_at: string | null; ai_consent_version: number | null };
export type AiSettings = AiSwitch & {
	provider: AiProvider;
	model: string;
	has_api_key: boolean;
	consent: boolean;
	catalog?: Record<Exclude<AiProvider, 'none'>, AiModel[]>;
};

// Phase 3: trash, document inbox, import/export ---------------------------------------------------

export type TrashType = 'customer' | 'invoice' | 'expense' | 'document' | 'file' | 'folder';
export type TrashItem = {
	type: TrashType;
	id: string;
	label: string;
	deleted_at: string;
	deleted_by: string | null;
	/** null for a voided booked record: kept for the legal retention period, never purged. */
	purge_at: string | null;
	kept: boolean;
};

export type DocumentStatus = 'new' | 'parsed' | 'failed' | 'converted';
export type DocumentItem = {
	id: string;
	status: DocumentStatus;
	filename: string;
	mime: string;
	size: number;
	uploaded_by: string;
	created_at: string;
	parsed?: { suggestion: Partial<ExpenseInput>; confidence: 'high' | 'medium' | 'low'; notes?: string; at: string };
	error?: string;
	expense_id?: string;
	/** Photographed page by page: how many pages its PDF holds. */
	pages?: number | null;
};

/** A version of a purchase's file (`/expenses/:id/attachments`). */
export type AttachmentVersion = {
	version: number;
	sha256: string;
	type: string;
	size: number;
	pages: number | null;
	added_by: string | null;
	added_at: string;
	removed_by: string | null;
	removed_at: string | null;
	current: boolean;
};
/** An amendment of a record in a period (`/audit/amendments`). */
export type Amendment = {
	id: string;
	at: string;
	kind: string;
	record_id: string;
	user: string | null;
	via: string | null;
	changes: { field: string; old: unknown; new: unknown }[];
};

export type ImportResult = {
	dry_run: boolean;
	created: { customers?: number; invoices?: number; expenses?: number };
	skipped: number;
	/** Purchases whose supplier document is already recorded (`date`) or on an earlier row (`of_row`); counted in `skipped`. */
	duplicates?: { row: number; date?: string; of_row?: number }[];
	/** The Central Bank's rate a foreign-currency purchase without one of its own is brought in at. */
	rates?: { row: number; currency: string; rate: string; date: string }[];
	/** What an advance, a credit note, a loan or an open cheque had settled of a bill: owed again here. */
	applied?: { row: number; amount: string; currency: string }[];
	errors: { section?: string; row: number; fields: Record<string, string> }[];
};

// Phase 4: online payments, AI agent ---------------------------------------------------------------

export type OnlinePayment = {
	/** `stripe` or `plugin:<install id>`. */
	provider: string;
	url: string;
	amount: string;
	currency: string;
	active: boolean;
	created_at: string;
	last_checked_at?: string;
	/** An on-demand provider: `url` is Fiscenvo's lasting pay link; each click opens a session for what is due then. */
	on_demand?: boolean;
	/** Why the last check of its links failed, until one succeeds. */
	last_error?: string | null;
};
/** `on_demand`: Stripe links are Fiscenvo's pay page (PLUGIN_KEY set), else Stripe Payment Links. */
export type PaymentSettings = { provider: 'none' | 'stripe'; has_secret_key: boolean; mode: 'test' | 'live' | null; on_demand?: boolean };

export type ChatAction = { tool: string; ok: boolean; summary: string; link?: string };
/** A critical action the assistant prepared; the user confirms or cancels it. */
export type PendingAction = { id: string; tool: string; summary: string; state: 'pending' | 'confirmed' | 'cancelled' };
export type ChatMessage = { role: 'user' | 'assistant'; text: string; at: string; actions?: ChatAction[]; pending?: PendingAction[] };
export type Chat = {
	id: string;
	title: string;
	created_at: string;
	updated_at: string;
	expires_at: string;
	provider: string;
	model: string;
	messages: ChatMessage[];
};
export type ChatSummary = Pick<Chat, 'id' | 'title' | 'updated_at' | 'expires_at'>;
