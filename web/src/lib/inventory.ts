// Inventory across locations (backend/src/inventory.rs, docs/ITEMS.md "Locations").
import type { Supplier } from './purchasing.ts';

export type Location = {
	id: string;
	main: boolean;
	name: string;
	code?: string | null;
	address?: string | null;
	archived: boolean;
	/** FTA number of the designated zone this location is (docs/EXCISE.md). */
	designated_zone?: string | null;
	zone_customs?: boolean;
};
/** `default_location_id`: this member's default, what new documents start with. */
export type Locations = { locations: Location[]; default_location_id: string };
export type InventorySettings = { default_location_id?: string | null; member_locations: Record<string, string> };

export type TransferStatus = 'draft' | 'sent' | 'received' | 'cancelled';
export type TransferLine = { item_id: string; quantity: string };
export type Transfer = {
	id: string;
	number: string;
	status: TransferStatus;
	from_location_id: string;
	to_location_id: string;
	lines: TransferLine[];
	notes?: string | null;
	sent_date?: string | null;
	received_date?: string | null;
	created_by?: string | null;
	created_at: string;
};

export type CountStatus = 'draft' | 'submitted' | 'approved' | 'cancelled';
export type CountSummary = { id: string; number: string; status: CountStatus; location_id: string; date: string; full: boolean; lines: number; counted: number };
export type CountLine = {
	item_id: string;
	expected: string;
	counted?: string | null;
	name?: string | null;
	sku?: string | null;
	unit_code?: string | null;
	variance?: string | null;
	variance_value?: string | null;
};
export type Count = Omit<CountSummary, 'lines' | 'counted'> & {
	lines: CountLine[];
	notes?: string | null;
	created_by?: string | null;
	submitted_by?: string | null;
	approved_by?: string | null;
	movements: string[];
	variance_value: string;
};

export type Suggestion = {
	item_id: string;
	name: string;
	sku?: string | null;
	unit_code: string;
	/** null: the overall reorder point on all stock. */
	location_id: string | null;
	on_hand: string;
	on_order: string;
	level: string;
	quantity: string;
	unit_cost: string;
	supplier: Supplier | null;
};

export type ValuationRow = { item_id: string; name: string; sku?: string | null; unit_code: string; location_id: string | null; quantity: string; average: string; value: string };
export type Valuation = { date: string; location_id: string | null; rows: ValuationRow[]; locations: { id: string; name: string; value: string }[]; in_transit: string; total_value: string };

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
