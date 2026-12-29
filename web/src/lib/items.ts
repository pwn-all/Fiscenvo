// Catalogue and inventory types (backend/src/items.rs, docs/ITEMS.md).
import type { ItemType, Line, TaxCategory } from './types.ts';
import type { Supplier } from './purchasing.ts';
import type { ExciseItem } from './excise.ts';

/** What a picked item brings to its line. All of it, also where the item has nothing: no account, tag, code or purchase of the
 * item picked there before it stays. */
export const itemLine = (item: ItemData): Partial<Line> => ({
	name: item.name,
	description: item.description || item.name,
	item_type: item.item_type,
	unit_code: item.unit_code,
	hs_code: item.item_type === 'S' ? undefined : item.hs_code,
	service_code: item.item_type === 'G' ? undefined : item.service_code,
	// Its sales account and dimensions (B115, B116); the server fills them too when left out.
	account: item.sales_account ?? undefined,
	dims: item.dims && Object.keys(item.dims).length ? { ...item.dims } : undefined,
	gtin: undefined,
	rc_goods_type: undefined,
	origin_country: undefined,
	would_be_taxable: undefined,
	purchase_price: undefined,
	margin_sources: undefined
});

/** Quantity changes may finish out of order. Only the latest request for each line can set its price. `failed` holds the lines
 * whose price could not be read: they still show the one before. */
export function priceRequests(failed: Set<object> = new Set()) {
	type Row = { unit_price: string };
	type Price = { price: string; currency: string };
	const pending = new Map<Row, Promise<void>>();
	return {
		cancel(line: Row) {
			pending.delete(line);
			failed.delete(line);
		},
		update(line: Row, currency: string, lookup: Promise<Price | null>) {
			failed.delete(line);
			const job = lookup.then(
				(p) => {
					if (pending.get(line) !== job) return;
					pending.delete(line);
					// The catalogue fallback is a price too, even when no list covers the quantity.
					if (p) line.unit_price = p.currency === currency ? p.price : '';
				},
				() => {
					if (pending.get(line) !== job) return;
					pending.delete(line);
					failed.add(line);
				}
			);
			pending.set(line, job);
		},
		async settle() {
			while (pending.size) await Promise.all(pending.values());
		}
	};
}

export type ItemData = {
	lead_time_days?: number;
	safety_days?: number;
	name: string;
	description?: string;
	sku?: string;
	item_type: ItemType;
	unit_code: string;
	price: string;
	currency: string;
	tax_category: TaxCategory;
	/** Why an exempt item is exempt (Decree-Law Art. 46), carried to invoice lines. */
	exemption_code?: string;
	hs_code?: string;
	/** Service accounting code (PINT AE BTAE-17) of a service, carried to invoice lines. */
	service_code?: string;
	cost?: string;
	track_stock: boolean;
	reorder_level?: string;
	reorder_quantity?: string;
	/** Per-location reorder points; they replace the overall one. */
	reorder?: { location_id: string; level: string; quantity?: string }[];
	supplier?: Supplier | null;
	/** Excise goods only (docs/EXCISE.md). */
	excise?: ExciseItem | null;
	archived: boolean;
	/** Tile group at the point of sale. */
	category?: string;
	/** What a scanner reads (EAN/UPC or the shop's own code). */
	barcode?: string;
	/** Stock items only: batches (with expiry) or one serial number per unit. */
	tracking?: Tracking;
	/** A kit when stock is not tracked (selling it issues the components); a bill of materials when it is. */
	components?: Component[];
	/** Kilograms per unit (landed costs by weight). */
	weight?: string | null;
	/** Outside the Tax Refunds for Tourists Scheme: a tax-free tag does not count it. */
	tourist_refund_excluded?: boolean;
	/** Custom fields (docs/CUSTOMIZATION.md). */
	/** Income account its sales post to, expense account of its purchase-order bills (B116); none: the defaults. */
	sales_account?: string | null;
	purchase_account?: string | null;
	/** Tracking dimension values its lines take by default (B115). */
	dims?: Record<string, string>;
	custom_fields?: Record<string, unknown>;
};
export type Tracking = 'none' | 'batch' | 'serial';
/** Where units are: a batch or serial number, a bin of the location, a quantity (always positive), an inbound batch's expiry. */
export type LotLine = { lot?: string | null; bin?: string | null; quantity: string; expiry?: string | null };
export type Component = { item_id: string; quantity: string };
export type LotBalance = { location_id: string; bin: string | null; lot: string | null; quantity: string; expiry: string | null };
/** `locations`: units per location id; `in_transit`: sent on a transfer, not received yet. */
/** `reserved`: ordered on confirmed sales orders and not delivered yet; `available` = on hand − reserved. */
export type Stock = {
	on_hand: string;
	average: string;
	value: string;
	low: boolean;
	locations: Record<string, string>;
	in_transit: string;
	reserved?: string;
	available?: string;
	lots?: LotBalance[];
};
export type Item = ItemData & { id: string; created_at: string; updated_at: string; stock: Stock | null };
export type MovementKind = 'value' | 'opening' | 'receipt' | 'transfer' | 'excise' | 'stamps' | 'adjustment' | 'return' | 'sale' | 'delivery' | 'move' | 'assembly' | 'landed' | 'price';
export type Movement = {
	date: string;
	kind: MovementKind;
	quantity: string;
	unit_cost: string;
	value: string;
	on_hand: string;
	average: string;
	location_id: string;
	location_on_hand: string;
	source_id: string;
	reference: string;
	lots?: LotLine[];
};
/** A stored movement: the document it belongs to, else the purchase that pays it and what its correction starts from. */
export type StockEntry = {
	document: { kind: 'purchase_order' | 'stock_count'; id: string; number: string } | null;
	bill: string | null;
	excise: string | null;
	permit_no: string | null;
	supplier_excise_declaration: { per_unit: string; file: string; version_id?: string | null } | null;
	dims: Record<string, string>;
	/** Opening stock whose value the opening journal has. */
	in_journal?: boolean;
};
/** Entered by mistake and taken back: it counts nowhere, the history keeps it. */
export type TakenBack = Movement & { taken_back: { at: string; by: string; reason: string } };
export type ItemDetail = Item & { movements: Movement[]; entries: Record<string, StockEntry>; taken_back: TakenBack[] };

