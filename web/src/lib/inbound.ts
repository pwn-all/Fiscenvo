// Inbound supplier e-invoice API types (backend/src/inbound.rs).
export type InboundStatus = 'ready' | 'invalid' | 'converted' | 'dismissed';
export type InboundSummary = {
	id: string;
	source: 'upload' | 'inbox' | 'supplier';
	status: InboundStatus;
	received_at: string;
	expense_id?: string;
	filename?: string;
	error?: string;
	kind?: 'invoice' | 'credit_note';
	number?: string;
	issue_date?: string;
	supplier_name?: string;
	supplier_trn?: string;
	currency?: string;
	total?: string;
	checks?: string[];
	duplicate_of?: { kind: 'expense' | 'inbound'; id: string } | null;
};
export type Party = { name: string; trn?: string; country?: string; endpoint?: string };
export type InboundParsed = {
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
	payable: string;
	checks: string[];
};
export type InboundDetail = InboundSummary & {
	parsed?: InboundParsed | null;
	suggestion?: { treatment: string; category: string };
	/** An open purchase order this invoice likely bills (same supplier and amount). */
	purchase_order?: { id: string; number: string; total: string; status: string } | null;
};
