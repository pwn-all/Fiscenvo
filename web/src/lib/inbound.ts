// Inbound supplier e-invoice API types (backend/src/inbound.rs).
export type InboundStatus = 'ready' | 'invalid' | 'converted' | 'dismissed';
export type InboundSummary = {
	id: string;
	source: 'upload' | 'inbox' | 'supplier' | 'asp' | 'email';
	/** Who emailed it to the mailbox for bills (`source` "email"): a copy, not an e-invoicing delivery. */
	sender?: string | null;
	status: InboundStatus;
	received_at: string;
	expense_id?: string;
	filename?: string;
	error?: string;
	/** Why it could not be read, as a code the web translates (`inberr.<code>`); `error` is the English. */
	error_code?: string | null;
	kind?: 'invoice' | 'credit_note';
	number?: string;
	issue_date?: string;
	supplier_name?: string;
	supplier_trn?: string;
	currency?: string;
	total?: string;
	checks?: string[];
	/** The checks that stop a conversion until confirmed with a reason (inbound.rs `BLOCKING`). */
	blocking?: string[];
	duplicate_of?: { kind: 'expense' | 'inbound'; id: string } | null;
	/** A tax invoice (389) or credit note (261) our customer raised for us under self-billing: booked as our sale. */
	raised_by_buyer?: boolean;
	/** The sale it was booked as. */
	invoice_id?: string | null;
};
export type Party = { name: string; trn?: string; country?: string; endpoint?: string };
export type InboundParsed = {
	order_reference?: string;
	kind: 'invoice' | 'credit_note';
	number: string;
	issue_date: string;
	due_date?: string;
	currency: string;
	exchange_rate?: string;
	supplier: Party;
	buyer: Party;
	lines: { description: string; quantity: string; unit_code?: string; unit_price?: string; net: string; tax_category?: string; tax_percent?: string }[];
	taxes: { category: string; percent?: string; taxable: string; tax: string }[];
	tax_exclusive: string;
	tax: string;
	tax_aed?: string;
	tax_inclusive: string;
	tax_inclusive_aed?: string;
	prepaid: string;
	payable: string;
	checks: string[];
};
type OrderMatch = { id: string; number: string; total: string; status: string };
export type InboundDetail = InboundSummary & {
	parsed?: InboundParsed | null;
	suggestion?: { treatment: string; category: string };
	advances?: { id: string; date: string; description: string; balance: string }[];
	totals_match?: boolean;
	/** Taxable amounts of the VAT breakdown that its lines and charges do not come to (`tax_base`). */
	tax_base_gaps?: { category: string; percent?: string | null; stated: string; lines: string }[] | null;
	preview?: { description: string; category: string; treatment: string; net_amount: string; vat_amount: string }[];
	/** The company's item each line is (by GTIN, else the seller's item id as SKU), when one is. */
	line_items?: ({ id: string; name: string } | null)[];
	/** An open purchase order this invoice likely bills (same supplier and amount). */
	purchase_order?: OrderMatch | null;
	/** Open orders of this supplier to choose from, when its reference names none of ours. */
	order_choices?: OrderMatch[];
	/** The expected bill of a recurring schedule it most likely is: converting it with `replaces` books it instead. */
	expected_bill?: { id: string; date: string; description: string; net_amount: string; currency: string } | null;
};
