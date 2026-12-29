// Inventory across locations (backend/src/inventory.rs, docs/ITEMS.md "Locations").
import type { Supplier } from './purchasing.ts';
import { decimalInput, wholeInput } from './calc.ts';
import type { Emirate } from './types.ts';
import type { LotLine, Movement, Tracking } from './items.ts';

export type Location = {
	updated_at?: string;
	id: string;
	main: boolean;
	name: string;
	/** Tracking dimension values (B115) of what sells from here and of its stock adjustments, by default. */
	dims?: Record<string, string>;
	code?: string | null;
	address?: string | null;
	/** The emirate of this establishment: its sales go in that VAT 201 box; none: the company's. */
	emirate?: Emirate | null;
	archived: boolean;
	/** FTA number of the designated zone this location is (docs/EXCISE.md). */
	designated_zone?: string | null;
	zone_customs?: boolean;
	/** Shelves or bins inside the location. */
	bins?: string[];
};
/** `default_location_id`: this member's default, what new documents start with. */
export type Locations = { locations: Location[]; default_location_id: string };
export type InventorySettings = { default_location_id?: string | null; member_locations: Record<string, string> };

export type TransferStatus = 'draft' | 'sent' | 'received' | 'cancelled';
/** `lots`: taken from the source (resolved when sent); `to_bin`: where they go at the destination. */
export type TransferLine = { item_id: string; quantity: string; lots?: LotLine[]; to_bin?: string | null };
export type Transfer = {
	updated_at?: string;
	id: string;
	number: string;
	status: TransferStatus;
	from_location_id: string;
	to_location_id: string;
	lines: TransferLine[];
	notes?: string | null;
	/** The FTA's reference for a movement in or out of a designated zone (the Excise FAF's TransferID). */
	fta_reference?: string | null;
	sent_date?: string | null;
	received_date?: string | null;
	created_by?: string | null;
	created_at: string;
};

export type CountStatus = 'draft' | 'submitted' | 'approved' | 'cancelled';
export type CountSummary = { id: string; number: string; status: CountStatus; location_id: string; date: string; full: boolean; lines: number; counted: number };
/** One sheet line per item, bin and batch. */
export type CountLine = {
	item_id: string;
	lot?: string | null;
	bin?: string | null;
	expected: string;
	counted?: string | null;
	name?: string | null;
	sku?: string | null;
	unit_code?: string | null;
	tracking?: Tracking;
	variance?: string | null;
	variance_value?: string | null;
};
export type Count = Omit<CountSummary, 'lines' | 'counted'> & {
	lines: CountLine[];
	updated_at: string;
	notes?: string | null;
	created_by?: string | null;
	submitted_by?: string | null;
	approved_by?: string | null;
	movements: string[];
	variance_value: string;
};

export const countKey = (l: Pick<CountLine, 'item_id' | 'lot' | 'bin'>) => JSON.stringify([l.item_id, l.lot ?? '', l.bin ?? '']);

/** An untouched cell belongs to the counter who saved it, even when our older sheet shows a blank. */
export function changedCounts(lines: CountLine[], typed: Record<string, string>) {
	return lines.flatMap((l) => {
		const value = typed[countKey(l)];
		if (value === undefined) return [];
		const counted = decimalInput(value).trim() || null;
		const previous_counted = l.counted ?? null;
		return counted === previous_counted ? [] : [{ item_id: l.item_id, lot: l.lot ?? null, bin: l.bin ?? null, counted, previous_counted }];
	});
}

export type Suggestion = {
	item_id: string;
	name: string;
	sku?: string | null;
	unit_code: string;
	/** null: the overall reorder point on all stock. */
	location_id: string | null;
	on_hand: string;
	/** Of it, promised to customers on confirmed sales orders. */
	reserved: string;
	on_order: string;
	daily_demand?: string;
	order_by?: string;
	stock_out?: string;
	level: string;
	quantity: string;
	unit_cost: string;
	supplier: Supplier | null;
};

export type ValuationRow = { item_id: string; name: string; sku?: string | null; unit_code: string; location_id: string | null; quantity: string; average: string; value: string };
export type Valuation = { date: string; location_id: string | null; rows: ValuationRow[]; locations: { id: string; name: string; value: string }[]; in_transit: string; total_value: string; ledger?: string };