/** Whether stock then stands below nothing on a day since movement `at` of `movements` (newest first), once it is taken back. */
export const leavesShort = (movements: Pick<Movement, 'on_hand' | 'quantity'>[], at: number): boolean =>
	Number(movements[at]!.quantity) > 0 && movements.slice(0, at + 1).some((m) => Number(m.on_hand) - Number(movements[at]!.quantity) < 0);
export type Suggestion = { item: ItemData; confidence: 'high' | 'medium' | 'low'; errors: Record<string, string> };
export type SuggestResult = { suggestions: Suggestion[]; notes?: string | null };
export type StockSummary = {
	items: { id: string; name: string; on_hand: string; value: string; low: boolean; reserved?: string; available?: string }[];
	low_stock: { id: string; name: string; on_hand: string }[];
	total_value: string;
};

export const emptyItem = (vatRegistered: boolean): ItemData => ({
	name: '',
	item_type: 'S',
	unit_code: 'C62',
	price: '',
	currency: 'AED',
	tax_category: vatRegistered ? 'S' : 'O',
	track_stock: false,
	custom_fields: {},
	archived: false
});

/** People type HS codes with dots and spaces (8471.30.00); the server stores digits. */
export const hsDigits = (v?: string) => (v ?? '').replace(/[^0-9A-Za-z]/g, '');

/** What is left to assign to batches, serials or bins (negative: too many). */
export const lotsLeft = (quantity: string, lots: LotLine[]) =>
	Math.round((Math.abs(Number(quantity) || 0) - lots.reduce((a, l) => a + (Number(l.quantity) || 0), 0)) * 10000) / 10000 || 0; // `|| 0`: never -0

/** The first batches or serials up to a lowered quantity (the server refuses lots beyond the line's quantity). */
export function trimLots(lots: LotLine[], quantity: string): LotLine[] {
	let left = Math.abs(Number(quantity));
	if (!(left > 0)) return lots; // mid-typing or invalid: keep them
	const out: LotLine[] = [];
	for (const l of lots) {
		if (left <= 0) break;
		const q = Math.min(Number(l.quantity) || 0, left);
		out.push(q === Number(l.quantity) ? l : { ...l, quantity: String(q) });
		left = Math.round((left - q) * 10000) / 10000;
	}
	return out;
}

/** A batch's expiry against today and the warning window: expired, expiring within `days`, or fine (null). */
export function expiryState(expiry: string | null | undefined, today: string, days: number): 'expired' | 'expiring' | null {
	if (!expiry) return null;
	if (expiry < today) return 'expired';
	const [y, m, d] = today.split('-').map(Number) as [number, number, number];
	return expiry <= new Date(Date.UTC(y, m - 1, d + days)).toISOString().slice(0, 10) ? 'expiring' : null;
}
