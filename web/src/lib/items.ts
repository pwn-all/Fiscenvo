// Catalogue and inventory types (backend/src/items.rs, docs/ITEMS.md).
import type { ItemType, TaxCategory } from './types.ts';

export type ItemData = {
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
	cost?: string;
	track_stock: boolean;
	reorder_level?: string;
	archived: boolean;
	/** Tile group at the point of sale. */
	category?: string;
	/** What a scanner reads (EAN/UPC or the shop's own code). */
	barcode?: string;
};
export type Stock = { on_hand: string; average: string; value: string; low: boolean };
export type Item = ItemData & { id: string; created_at: string; updated_at: string; stock: Stock | null };
export type MovementKind = 'opening' | 'receipt' | 'adjustment' | 'return' | 'sale';
export type Movement = {
	date: string;
	kind: MovementKind;
	quantity: string;
	unit_cost: string;
	value: string;
	on_hand: string;
	average: string;
	source_id: string;
	reference: string;
};
export type ItemDetail = Item & { movements: Movement[] };
export type Suggestion = { item: ItemData; confidence: 'high' | 'medium' | 'low'; errors: Record<string, string> };
export type SuggestResult = { suggestions: Suggestion[]; notes?: string | null };
export type StockSummary = {
	items: { id: string; name: string; on_hand: string; value: string; low: boolean }[];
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
	archived: false
});

/** People type HS codes with dots and spaces (8471.30.00); the server stores digits. */
export const hsDigits = (v?: string) => (v ?? '').replace(/[^0-9A-Za-z]/g, '');