/** Per-location average cost from a date (IAS 2.25–27) and the expiry warning window. */
export type StockOptions = { location_costing_from: string | null; expiry_warning_days: number };
export type Place = { location_id: string; bin: string | null; quantity: string };
export type LotRow = { item_id: string; name: string; sku?: string | null; unit_code: string; tracking: Tracking; lot: string; expiry: string | null; received: string | null; on_hand: string; in_transit: string; places: Place[] };
export type LotTrace = { item_id: string; name: string; tracking: Tracking; lot: string; expiry: string | null; on_hand: string; places: Place[]; movements: (Movement & { bin?: string | null })[] };
export type Fefo = { lots: LotLine[]; unallocated: string };
export type LookupMatch = { item_id: string; name: string; sku?: string | null; tracking: Tracking; lot: string | null; expiry: string | null };
export type ExpiryRow = { item_id: string; name: string; sku?: string | null; unit_code: string; lot: string; expiry: string; days_left: number; location_id: string; bin: string | null; quantity: string; value: string };
export type ExpiryReport = { days: number; today: string; rows: ExpiryRow[] };
/** The longest warning window, as the server has it (`/stock/expiry`, `/stock/options`). */
export const MAX_EXPIRY_DAYS = 3650;
/** The query of the expiry report and of its downloads (no days: the company's window); null when the typed days are none. */
export function expiryQuery(days: string, location: string, format = ''): string | null {
	const p = new URLSearchParams();
	const within = wholeInput(days, MAX_EXPIRY_DAYS);
	if (days.trim() && within === null) return null;
	if (within) p.set('days', within);
	if (location) p.set('location', location);
	if (format) p.set('format', format);
	return p.toString();
}

export type StockReceipt = { movement_id: string; item_id: string; name: string; sku?: string | null; date: string; quantity: string; unit_cost: string; value: string; location_id: string; reference: string };
export type LandedExpense = { id: string; date: string; supplier_name: string; document_number?: string | null; description?: string | null; cost: string; allocated: string; available: string; credit_note?: boolean; /** The receipts of the bill a credit note is for. */ movement_ids?: string[] };
export const CHARGES = ['freight', 'duty', 'insurance', 'clearing', 'other'] as const;
export const METHODS = ['quantity', 'value', 'weight'] as const;
export type LandedCost = {
	id: string;
	number: string;
	status: 'posted' | 'cancelled';
	expense_id: string;
	charge: (typeof CHARGES)[number];
	method: (typeof METHODS)[number];
	amount: string;
	date: string;
	lines: { movement_id: string; item_id: string; quantity: string; value: string; amount: string }[];
	notes?: string | null;
	created_by?: string | null;
	created_at: string;
};
export type AssemblyComponent = { item_id: string; quantity: string; lots?: LotLine[]; value?: string };
export type Assembly = {
	id: string;
	number: string;
	status: 'done' | 'cancelled';
	kind: 'assembly' | 'disassembly';
	item_id: string;
	quantity: string;
	date: string;
	location_id: string;
	lots: LotLine[];
	components: AssemblyComponent[];
	labour?: string | null;
	total_cost: string;
	unit_cost: string;
	notes?: string | null;
	created_by?: string | null;
	created_at: string;
};

export const TRANSFER_TONE: Record<TransferStatus, string> = { draft: '', sent: 'info', received: 'ok', cancelled: 'danger' };
export const COUNT_TONE: Record<CountStatus, string> = { draft: '', submitted: 'warn', approved: 'ok', cancelled: 'danger' };

/** A location's name; the main one may still be unnamed (`main` is the translated fallback). */
export const locName = (list: Location[], id: string | null | undefined, main: string) => {
	const l = list.find((x) => x.id === id);
	return l ? l.name || main : '';
};

/** Suggestions to order grouped by preferred supplier (same TRN, else same name), unassigned last. */
export function bySupplier(list: Suggestion[]): { key: string; supplier: Supplier | null; lines: Suggestion[] }[] {
	const groups = new Map<string, { key: string; supplier: Supplier | null; lines: Suggestion[] }>();
	for (const s of list) {
		const key = s.supplier ? s.supplier.trn || s.supplier.name.trim().toLowerCase() : '';
		const g = groups.get(key) ?? { key, supplier: s.supplier, lines: [] };
		g.lines.push(s);
		groups.set(key, g);
	}
	return [...groups.values()].sort((a, b) => (!a.key ? 1 : !b.key ? -1 : a.supplier!.name.localeCompare(b.supplier!.name)));
}
